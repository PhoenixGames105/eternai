package dev.eternai.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat

/**
 * Keeps one chat turn alive while the screen is off.
 *
 * Without this, putting the phone to sleep mid-generation dozes the CPU and
 * suspends the network stack: the TLS socket to the gateway stalls, OkHttp's
 * read timeout fires, and the turn dies with a "network:" error even though
 * nothing is wrong with the connection. A foreground service with a partial
 * wake lock holds the CPU and the radio long enough for the reply to finish.
 *
 * The service spans exactly one turn — started by [EternApplication.beginTurn]
 * and stopped by [EternApplication.endTurn] — so the notification disappears
 * when the answer is on screen and the wake lock is never held idle.
 */
class StreamingService : Service() {

    private var wakeLock: PowerManager.WakeLock? = null

    override fun onCreate() {
        super.onCreate()
        val manager = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        manager.createNotificationChannel(
            NotificationChannel(
                CHANNEL_ID,
                "Generating",
                NotificationManager.IMPORTANCE_LOW,
            ).apply {
                description = "Shown while eternAI is writing a reply"
                setShowBadge(false)
            },
        )
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val open = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val notification: Notification = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(getString(R.string.app_name))
            .setContentText("Writing a reply\u2026")
            .setContentIntent(open)
            .setOngoing(true)
            .setSilent(true)
            .build()
        // The manifest declares `specialUse`: this is neither media, location,
        // nor background data transfer as the platform defines those types, and a
        // type the service does not actually perform is rejected at start on 34+.
        // On 34+ the type must be passed and needs FOREGROUND_SERVICE_SPECIAL_USE;
        // below that the two-arg form uses whatever the manifest declares.
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(
                NOTIFICATION_ID,
                notification,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE,
            )
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }
        acquireWakeLock()
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        releaseWakeLock()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    private fun acquireWakeLock() {
        if (wakeLock?.isHeld == true) return
        val power = getSystemService(Context.POWER_SERVICE) as PowerManager
        // Partial: the CPU keeps running, the screen stays off. Timeout-capped so
        // a service killed without onDestroy cannot pin the device awake past one
        // turn.
        wakeLock = power
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, WAKE_LOCK_TAG)
            .apply {
                setReferenceCounted(false)
                acquire(WAKE_LOCK_TIMEOUT_MS)
            }
    }

    private fun releaseWakeLock() {
        runCatching { wakeLock?.takeIf { it.isHeld }?.release() }
            .onFailure { Log.w(TAG, "wake lock release failed", it) }
        wakeLock = null
    }

    companion object {
        private const val TAG = "EternStreaming"
        private const val CHANNEL_ID = "eternai.generation"
        private const val NOTIFICATION_ID = 4201
        private const val WAKE_LOCK_TAG = "eternai:generation"
        private const val WAKE_LOCK_TIMEOUT_MS = 30L * 60 * 1000

        fun start(context: Context) {
            val intent = Intent(context, StreamingService::class.java)
            try {
                ContextCompat.startForegroundService(context, intent)
            } catch (e: Exception) {
                // A revoked notification permission must not lose the turn; the
                // wake lock is best-effort, the chat is not.
                Log.w(TAG, "could not start the streaming service", e)
            }
        }

        fun stop(context: Context) {
            context.stopService(Intent(context, StreamingService::class.java))
        }
    }
}
