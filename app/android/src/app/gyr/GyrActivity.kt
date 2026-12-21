package app.gyr

import android.Manifest
import android.content.Intent
import android.os.Build
import android.os.Bundle
import dev.rune.RuneActivity

/**
 * Rune's activity, plus what notifications need: the notification permission, this install's push
 * registration ([GyrPush]), and opening what a tapped notification names (a chat, or a scheduled task's
 * latest run), and the installer's answers for an update. Nothing keeps running once the app leaves the screen: the server pushes instead.
 */
class GyrActivity : RuneActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        // Loads libgyr.so (RuneView), so the native methods below exist afterwards.
        super.onCreate(savedInstanceState)
        GyrNotify.ensureChannels(this)
        if (Build.VERSION.SDK_INT >= 33 && !GyrNotify.canPost(this)) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), REQUEST_NOTIFICATIONS)
        }
        // This install's FCM token and key, registered with the server by the Rust side once connected.
        GyrPush.nativeReady = true
        GyrPush.start(this)
        // Installs an update the app downloaded (Sidebar › Update).
        GyrUpdate.start(this)
        // Saves downloaded files into MediaStore.Downloads.
        GyrFiles.start(this)
        // Switches the launcher icon when changed in Settings.
        GyrIcon.start(this)
        openFrom(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        openFrom(intent)
    }

    override fun onResume() {
        super.onResume()
        GyrNotify.foreground = true
        GyrNotify.clearAll(this)
    }

    override fun onPause() {
        GyrNotify.foreground = false
        super.onPause()
    }

    private fun openFrom(intent: Intent?) {
        intent ?: return
        if (intent.action == GyrUpdate.ACTION_INSTALL_STATUS) {
            GyrUpdate.onStatus(this, intent)
            intent.action = null
            return
        }
        intent.getStringExtra(GyrNotify.EXTRA_CHAT)?.let { chat ->
            intent.removeExtra(GyrNotify.EXTRA_CHAT)
            if (chat.isNotEmpty()) GyrNotify.nativeOpenChat(chat)
        }
        intent.getStringExtra(GyrNotify.EXTRA_CRON_JOB)?.let { job ->
            intent.removeExtra(GyrNotify.EXTRA_CRON_JOB)
            if (job.isNotEmpty()) GyrNotify.nativeOpenCron(job)
        }
    }

    private companion object {
        const val REQUEST_NOTIFICATIONS = 0x7A1
    }
}
