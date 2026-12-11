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
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.NetworkType
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import dev.eternai.app.MainActivity
import dev.eternai.app.R
import dev.eternai.app.data.Prefs
import dev.eternai.app.engine.PersonalityPrompt
import dev.eternai.app.net.GatewayClient
import dev.eternai.app.sync.LocalMemoryStore
import dev.eternai.app.sync.TranscriptCache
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
 * random deadline decides when a greeting is actually due â€” together that is the
 * 2-4 hour cadence. Every gate is checked cheapest-first; a failure at any gate
 * (including an unreachable gateway) silently re-arms the deadline and the phone
 * model is never loaded. The greeting exchange is never written to the context
 * or the outbox: unless the user replies, it simply does not happen.
 */
class OutreachWorker(
    appContext: Context,
    params: WorkerParameters,
) : CoroutineWorker(appContext, params) {

    private val prefs = Prefs(applicationContext)
    private val device get() = prefs.device

    override suspend fun doWork(): Result = withContext(Dispatchers.IO) {
        try {
            if (!prefs.paired) return@withContext Result.success()

            val now = System.currentTimeMillis()
            if (!isDue(prefs.outreachDeadlineMs, now)) {
                // Not time yet: keep the deadline, check again next wake.
                return@withContext Result.success()
            }

            val lastTalk = prefs.lastUserActivityMs
            val idleEnough = lastTalk == 0L || now - lastTalk >= IDLE_MS

            // Due but not allowed (quiet hours or busy): push the deadline out
            // rather than re-firing every 30-minute wake until the window opens.
            if (isQuietHours(now) || !idleEnough) {
                prefs.outreachDeadlineMs = rollDeadline(now)
                return@withContext Result.success()
            }

            val device = prefs.device ?: return@withContext Result.success()
            val gateway = GatewayClient(prefs)

            val greeting = try {
                requestGreeting(gateway)
            } catch (e: Exception) {
                // Any gateway or network failure: silent reset, edge model untouched.
                Log.i(TAG, "outreach skipped: ${e.message}")
                prefs.outreachDeadlineMs = rollDeadline(System.currentTimeMillis())
                return@withContext Result.success()
            }

            // A delivered (or empty) greeting still consumes the window: the
            // deadline is per outreach, not per delivery attempt.
            prefs.outreachDeadlineMs = rollDeadline(System.currentTimeMillis())
            if (greeting.isNotBlank()) postNotification(greeting)
            Result.success()
        } catch (e: Exception) {
            // A crash must not poison the schedule; the next wake re-evaluates.
            Log.w(TAG, "outreach worker failed", e)
            Result.success()
        }
    }

    private suspend fun requestGreeting(gateway: GatewayClient): String {
        val body = JSONObject()
            .put("model", "etern")
            .put("stream", true)
            .put("messages", buildGreetingMessages())
        // No tools: outreach is a one-line hello, nothing more.
        val text = StringBuilder()
        gateway.chatStream(device!!, body.toString()) { payload ->
            val choice = JSONObject(payload).optJSONArray("choices")?.optJSONObject(0)
            val delta = choice?.optJSONObject("delta") ?: return@chatStream
            delta.optString("content")?.let(text::append)
        }
        return text.toString().trim()
    }

    /**
     * Personality + a slice of recent conversation + MEMORY.md, wrapped in a short
     * instruction to say one brief thing. Kept deliberately small: this is a
     * greeting, not a turn of work.
     */
    private fun buildGreetingMessages(): JSONArray {
        val messages = JSONArray()
        PersonalityPrompt.message(prefs.personality)?.let {
            messages.put(JSONObject().put("role", it.role).put("content", it.content))
        }

        val memory = LocalMemoryStore(File(applicationContext.filesDir, "memory/MEMORY.md")).read()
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
        messages.put(JSONObject().put("role", "system").put("content", contextBlock))
        return messages
    }

    /** The last few exchanges as plain prose, newest last, for topic continuity. */
    private fun recentTranscriptTail(): String {
        val file = File(applicationContext.filesDir, TRANSCRIPT_FILE)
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

        /** Greetings land 2-4 hours apart once due; the deadline rolls inside this window. */
        private const val MIN_GAP_MS = 120L * 60 * 1000
        private const val MAX_GAP_MS = 240L * 60 * 1000

        /** No outreach between 22:00 and 08:00, device-local time. */
        private const val QUIET_START_HOUR = 22
        private const val QUIET_END_HOUR = 8

        /** Outreach only after this long without a user-initiated turn. */
        private const val IDLE_MS = 4L * 60 * 60 * 1000

        private const val TAIL_TURNS = 6
        private const val MAX_MEMORY_CHARS = 4000

        private const val OUTREACH_INSTRUCTION =
            "The user has not talked to you in a while and you are reaching out first. " +
                "Write one short, warm message in your usual voice â€” a simple check-in is " +
                "fine, or you may reference something from the recent conversation if it " +
                "feels natural. No questions about your capabilities, no preamble, " +
                "1-2 sentences at most."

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

        /** True during 22:00-08:00 device-local time. */
        fun isQuietHours(now: Long): Boolean {
            val hour = Calendar.getInstance().apply { timeInMillis = now }.get(Calendar.HOUR_OF_DAY)
            return hour >= QUIET_START_HOUR || hour < QUIET_END_HOUR
        }

        /** Next random deadline inside the 2-4 hour window. */
        fun rollDeadline(
            now: Long,
            randomOffset: Long = kotlin.random.Random.nextLong(MAX_GAP_MS - MIN_GAP_MS),
        ): Long = now + MIN_GAP_MS + randomOffset
    }
}