package dev.eternai.app

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import androidx.lifecycle.viewmodel.compose.viewModel
import dev.eternai.app.data.Prefs
import dev.eternai.app.ui.ChatScreen
import dev.eternai.app.ui.EternAITheme
import dev.eternai.app.viewmodel.ChatViewModel

class MainActivity : ComponentActivity() {

    // The generation keeps running in a foreground service while the screen is
    // off; without the notification permission Android 13+ hides the "Generating"
    // notification, so the run looks like it died with the screen.
    private val notificationPermission =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Services start from EternApplication (cold start while paired) and from
        // PairingClient (fresh pair); starting them here too would probe forever
        // on an unpaired install.
        requestNotificationPermissionIfNeeded()
        requestBatteryExemptionIfNeeded()
        setContent {
            EternAITheme {
                val vm: ChatViewModel = viewModel(key = "chat")
                ChatScreen(vm)
            }
        }
    }

    // Asked once per install: after a denial Android stops showing the dialog and
    // a second launch would just flash a system prompt the user can't act on.
    private fun requestNotificationPermissionIfNeeded() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        val prefs = getSharedPreferences("eternai", MODE_PRIVATE)
        if (prefs.getBoolean(KEY_NOTIF_PROMPTED, false)) return
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) ==
            PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        prefs.edit().putBoolean(KEY_NOTIF_PROMPTED, true).apply()
        notificationPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
    }

    /**
     * Outreach notifications only arrive while the app is open unless the app is
     * exempted from battery optimization: Samsung's Deep Idle defers WorkManager
     * jobs otherwise. Shown once per install, and only after pairing (an
     * unpaired install has nothing to wake for).
     */
    private fun requestBatteryExemptionIfNeeded() {
        val prefs = getSharedPreferences("eternai", MODE_PRIVATE)
        if (prefs.getBoolean(KEY_BATTERY_PROMPTED, false)) return
        if (!Prefs(this).paired) return
        if (isIgnoringBatteryOptimizations()) {
            prefs.edit().putBoolean(KEY_BATTERY_PROMPTED, true).apply()
            return
        }
        prefs.edit().putBoolean(KEY_BATTERY_PROMPTED, true).apply()
        @Suppress("BatteryLife")
        runCatching {
            startActivity(
                Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS)
                    .setData(Uri.parse("package:$packageName")),
            )
        }
    }

    private fun isIgnoringBatteryOptimizations(): Boolean {
        val pm = getSystemService(PowerManager::class.java) ?: return true
        return pm.isIgnoringBatteryOptimizations(packageName)
    }

    private companion object {
        const val KEY_NOTIF_PROMPTED = "notif_permission_prompted"
        const val KEY_BATTERY_PROMPTED = "battery_permission_prompted"
    }
}
