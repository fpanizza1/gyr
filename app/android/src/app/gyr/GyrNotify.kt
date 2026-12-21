package app.gyr

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build

/**
 * System notifications, all of them pushes from Gyr ([GyrPushService]): Gyr keeps nothing
 * running in the background. A tap opens what the push names, through the native methods below.
 */
object GyrNotify {
    /** Replies, approvals, questions and scheduled-task results. */
    const val CHANNEL_REPLIES = "replies"
    /** The chat a notification opens (a session id). */
    const val EXTRA_CHAT = "app.gyr.chat"
    /** The scheduled task (its name) whose latest run a notification opens. */
    const val EXTRA_CRON_JOB = "app.gyr.cron_job"

    /** Whether Gyr is on screen: a reply or prompt push is then left out (the app shows it). */
    @Volatile
    var foreground = false

    fun ensureChannels(context: Context) {
        val nm = context.getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL_REPLIES, "Replies and scheduled tasks", NotificationManager.IMPORTANCE_HIGH).apply {
                description = "A reply finished, Gyr needs an approval or an answer, or a scheduled task ran"
            },
        )
    }

    fun smallIcon(ctx: Context): Int {
        val id = ctx.resources.getIdentifier("ic_stat_gyr", "drawable", ctx.packageName)
        return if (id != 0) id else ctx.applicationInfo.icon
    }

    fun canPost(ctx: Context): Boolean =
        Build.VERSION.SDK_INT < 33 ||
            ctx.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED

    /**
     * Posts (or replaces) notification [tag]. A tap opens [chat] if given, else [job]'s latest run,
     * else just the app.
     */
    fun show(ctx: Context, tag: String, title: String, body: String, chat: String = "", job: String = "") {
        ensureChannels(ctx)
        if (!canPost(ctx)) return
        val open = Intent(ctx, GyrActivity::class.java).apply {
            action = Intent.ACTION_VIEW
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
            if (chat.isNotEmpty()) putExtra(EXTRA_CHAT, chat)
            if (job.isNotEmpty()) putExtra(EXTRA_CRON_JOB, job)
        }
        val pi = PendingIntent.getActivity(
            ctx,
            tag.hashCode(),
            open,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val n = Notification.Builder(ctx, CHANNEL_REPLIES)
            .setSmallIcon(smallIcon(ctx))
            .setContentTitle(title)
            .setContentText(body)
            .setStyle(Notification.BigTextStyle().bigText(body))
            .setCategory(Notification.CATEGORY_MESSAGE)
            .setContentIntent(pi)
            .setAutoCancel(true)
            .setWhen(System.currentTimeMillis())
            .setShowWhen(true)
            .build()
        ctx.getSystemService(NotificationManager::class.java).notify(tag, 0, n)
    }

    /** Removes every notification (the user is looking at the app now). */
    fun clearAll(ctx: Context) {
        ctx.getSystemService(NotificationManager::class.java).cancelAll()
    }

    /** Opens [chat] in the app (a notification was tapped). */
    @JvmStatic
    external fun nativeOpenChat(chat: String)

    /** Opens the latest run of scheduled task [job] (a notification was tapped). */
    @JvmStatic
    external fun nativeOpenCron(job: String)
}
