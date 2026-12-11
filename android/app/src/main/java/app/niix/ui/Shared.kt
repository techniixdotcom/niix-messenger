package app.niix.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.BlurMaskFilter
import android.os.Build
import android.os.PersistableBundle
import android.view.View
import android.widget.TextView
import android.widget.Toast
import androidx.annotation.StringRes
import androidx.appcompat.app.AppCompatActivity
import androidx.lifecycle.lifecycleScope
import app.niix.R
import app.niix.tr
import app.niix.trf
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.niix_ffi.ChatInfo
import uniffi.niix_ffi.ContactInfo
import uniffi.niix_ffi.Niix
import uniffi.niix_ffi.NoticeInfo
import uniffi.niix_ffi.NoticeKind

// ---- CallAvailability ----
enum class CallAvailability { READY, WAITING_FOR_THEM, NOT_ALLOWED, NEEDS_VERIFICATION, UNAVAILABLE }

fun callAvailability(contact: ContactInfo?): CallAvailability = when {
    contact == null || contact.blocked || !contact.accepted -> CallAvailability.UNAVAILABLE
    contact.calls && contact.theyAllowCalls -> CallAvailability.READY
    contact.calls -> CallAvailability.WAITING_FOR_THEM
    !contact.verified -> CallAvailability.NEEDS_VERIFICATION
    else -> CallAvailability.NOT_ALLOWED
}

// ---- Revealed ----
object Revealed {
    private val ids = HashSet<Long>()

    @Synchronized
    fun contains(message: Long): Boolean = message in ids

    @Synchronized
    fun add(message: Long) {
        ids.add(message)
    }

    @Synchronized
    fun clear() = ids.clear()
}

fun clock(millis: Long): String {
    val secs = (millis / 1000).coerceAtLeast(0)
    return "%d:%02d".format(secs / 60, secs % 60)
}

fun noticeText(notice: NoticeInfo, by: String?): String {
    val text = notice.text
    return when (notice.kind) {
        NoticeKind.CREATED -> if (by == null) trf("You made the group “{group}”", "group" to text) else trf("{name} made the group “{group}”", "name" to by, "group" to text)
        NoticeKind.RENAMED -> if (by == null) trf("You renamed the group to “{group}”", "group" to text) else trf("{name} renamed the group to “{group}”", "name" to by, "group" to text)
        NoticeKind.ADDED -> if (by == null) trf("You added {people}", "people" to text) else trf("{name} added {people}", "name" to by, "people" to text)
        NoticeKind.REMOVED -> if (by == null) trf("You removed {people}", "people" to text) else trf("{name} removed {people}", "name" to by, "people" to text)
        NoticeKind.LEFT -> if (by == null) tr("You left the group") else trf("{name} left the group", "name" to by)
        NoticeKind.ADDED_YOU -> trf("{name} added you back", "name" to (by ?: ""))
        NoticeKind.REMOVED_YOU -> trf("{name} removed you from the group", "name" to (by ?: ""))
        NoticeKind.CALL_OUTGOING -> text.toLongOrNull()?.let { trf("Outgoing call · {length}", "length" to clock(it * 1000)) } ?: tr("Outgoing call, not answered")
        NoticeKind.CALL_INCOMING -> text.toLongOrNull()?.let { trf("Incoming call · {length}", "length" to clock(it * 1000)) } ?: tr("Incoming call")
        NoticeKind.CALL_MISSED -> tr("Missed call")
        NoticeKind.CALL_DECLINED -> tr("Declined call")
        NoticeKind.ADMIN_CHANGED -> when {
            by == null -> trf("You made {name} the admin", "name" to text)
            text.isEmpty() -> trf("{name} made you the admin", "name" to by)
            else -> trf("{name} made {admin} the admin", "name" to by, "admin" to text)
        }
    }
}

