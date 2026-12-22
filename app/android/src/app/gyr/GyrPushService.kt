package app.gyr

import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage

/**
 * Gyr's pushes, through the Gyr relay: data messages sealed with this
 * install's key ([GyrPush.open]) holding `kind`, `title`, `body` and `id`, plus `session` (reply,
 * prompt) or `job_id` (cron). Android starts this service for each one, even when Gyr isn't
 * running. Anything that doesn't open with the key is dropped.
 */
class GyrPushService : FirebaseMessagingService() {
    override fun onMessageReceived(message: RemoteMessage) {
        val data = GyrPush.open(this, message.data) ?: return
        val kind = data["kind"].orEmpty()
        val title = data["title"].orEmpty().ifEmpty { "Gyr" }
        val body = data["body"].orEmpty()
        val id = data["id"].orEmpty().ifEmpty { message.messageId ?: System.currentTimeMillis().toString() }
        val session = data["session"].orEmpty()
        when (kind) {
            // A chat's newest reply or open prompt replaces its previous notification. On screen,
            // the app shows it itself.
            "reply", "prompt" -> if (!GyrNotify.foreground) {
                GyrNotify.show(this, "chat-$session", title, body, chat = session)
            }
            "cron" -> if (session.isNotEmpty()) {
                GyrNotify.show(this, "cron-$id", title, body, chat = session)
            } else {
                GyrNotify.show(this, "cron-$id", title, body, job = title)
            }
            else -> GyrNotify.show(this, "push-$id", title, body)
        }
    }

    override fun onNewToken(token: String) = GyrPush.hand(this, token)
}
