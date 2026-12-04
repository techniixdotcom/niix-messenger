package app.niix.ui

import android.content.Intent
import android.os.Bundle
import android.view.View
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import app.niix.R
import com.google.android.material.appbar.MaterialToolbar
import com.google.android.material.button.MaterialButton
import com.journeyapps.barcodescanner.ScanContract
import com.journeyapps.barcodescanner.ScanOptions
import uniffi.niix_ffi.DeviceEntry
import uniffi.niix_ffi.Standing

/** This account's devices: which ones there are, linking another, and removing one. */
class DevicesActivity : SecureActivity() {

    private val scan = registerForActivityResult(ScanContract()) { result ->
        result.contents?.let(::confirmLink)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_devices)
        findViewById<MaterialToolbar>(R.id.toolbar).setNavigationOnClickListener { finish() }
        findViewById<MaterialButton>(R.id.link_new).setOnClickListener {
            scan.launch(
                ScanOptions().apply {
                    setDesiredBarcodeFormats(ScanOptions.QR_CODE)
                    setPrompt(getString(R.string.scan_link_prompt))
                    setBeepEnabled(false)
                    setCaptureActivity(PortraitCaptureActivity::class.java)
                },
            )
        }
        findViewById<MaterialButton>(R.id.join_other).setOnClickListener {
            startActivity(Intent(this, LinkDeviceActivity::class.java))
        }
        load()
    }

    private fun load() {
        withCore({ it.standing() to it.devices() }) { (standing, devices) ->
            // Only the account's main device links others and removes them. A device set up to
            // join an account and not linked yet can go back to its code.
            findViewById<MaterialButton>(R.id.link_new).visibility = if (standing == Standing.MAIN) View.VISIBLE else View.GONE
            findViewById<MaterialButton>(R.id.join_other).visibility = if (standing == Standing.WAITING) View.VISIBLE else View.GONE
            val list = findViewById<LinearLayout>(R.id.device_list)
            list.removeAllViews()
            var number = 1
            devices.forEach { device ->
                list.addView(row(device, if (device.`this`) 0 else number++, standing == Standing.MAIN))
            }
        }
    }

    private fun row(device: DeviceEntry, number: Int, canRemove: Boolean): TextView = TextView(this).apply {
        val name = if (device.`this`) getString(R.string.devices_this) else getString(R.string.devices_other, number)
        text = "$name\n${device.address.take(16)}…"
        setTextColor(themeColor(R.attr.niixOnSurface))
        textSize = 15f
        setPadding(8, 24, 8, 24)
        if (!device.`this` && !device.main && canRemove) setOnClickListener { confirmRemove(device) }
    }

    private fun confirmRemove(device: DeviceEntry) {
        niixDialog(this)
            .setTitle(R.string.devices_remove_title)
            .setMessage(R.string.devices_remove_body)
            .setPositiveButton(R.string.devices_remove) { _, _ ->
                withCore({ it.unlinkDevice(device.address) }) {
                    longToast(getString(R.string.devices_removed))
                    load()
                }
            }
            .setNegativeButton(R.string.dialog_cancel, null)
            .showDestructive()
    }

    /**
     * Linking hands the other phone this account's key, so it's confirmed first: a code shown by
     * someone else and scanned in the belief it was something harmless would give them the account.
     */
    private fun confirmLink(code: String) {
        niixDialog(this)
            .setTitle(R.string.devices_link_confirm_title)
            .setMessage(R.string.devices_link_confirm_body)
            .setPositiveButton(R.string.devices_link_confirm) { _, _ -> link(code) }
            .setNegativeButton(R.string.dialog_cancel, null)
            .show()
    }

    private fun link(code: String) {
        longToast(getString(R.string.devices_linking))
        withCore({ it.linkDevice(code) }) {
            longToast(getString(R.string.devices_linked))
            load()
        }
    }

    private fun longToast(message: String) = Toast.makeText(this, message, Toast.LENGTH_LONG).show()
}
