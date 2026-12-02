package dev.eternai.app

import android.Manifest
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import androidx.lifecycle.viewmodel.compose.viewModel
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

    private companion object {
        const val KEY_NOTIF_PROMPTED = "notif_permission_prompted"
    }
}
