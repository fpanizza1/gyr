package app.gyr

import android.content.Context
import android.os.Build
import android.util.Base64
import android.util.Log
import com.google.firebase.messaging.FirebaseMessaging
import java.security.SecureRandom
import java.util.UUID
import java.util.zip.Inflater
import javax.crypto.Cipher
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec
import org.json.JSONObject

/**
 * This install's push identity: a random install id and AES-256 key (kept in the app's private
 * storage), and its FCM token. The Rust side registers them with the connected Gyr server
 * (`/api/plugins/gyr/register`), which seals each push with the key and sends it through the
 * Gyr relay: the relay and Google only ever see ciphertext.
 */
object GyrPush {
    private const val PREFS = "gyr_push"
    private const val AAD = "gyr-push-v1"

    /** Whether libgyr.so is loaded in this process (the activity started it). */
    @Volatile
    var nativeReady = false

    private fun prefs(ctx: Context) = ctx.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    /** `(install id, base64 key)`, made on first use. */
    @Synchronized
    fun identity(ctx: Context): Pair<String, String> {
        val p = prefs(ctx)
        var device = p.getString("device", null)
        var key = p.getString("key", null)
        if (device == null || key == null) {
            device = UUID.randomUUID().toString()
            val raw = ByteArray(32).also { SecureRandom().nextBytes(it) }
            key = Base64.encodeToString(raw, Base64.NO_WRAP)
            p.edit().putString("device", device).putString("key", key).apply()
        }
        return device to key
    }

    /** Fetches the FCM token and hands the registration to the Rust side, which sends it to the server. */
    fun start(ctx: Context) {
        val app = ctx.applicationContext
        FirebaseMessaging.getInstance().token
            .addOnSuccessListener { token -> hand(app, token) }
            .addOnFailureListener { Log.w("Gyr", "FCM token: ${it.message}") }
    }

    /** A new token (FCM rotated it): registered again at once if the app is running, else next start. */
    fun hand(ctx: Context, token: String) {
        if (!nativeReady || token.isEmpty()) return
        val (device, key) = identity(ctx)
        val name = listOf(Build.MANUFACTURER, Build.MODEL).filter { it.isNotBlank() }.distinct().joinToString(" ")
        nativeSetPush(device, token, key, name.ifEmpty { "Android" })
    }

    /** The push inside a relay envelope `{v, n, c}`, or null if it isn't one sealed with our key. */
    fun open(ctx: Context, data: Map<String, String>): Map<String, String>? {
        if (data["v"] != "1") return null
        return try {
            val key = Base64.decode(identity(ctx).second, Base64.NO_WRAP)
            val nonce = Base64.decode(data["n"].orEmpty(), Base64.DEFAULT)
            val sealed = Base64.decode(data["c"].orEmpty(), Base64.DEFAULT)
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.DECRYPT_MODE, SecretKeySpec(key, "AES"), GCMParameterSpec(128, nonce))
            cipher.updateAAD(AAD.toByteArray())
            val json = JSONObject(String(inflate(cipher.doFinal(sealed)), Charsets.UTF_8))
            json.keys().asSequence().associateWith { json.optString(it) }
        } catch (e: Exception) {
            Log.w("Gyr", "dropped a push that doesn't open: ${e.javaClass.simpleName}")
            null
        }
    }

    private fun inflate(bytes: ByteArray): ByteArray {
        val inflater = Inflater()
        inflater.setInput(bytes)
        val out = java.io.ByteArrayOutputStream()
        val buf = ByteArray(4096)
        try {
            while (!inflater.finished()) {
                val n = inflater.inflate(buf)
                if (n == 0 && (inflater.needsInput() || inflater.needsDictionary())) break
                out.write(buf, 0, n)
                if (out.size() > 64 * 1024) break
            }
        } finally {
            inflater.end()
        }
        return out.toByteArray()
    }

    /** Registers this install with the connected Gyr server (now, and again on every reconnect). */
    @JvmStatic
    external fun nativeSetPush(device: String, token: String, key: String, name: String)
}
