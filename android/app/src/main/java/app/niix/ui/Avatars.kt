package app.niix.ui

import android.graphics.Bitmap
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import androidx.core.graphics.drawable.RoundedBitmapDrawableFactory
import androidx.lifecycle.lifecycleScope
import app.niix.R
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.niix_ffi.Niix

/**
 * Profile pictures, for the screens that show them: yours, a contact's, a group's. Each is keyed
 * the same way everywhere, so a screen asks once and keeps the picture while it is open.
 */
class Avatars(private val activity: AppCompatActivity, private val core: () -> Niix?) {

    private val cache = HashMap<String, Bitmap>()

    /** Forgets [key], so the next look reads it again: it may have just changed. */
    fun forget(key: String) {
        cache.remove(key)
    }

    /** The picture for [key], from the cache or the core; null if there is none. */
    suspend fun bitmap(key: String): Bitmap? {
        cache[key]?.let { return it }
        val bytes = withContext(Dispatchers.IO) { runCatching { read(key) }.getOrNull() } ?: return null
        val bmp = withContext(Dispatchers.Default) { SafeBitmap.decodeBytes(bytes) } ?: return null
        cache[key] = bmp
        return bmp
    }

    /** Shows the picture for [key] on [tv], which keeps its initial until it arrives. */
    fun apply(tv: TextView, key: String) {
        tv.tag = key
        cache[key]?.let { setPhoto(tv, it); return }
        activity.lifecycleScope.launch {
            val bmp = bitmap(key) ?: return@launch
            if (tv.tag == key) setPhoto(tv, bmp)
        }
    }

    /** The initial of [name] in a square, the look of a contact with no picture. */
    fun initial(tv: TextView, name: String) {
        tv.text = name.trim().firstOrNull()?.uppercase() ?: "?"
        tv.setBackgroundResource(R.drawable.avatar_square)
    }

    private fun setPhoto(tv: TextView, bmp: Bitmap) {
        val drawable = RoundedBitmapDrawableFactory.create(activity.resources, bmp)
        drawable.cornerRadius = activity.resources.displayMetrics.density * 10f
        tv.text = ""
        tv.background = drawable
    }

    private fun read(key: String): ByteArray? {
        val niix = core() ?: return null
        return when {
            key == SELF -> niix.picture()
            key.startsWith(CONTACT) -> key.removePrefix(CONTACT).toLongOrNull()?.let { niix.contactPicture(it) }
            key.startsWith(GROUP) -> key.removePrefix(GROUP).toLongOrNull()?.let { niix.groupPicture(it) }
            else -> null
        }
    }

    companion object {
        const val SELF = "self"
        private const val CONTACT = "c:"
        private const val GROUP = "g:"

        fun contact(id: Long) = "$CONTACT$id"

        fun group(conversation: Long) = "$GROUP$conversation"
    }
}