fun chatPreview(context: Context, chat: ChatInfo): String {
    chat.lastNotice?.let { return noticeText(it, chat.lastSender) }
    if (chat.lastHasFile) return context.getString(R.string.attachment_label)
    return chat.lastBody?.takeIf { it.isNotEmpty() } ?: context.getString(R.string.no_messages)
}

fun Context.toast(message: String) = Toast.makeText(this, message, Toast.LENGTH_SHORT).show()

fun Context.toast(message: Int) = Toast.makeText(this, message, Toast.LENGTH_SHORT).show()

fun TextView.setBlurred(on: Boolean) {
    if (on) {
        setLayerType(View.LAYER_TYPE_SOFTWARE, null)
        paint.maskFilter = BlurMaskFilter((textSize / 2.2f).coerceAtLeast(4f), BlurMaskFilter.Blur.NORMAL)
    } else {
        paint.maskFilter = null
        setLayerType(View.LAYER_TYPE_NONE, null)
    }
    invalidate()
}

fun Context.copyText(text: String, @StringRes confirm: Int, sensitive: Boolean = false) {
    val clip = ClipData.newPlainText("", text)
    if (sensitive) {
        clip.description.extras = PersistableBundle().apply { putBoolean("android.content.extra.IS_SENSITIVE", true) }
    }
    getSystemService(ClipboardManager::class.java)?.setPrimaryClip(clip)
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) toast(confirm)
}

fun Context.dp(value: Int): Int = (value * resources.displayMetrics.density).toInt()

fun <T> AppCompatActivity.withCore(work: (Niix) -> T, done: (T) -> Unit = {}) {
    val core = (application as app.niix.NiixApp).niix ?: return
    lifecycleScope.launch {
        val result = withContext(Dispatchers.IO) { runCatching { work(core) } }
        if (isFinishing || isDestroyed) return@launch
        result.fold(done) { problem -> toast(getString(R.string.toast_failed, problem.message.orEmpty())) }
    }
}

fun AppCompatActivity.showTimerDialog(conversation: (Niix) -> Long, done: () -> Unit = {}) {
    val labels = arrayOf(
        getString(R.string.timer_off),
        getString(R.string.timer_5min),
        getString(R.string.timer_1hour),
        getString(R.string.timer_1day),
        getString(R.string.timer_1week),
    )
    val seconds = intArrayOf(0, 5 * 60, 60 * 60, 24 * 60 * 60, 7 * 24 * 60 * 60)
    val note = TextView(this).apply {
        setText(R.string.timer_limits_note)
        textSize = 13f
        setTextColor(themeColor(R.attr.niixOnSurfaceMuted))
        val pad = dp(20)
        setPadding(pad, pad / 2, pad, pad / 2)
    }
    niixDialog(this)
        .setTitle(R.string.timer_title)
        .setView(note)
        .setItems(labels) { _, which ->
            withCore({ it.setTimer(conversation(it), seconds[which].toUInt()) }) {
                toast(R.string.toast_timer_set)
                done()
            }
        }
        .show()
}

fun AppCompatActivity.wipeEverything(before: () -> Unit = {}) {
    val core = (application as app.niix.NiixApp).niix ?: return
    lifecycleScope.launch {
        withContext(Dispatchers.IO) {
            runCatching { core.wipeEverywhere() }.onFailure { runCatching { core.wipe() } }
        }
        before()
        wiped(this@wipeEverything)
    }
}

fun wiped(context: Context) {
    Revealed.clear()
    app.niix.TempFiles.purge(context)
    runCatching { app.niix.ConnectionService.stop(context) }
    app.niix.Notifications.clearAll(context)
    runCatching { context.getSystemService(android.content.ClipboardManager::class.java)?.clearPrimaryClip() }
    (context.applicationContext as app.niix.NiixApp).renewDeviceSecret()
    runCatching {
        context.startActivity(
            android.content.Intent(context, OnboardingActivity::class.java)
                .addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK or android.content.Intent.FLAG_ACTIVITY_CLEAR_TASK),
        )
    }
}
