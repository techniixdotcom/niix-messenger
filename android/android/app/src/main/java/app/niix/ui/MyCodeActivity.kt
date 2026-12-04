package app.niix.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.os.Bundle
import android.widget.ImageView
import android.widget.TextView
import androidx.lifecycle.lifecycleScope
import app.niix.QrCodes
import app.niix.R
import com.google.android.material.appbar.MaterialToolbar
import com.google.android.material.button.MaterialButton
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

class MyCodeActivity : SecureActivity() {

    private var shareCode: String = ""

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_my_code)
        findViewById<MaterialToolbar>(R.id.toolbar).setNavigationOnClickListener { finish() }
        findViewById<MaterialButton>(R.id.copy_button).setOnClickListener { copy() }
        load()
    }

    /**
     * Loads the share code, trying again until it can be read. People open this screen precisely
     * to share their code, so it keeps trying instead of showing a blank QR code. Tied to
     * lifecycleScope, so it stops when the screen goes away.
     */
    private fun load() {
        val core = app.niix ?: return
        lifecycleScope.launch {
            while (isActive) {
                val data = withContext(Dispatchers.IO) {
                    runCatching { Data(core.name(), core.fingerprint(), core.contactCode()) }.getOrNull()
                }
                if (data != null) {
                    findViewById<TextView>(R.id.username).text = data.username
                    findViewById<TextView>(R.id.fingerprint).text = data.fingerprint
                    shareCode = data.shareCode
                    findViewById<TextView>(R.id.share_code).text = shareCode
                    val qr = withContext(Dispatchers.Default) { QrCodes.encode(shareCode, 1024) }
                    qr?.let { findViewById<ImageView>(R.id.qr).setImageBitmap(it) }
                    return@launch
                }
                findViewById<TextView>(R.id.share_code).text = getString(R.string.share_code_pending)
                delay(1500)
            }
        }
    }

    private fun copy() {
        if (shareCode.isEmpty()) {
            toast(getString(R.string.share_code_pending))
            return
        }
        getSystemService(ClipboardManager::class.java)?.setPrimaryClip(ClipData.newPlainText("niix", shareCode))
        toast(getString(R.string.toast_copied))
    }

    private data class Data(val username: String, val fingerprint: String, val shareCode: String)
}
