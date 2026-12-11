package app.niix.ui

import android.content.Context
import android.content.Intent
import android.os.Bundle
import android.view.View
import android.widget.ImageView
import android.widget.TextView
import androidx.activity.OnBackPressedCallback
import androidx.lifecycle.lifecycleScope
import app.niix.ConnectionService
import app.niix.QrCodes
import app.niix.R
import app.niix.niixApp
import com.google.android.material.appbar.MaterialToolbar
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.niix_ffi.Standing

class LinkDeviceActivity : SecureActivity() {
    // ---- Lifecycle ----
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_link_device)
        findViewById<MaterialToolbar>(R.id.toolbar).setNavigationOnClickListener { leave() }
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() = leave()
        })
        setBackedOut(this, false)
        runCatching { ConnectionService.start(this) }
        showInvite()
        val core = app.niix ?: return
        lifecycleScope.launch {
            while (isActive) {
                val standing = withContext(Dispatchers.IO) { runCatching { core.standing() }.getOrNull() }
                if (standing == Standing.LINKED) {
                    toast(getString(R.string.link_done))
                    startActivity(
                        Intent(this@LinkDeviceActivity, HomeActivity::class.java)
                            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
                    )
                    finish()
                    return@launch
                }
                delay(1000)
            }
        }
    }

    private fun leave() {
        setBackedOut(this, true)
        withCore({ it.stopWaiting(getString(R.string.default_username)) }) {
            startActivity(Intent(this, HomeActivity::class.java))
            finish()
        }
    }

    private fun showInvite() {
        val core = app.niix ?: return
        lifecycleScope.launch {
            while (isActive) {
                val ready = withContext(Dispatchers.IO) { runCatching { core.torProgress()?.ready }.getOrNull() } == true
                val invite = if (ready) withContext(Dispatchers.IO) { runCatching { core.linkCode() }.getOrNull() } else null
                if (invite != null) {
                    val qr = withContext(Dispatchers.Default) { QrCodes.encode(invite, 1024) }
                    qr?.let {
                        findViewById<ImageView>(R.id.qr).apply {
                            setImageBitmap(it)
                            visibility = View.VISIBLE
                        }
                    }
                    findViewById<TextView>(R.id.status).setText(R.string.link_waiting_scan)
                    return@launch
                }
                delay(1500)
            }
        }
    }

    // ---- Constants ----
    companion object {
        private const val KEY_BACKED_OUT = "link_backed_out"

        fun backedOut(context: Context): Boolean = context.niixApp.uiPrefs.getBoolean(KEY_BACKED_OUT, false)

        fun setBackedOut(context: Context, value: Boolean) {
            context.niixApp.uiPrefs.edit().putBoolean(KEY_BACKED_OUT, value).apply()
        }
    }
}
