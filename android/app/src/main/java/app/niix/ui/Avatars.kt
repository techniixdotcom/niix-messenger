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

class Avatars(private val activity: AppCompatActivity, private val core: () -> Niix?) {
    private val cache = HashMap<String, Bitmap>()

    fun forget(key: String) {
        cache.remove(key)
    }

    suspend fun bitmap(key: String): Bitmap? {
        cache[key]?.let { return it }
        val bytes = withContext(Dispatchers.IO) { runCatching { read(key) }.getOrNull() } ?: return null
        val bmp = withContext(Dispatchers.Default) { SafeBitmap.decodeBytes(bytes) } ?: return null
        cache[key] = bmp
        return bmp
    }

    fun apply(tv: TextView, key: String) {
        tv.tag = key
        cache[key]?.let { setPhoto(tv, it); return }
        activity.lifecycleScope.launch {
            val bmp = bitmap(key) ?: return@launch
            if (tv.tag == key) setPhoto(tv, bmp)
        }
    }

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

    // ---- Constants ----
    companion object {
        const val SELF = "self"
        private const val CONTACT = "c:"
        private const val GROUP = "g:"

        fun contact(id: Long) = "$CONTACT$id"

        fun group(conversation: Long) = "$GROUP$conversation"
    }
}
