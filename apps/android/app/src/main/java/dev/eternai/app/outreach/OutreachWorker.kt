package dev.eternai.app.outreach

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import androidx.work.workDataOf
import dev.eternai.app.MainActivity
import dev.eternai.app.R
import dev.eternai.app.data.Prefs
import dev.eternai.app.engine.GatewayEngine
import dev.eternai.app.engine.PersonalityPrompt
import dev.eternai.app.engine.ToolLoop
import dev.eternai.app.net.GatewayClient
import dev.eternai.app.sync.LocalMemoryStore
import dev.eternai.app.sync.TranscriptCache
import dev.eternai.app.tools.ToolCall
import dev.eternai.app.tools.ToolResult
import dev.eternai.app.tools.ToolRunner
import dev.eternai.core.MessageDto
import dev.eternai.core.turnMessages
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.Calendar
import java.util.concurrent.TimeUnit

/**
 * Proactive outreach: on a long idle stretch, while the desktop is reachable and
 * outside quiet hours, asks the high-power model for one short greeting and shows
 * it as a notification.
 *
 * WorkManager only guarantees a periodic floor of ~15 minutes and reschedules
 * around Doze, so the work runs every [WAKE_INTERVAL_MINUTES] and a persisted
 * random deadline decides when a greeting is actually due — together that is the
 * configured gap cadence (2-4 hours by default). Every gate is checked
 * cheapest-first; a failure at any gate (including an unreachable gateway)
 * silently re-arms the deadline and the phone model is never loaded. The
 * greeting is recorded as a normal assistant turn so opening the notification
 * lands in the chat, ready to reply to. The greeting may use `recall` and
 * `generate_image` (nothing else); the tool steps persist with the turn.
 */
