package app.gyr

import android.content.ComponentName
import android.content.Context
import android.content.pm.PackageManager

/**
 * Switches the launcher icon by enabling one `<activity-alias>` in AndroidManifest.xml and
 * disabling the others. A background thread waits in [nativeNextIcon] for color names sent by
 * the Rust settings UI.
 */
object GyrIcon {
    private val ALIASES = mapOf(
        "mint" to "app.gyr.IconMint",
        "amber" to "app.gyr.IconAmber",
        "ice" to "app.gyr.IconIce",
        "crimson" to "app.gyr.IconCrimson",
        "titanium" to "app.gyr.IconTitanium",
    )

    private var started = false

    @Synchronized
    fun start(ctx: Context) {
        if (started) return
        started = true
        val app = ctx.applicationContext
        Thread({
            while (true) {
                val color = nativeNextIcon() ?: continue
                apply(app, color)
            }
        }, "gyr-icon").apply { isDaemon = true }.start()
    }

    private fun apply(ctx: Context, color: String) {
        val target = ALIASES[color] ?: ALIASES.getValue("mint")
        val pm = ctx.packageManager
        for (alias in ALIASES.values) {
            val state = if (alias == target) {
                PackageManager.COMPONENT_ENABLED_STATE_ENABLED
            } else {
                PackageManager.COMPONENT_ENABLED_STATE_DISABLED
            }
            pm.setComponentEnabledSetting(
                ComponentName(ctx, alias),
                state,
                PackageManager.DONT_KILL_APP,
            )
        }
    }

    private external fun nativeNextIcon(): String?
}
