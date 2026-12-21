package app.gyr

import android.app.Activity
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.os.Build
import android.util.Log
import java.io.File

/**
 * Installs an update the Rust side downloaded (`src/update.rs`): a thread waits in
 * [nativeNextInstall] for the APK's path and writes it into a [PackageInstaller] session. The
 * system asks the user to confirm (and, the first time, to allow installs from Gyr); its answer
 * comes back to [GyrActivity] as an intent with [ACTION_INSTALL_STATUS].
 */
object GyrUpdate {
    const val ACTION_INSTALL_STATUS = "app.gyr.INSTALL_STATUS"

    private var started = false

    /** Starts the installer thread, once per process (libgyr.so must be loaded). */
    @Synchronized
    fun start(ctx: Context) {
        if (started) return
        started = true
        val app = ctx.applicationContext
        Thread({
            while (true) {
                val path = nativeNextInstall() ?: continue
                try {
                    install(app, File(path))
                } catch (e: Exception) {
                    Log.w("Gyr", "update: ${e.message}")
                    nativeInstallFailed(e.message ?: "The install failed")
                }
            }
        }, "gyr-update").apply { isDaemon = true }.start()
    }

    private fun install(ctx: Context, apk: File) {
        val installer = ctx.packageManager.packageInstaller
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
        params.setAppPackageName(ctx.packageName)
        val id = installer.createSession(params)
        installer.openSession(id).use { session ->
            apk.inputStream().use { input ->
                session.openWrite("gyr.apk", 0, apk.length()).use { out ->
                    input.copyTo(out)
                    session.fsync(out)
                }
            }
            val status = Intent(ctx, GyrActivity::class.java)
                .setAction(ACTION_INSTALL_STATUS)
                .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
            // Mutable: the installer adds the status (and the confirmation intent) to it.
            val flags = PendingIntent.FLAG_UPDATE_CURRENT or
                (if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0)
            session.commit(PendingIntent.getActivity(ctx, id, status, flags).intentSender)
        }
    }

    /** The installer's answer: show its confirmation, or report a failure to the Rust side. */
    fun onStatus(activity: Activity, intent: Intent) {
        when (val status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                val confirm = if (Build.VERSION.SDK_INT >= 33) {
                    intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent::class.java)
                } else {
                    @Suppress("DEPRECATION")
                    intent.getParcelableExtra(Intent.EXTRA_INTENT)
                }
                if (confirm != null) activity.startActivity(confirm) else nativeInstallFailed("The installer didn't open")
            }
            PackageInstaller.STATUS_SUCCESS -> {}
            PackageInstaller.STATUS_FAILURE_ABORTED -> nativeInstallFailed("Install cancelled")
            else -> nativeInstallFailed(
                intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE) ?: "The install failed ($status)",
            )
        }
    }

    /** Blocks until there is an APK to install; returns its path. */
    @JvmStatic
    external fun nativeNextInstall(): String?

    /** The install failed or was cancelled. */
    @JvmStatic
    external fun nativeInstallFailed(message: String)
}

/**
 * The app was just replaced by an update, which ended it: a notification to open the new version.
 */
class GyrUpdatedReceiver : BroadcastReceiver() {
    override fun onReceive(ctx: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_MY_PACKAGE_REPLACED) return
        val version = try {
            ctx.packageManager.getPackageInfo(ctx.packageName, 0).versionName
        } catch (_: Exception) {
            null
        }
        GyrNotify.show(ctx, "updated", "Gyr updated", if (version != null) "Version $version is ready. Tap to open." else "Tap to open.")
    }
}