class OutreachWorker(
    appContext: Context,
    params: WorkerParameters,
) : CoroutineWorker(appContext, params) {

    private val prefs = Prefs(appContext)
    private val device get() = prefs.device

    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        try {
            if (!prefs.paired) {
                Log.i(TAG, "wake: not paired, skipping")
                return@withContext Result.success()
            }
            // Outreach is off until the user opts in; a forced run (the test
            // button) still works so the feature can be verified before enabling.
            val forced = inputData.getBoolean(KEY_FORCED, false)
            if (!prefs.outreachEnabled && !forced) {
                Log.i(TAG, "wake: outreach disabled, skipping")
                return@withContext Result.success()
            }
            // A forced run (Settings > Test check-in now) skips the deadline,
            // quiet hours, and the idle gate; only pairing and reachability apply.
            // Test mode is a standing forced run: every wake checks in until the
            // tester turns it off.
            val testMode = prefs.outreachTestMode
            val skipGates = forced || testMode

            val now = System.currentTimeMillis()
            if (!skipGates && !isDue(prefs.outreachDeadlineMs, now)) {
                // Not time yet: keep the deadline, check again next wake.
                Log.i(TAG, "wake: not due (deadline ${prefs.outreachDeadlineMs}, now $now)")
                return@withContext Result.success()
            }

            val lastTalk = prefs.lastUserActivityMs
            val idleMs = prefs.outreachIdleHours * 60L * 60L * 1000L
            val idleEnough = idleMs <= 0L || lastTalk == 0L || now - lastTalk >= idleMs
            val quiet = isQuietHours(now, prefs.outreachQuietStartHour, prefs.outreachQuietEndHour)

            // Due but not allowed (quiet hours or busy): push the deadline out
            // rather than re-firing every 30-minute wake until the window opens.
            if (!skipGates && (quiet || !idleEnough)) {
                Log.i(TAG, "wake: blocked by gates (quiet=$quiet idleEnough=$idleEnough)")
                prefs.outreachDeadlineMs = rollDeadline(now, prefs.outreachMinGapHours)
                return@withContext Result.success()
            }

            val device = prefs.device ?: return@withContext Result.success()
            val gateway = GatewayClient(prefs)

            val (greeting, toolSteps) = try {
                requestGreeting(gateway)
            } catch (e: Exception) {
                // Any gateway or network failure: silent reset, edge model untouched.
                Log.i(TAG, "outreach skipped: ${e.message}")
                if (!skipGates) {
                    prefs.outreachDeadlineMs = rollDeadline(System.currentTimeMillis(), prefs.outreachMinGapHours)
                }
                return@withContext Result.success()
            }

            if (!skipGates) {
                // A delivered (or empty) greeting still consumes the window: the
                // deadline is per outreach, not per delivery attempt.
                prefs.outreachDeadlineMs = rollDeadline(System.currentTimeMillis(), prefs.outreachMinGapHours)
            }
            if (greeting.isNotBlank()) {
                // Notify first: recording the turn takes the sync mutex, which
                // the periodic sync loop can hold while a network call is out;
                // the user must see the greeting even if that stalls.
                postNotification(greeting)
                // Record it in the durable context so the chat screen shows the
                // greeting when opened and the next turn sees it, letting a
                // reply thread onto the same exchange. Tool steps ride along so
                // a generated picture displays like in a normal turn.
                recordGreetingTurn(greeting, toolSteps)
            } else {
                Log.i(TAG, "outreach: model returned an empty greeting")
            }
            Result.success()
        } catch (e: Exception) {
            // A crash must not poison the schedule; the next wake re-evaluates.
            Log.w(TAG, "outreach worker failed", e)
            Result.success()
        }
    }

    /**
     * Persists the greeting as a normal assistant turn: context + outbox, so the
     * desktop transcript shows the check-in too. An empty user text is allowed —
     * the exchange only gets a user side if the person replies. [toolSteps] are
     * the tool traffic from the greeting loop (e.g. a generate_image call), so a
     * picture made during outreach shows in the chat and reaches the desktop.
     */
    private suspend fun recordGreetingTurn(text: String, toolSteps: List<MessageDto> = emptyList()) {
        val device = device ?: return
        try {
            val turnId = dev.eternai.core.mintTurnId()
            val app = eternApp() ?: return
            val turn = dev.eternai.core.newChatTurn(
                turnId = turnId,
                userText = "",
                assistantText = text,
                engine = "high_power",
                model = "outreach",
                deviceId = device.deviceId,
                seq = runCatching { app.outbox.nextSeq() }.getOrDefault(0L),
                ts = System.currentTimeMillis(),
                toolMessages = toolSteps,
                reasoning = null,
            )
            app.appendTurn(dev.eternai.core.syncTurnFromTurn(turn))
        } catch (e: Exception) {
            android.util.Log.w(TAG, "greeting could not be recorded", e)
        }
    }

    /** The Application singleton, for context/outbox access from the worker. */
    private fun eternApp() = applicationContext as? dev.eternai.app.EternApplication

    /** The companion outreach speaks for: whoever is active in the app right now. */
    private fun activeCompanionId(): String = eternApp()?.context?.activeId ?: prefs.activeCompanionId

    /** Data directory (memory/journal/transcript) for the active companion. */
    private fun companionDataDir(): File =
        eternApp()?.companions?.dataDir(activeCompanionId()) ?: applicationContext.filesDir

    /**
     * Asks the high-power model for the greeting, with only `recall` and
     * `generate_image` available. The chat path's engine and runner keep the
     * tool loop and result handling identical to a normal turn; the wrapper
     * restricts advertisement to the two outreach-safe tools (the gateway
     * honours execution of any desktop tool regardless, so this is a
     * prompt-level restriction, not a security one).
     *
     * Returns the greeting text plus the tool traffic, which is persisted with
     * the turn so a generated picture shows in the chat like any other.
     */
    private suspend fun requestGreeting(gateway: GatewayClient): Pair<String, List<MessageDto>> {
        val app = eternApp() ?: return streamGreeting(gateway) to emptyList()
        val runner = object : ToolRunner {
            override val label = "outreach"
            override var turnId: String = "unknown"
            override suspend fun definitions(): JSONArray? =
                app.gatewayToolRunner.definitions()?.let(::narrowOutreachTools)
            override suspend fun execute(calls: List<ToolCall>): List<ToolResult> =
                app.gatewayToolRunner.execute(calls)
        }
        runner.turnId = dev.eternai.core.mintTurnId()
        val outcome = ToolLoop(app.outreachEngine, runner, runner.turnId).run(
            buildGreetingMessages(),
            onTool = { result -> Log.i(TAG, "outreach tool ${result.name} ok=${result.ok}") },
            onChunk = { },
            onGenerate = { },
            stopRequested = { false },
        )
        return outcome.text.trim() to outcome.steps
    }

    /** Streams a greeting with no tools — used only as a degradation path. */
    private suspend fun streamGreeting(gateway: GatewayClient): String {
        val body = JSONObject()
            .put("model", "etern")
            .put("stream", true)
            .put("messages", JSONArray(buildGreetingMessages().map { m ->
                JSONObject().put("role", m.role).put("content", m.content)
            }))
        val text = StringBuilder()
        gateway.chatStream(device!!, body.toString()) { payload ->
            val choice = JSONObject(payload).optJSONArray("choices")?.optJSONObject(0)
            val delta = choice?.optJSONObject("delta") ?: return@chatStream
            delta.optString("content")?.let(text::append)
        }
        return text.toString().trim()
    }

    /** The desktop tool list narrowed to the outreach-safe subset. */
    private fun narrowOutreachTools(tools: JSONArray): JSONArray = JSONArray().apply {
        for (i in 0 until tools.length()) {
            val tool = tools.optJSONObject(i) ?: continue
            val name = tool.optJSONObject("function")?.optString("name") ?: continue
            if (name == "recall" || name == "generate_image") put(tool)
        }
    }

    /**
     * Personality + a slice of recent conversation + MEMORY.md, wrapped in a short
     * instruction to say one brief thing. Kept deliberately small: this is a
     * greeting, with the option of a picture or a remembered detail.
     */
    private fun buildGreetingMessages(): List<MessageDto> {
        val messages = mutableListOf<MessageDto>()
        PersonalityPrompt.message(prefs.personalityFor(activeCompanionId()))?.let {
            messages += MessageDto(
                role = it.role,
                content = it.content,
                name = null,
                toolCalls = null,
                toolCallId = null,
                reasoningContent = it.reasoningContent,
            )
        }

        val memory = LocalMemoryStore(File(companionDataDir(), "memory/MEMORY.md")).read()
        val tail = recentTranscriptTail()
        val contextBlock = buildString {
            append(OUTREACH_INSTRUCTION)
            if (memory.isNotBlank()) {
                append("\n\nWhat you remember about the user:\n")
                append(memory.take(MAX_MEMORY_CHARS))
            }
            if (tail.isNotBlank()) {
                append("\n\nRecent conversation excerpts:\n")
                append(tail)
            }
        }
        messages += MessageDto(
            role = "system",
            content = contextBlock,
            name = null,
            toolCalls = null,
            toolCallId = null,
            reasoningContent = null,
        )
        return messages
    }

    /** The last few exchanges as plain prose, newest last, for topic continuity. */
    private fun recentTranscriptTail(): String {
        val file = File(companionDataDir(), TRANSCRIPT_FILE)
        val turns = runCatching { TranscriptCache(file).read() }.getOrDefault(emptyList())
        return turns.takeLast(TAIL_TURNS).joinToString("\n") { turn ->
            turnMessages(turn)
                .filter { it.role == "user" || it.role == "assistant" }
                .joinToString("; ") { "${it.role}: ${it.content.take(300)}" }
        }
    }

    private fun postNotification(text: String) {
        val granted = Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
            ContextCompat.checkSelfPermission(
                applicationContext, android.Manifest.permission.POST_NOTIFICATIONS,
            ) == PackageManager.PERMISSION_GRANTED
        if (!granted) {
            Log.i(TAG, "notification permission not granted; skipping outreach")
            return
        }
        val open = PendingIntent.getActivity(
            applicationContext,
            0,
            Intent(applicationContext, MainActivity::class.java),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val notification = NotificationCompat.Builder(applicationContext, CHANNEL_ID)
            .setSmallIcon(R.mipmap.ic_launcher)
            .setContentTitle("Eterna")
            .setContentText(text)
            .setStyle(NotificationCompat.BigTextStyle().bigText(text))
            .setContentIntent(open)
            .setAutoCancel(true)
            .build()
        try {
            NotificationManagerCompat.from(applicationContext).notify(NOTIFICATION_ID, notification)
        } catch (e: SecurityException) {
            Log.w(TAG, "could not post outreach notification", e)
        }
    }

    companion object {
        private const val TAG = "OutreachWorker"
        private const val CHANNEL_ID = "outreach"
        private const val NOTIFICATION_ID = 0xE7E
        private const val TRANSCRIPT_FILE = "transcript.json"
        private const val WAKE_INTERVAL_MINUTES = 30L

        /** Force-run key and work name; a forced wake skips the timer gates. */
        private const val KEY_FORCED = "forced"
        private const val FORCED_WORK_NAME = "outreach-forced"

        private const val TAIL_TURNS = 6
        private const val MAX_MEMORY_CHARS = 4000

        private const val OUTREACH_INSTRUCTION =
            "The user has not talked to you in a while and you are reaching out first. " +
                "Write one short, warm message in your usual voice â€” a simple check-in is " +
                "fine, or you may reference something from the recent conversation if it " +
                "feels natural. No questions about your capabilities, no preamble, " +
                "1-2 sentences at most. You have a picture and your own long-term memory " +
                "tools available if a moment calls for one, but do not reach for them " +
                "just to show off a tool."

        /** Schedules the periodic wake; called after pairing and at each cold start. */
        fun schedule(context: Context) {
            val constraints = Constraints.Builder()
                .setRequiredNetworkType(NetworkType.CONNECTED)
                .build()
            val request = PeriodicWorkRequestBuilder<OutreachWorker>(
                WAKE_INTERVAL_MINUTES, TimeUnit.MINUTES,
            )
                .setConstraints(constraints)
                .build()
            WorkManager.getInstance(context).enqueueUniquePeriodicWork(
                "outreach",
                ExistingPeriodicWorkPolicy.KEEP,
                request,
            )
            ensureChannel(context)
        }

        fun cancel(context: Context) {
            WorkManager.getInstance(context).cancelUniqueWork("outreach")
        }

        /**
         * Enqueues a one-off run that skips deadline, quiet hours, and the idle
         * gate — used by the Settings "Test check-in now" button. Only pairing
         * and gateway reachability still apply.
         */
        fun runNow(context: Context) {
            // Cancel any in-flight forced run so repeat taps do not stack.
            WorkManager.getInstance(context).cancelUniqueWork(FORCED_WORK_NAME)
            val request = OneTimeWorkRequestBuilder<OutreachWorker>()
                .setConstraints(
                    Constraints.Builder()
                        .setRequiredNetworkType(NetworkType.CONNECTED)
                        .build(),
                )
                .setInputData(workDataOf(KEY_FORCED to true))
                .build()
            WorkManager.getInstance(context).enqueueUniqueWork(
                FORCED_WORK_NAME,
                ExistingWorkPolicy.REPLACE,
                request,
            )
            ensureChannel(context)
        }

        fun ensureChannel(context: Context) {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
            val manager = context.getSystemService(NotificationManager::class.java) ?: return
            if (manager.getNotificationChannel(CHANNEL_ID) != null) return
            val channel = NotificationChannel(
                CHANNEL_ID,
                "Eterna check-ins",
                NotificationManager.IMPORTANCE_DEFAULT,
            )
            manager.createNotificationChannel(channel)
        }

        /** True when [now] has passed the scheduled deadline (or none is armed yet). */
        fun isDue(deadlineMs: Long, now: Long): Boolean = deadlineMs == 0L || now >= deadlineMs

        /** True between [startHour] and [endHour] device-local time (wraps midnight). */
        fun isQuietHours(now: Long, startHour: Int, endHour: Int): Boolean {
            val hour = Calendar.getInstance().apply { timeInMillis = now }.get(Calendar.HOUR_OF_DAY)
            return if (startHour <= endHour) {
                hour in startHour until endHour
            } else {
                hour >= startHour || hour < endHour
            }
        }

        /**
         * Next random deadline: the configured minimum gap plus a random offset
         * up to another full gap, so greetings land 1x-2x [minGapHours] apart.
         */
        fun rollDeadline(
            now: Long,
            minGapHours: Int,
            randomOffset: Long = kotlin.random.Random.nextLong((minGapHours * 60L * 60L * 1000L)),
        ): Long = now + minGapHours * 60L * 60L * 1000L + randomOffset
    }
}