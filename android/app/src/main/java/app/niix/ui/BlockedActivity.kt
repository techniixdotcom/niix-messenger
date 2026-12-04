package app.niix.ui

import android.os.Bundle
import android.view.View
import android.widget.LinearLayout
import android.widget.TextView
import app.niix.R
import com.google.android.material.appbar.MaterialToolbar
import uniffi.niix_ffi.ContactInfo

/** Everyone who's blocked, including requests that were blocked, and unblocking them. */
class BlockedActivity : SecureActivity() {

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_blocked)
        findViewById<MaterialToolbar>(R.id.toolbar).setNavigationOnClickListener { finish() }
        load()
    }

    private fun load() {
        withCore({ it.blocked() }) { blocked ->
            val list = findViewById<LinearLayout>(R.id.blocked_list)
            list.removeAllViews()
            blocked.forEach { list.addView(row(it)) }
            findViewById<TextView>(R.id.blocked_empty).visibility = if (blocked.isEmpty()) View.VISIBLE else View.GONE
        }
    }

    private fun row(peer: ContactInfo): TextView = TextView(this).apply {
        val address = "${peer.address.take(16)}…"
        text = if (peer.name.isNotBlank()) "${peer.name}\n$address" else address
        setTextColor(themeColor(R.attr.niixOnSurface))
        textSize = 15f
        setPadding(8, 24, 8, 24)
        setOnClickListener { confirmUnblock(peer) }
    }

    private fun confirmUnblock(peer: ContactInfo) {
        niixDialog(this)
            .setTitle(R.string.blocked_unblock_title)
            .setMessage(R.string.blocked_unblock_body)
            .setPositiveButton(R.string.menu_unblock) { _, _ ->
                withCore({ it.setBlocked(peer.id, false) }) {
                    toast(R.string.toast_unblocked)
                    load()
                }
            }
            .setNegativeButton(R.string.dialog_cancel, null)
            .show()
    }
}
