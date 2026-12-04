package app.niix.ui

import android.widget.TextView
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import androidx.lifecycle.lifecycleScope
import app.niix.R
import app.niix.Updater
import app.niix.niixApp
import com.google.android.material.progressindicator.LinearProgressIndicator
import java.io.File
import java.util.Locale
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.niix_ffi.UpdateOffer

/**
 * Downloads an update behind a dialog with percentage, size, a progress bar and Cancel. Used by
 * both the manual check in Settings and the automatic one on the home screen, so they behave the
 * same.
 */
object UpdateDownloadDialog {

    /** How often the progress is read from the file being written. */
    private const val UI_INTERVAL_MILLIS = 250L

    fun start(activity: AppCompatActivity, offer: UpdateOffer, onReady: (File) -> Unit) {
        val core = activity.niixApp.niix ?: return
        val view = activity.layoutInflater.inflate(R.layout.dialog_update_progress, null)
        val status = view.findViewById<TextView>(R.id.update_status)
        val size = view.findViewById<TextView>(R.id.update_size)
        val bar = view.findViewById<LinearProgressIndicator>(R.id.update_progress)
        status.setText(R.string.update_connecting)

        var cancelled = false
        val dialog = niixDialog(activity)
            .setTitle(R.string.update_downloading_title)
            .setView(view)
            .setCancelable(false)
            .setNegativeButton(R.string.dialog_cancel) { _, _ -> cancelled = true }
            .show()

        val apk = Updater.apkFile(activity, offer)
        val total = offer.size.toLong()
        activity.lifecycleScope.launch {
            val work = activity.niixApp.appScope.async { Updater.download(activity.applicationContext, core, offer) }
            while (work.isActive && dialog.isShowing) {
                val downloaded = withContext(Dispatchers.IO) { apk.length() }
                if (downloaded > 0 && total > 0) {
                    val percent = (downloaded * 100 / total).toInt().coerceIn(0, 100)
                    status.text = activity.getString(R.string.update_downloading_percent, percent)
                    size.text = activity.getString(R.string.update_downloading_size, megabytes(downloaded), megabytes(total))
                    // Indeterminate to determinate works while visible, but not the other way
                    // round, so the bar never goes back.
                    bar.isIndeterminate = false
                    bar.setProgressCompat(percent, true)
                    if (downloaded >= total) {
                        status.setText(R.string.update_verifying)
                        // Too late to cancel once the file is here.
                        dialog.getButton(AlertDialog.BUTTON_NEGATIVE)?.isEnabled = false
                    }
                }
                delay(UI_INTERVAL_MILLIS)
            }
            val problem = work.await()
            if (dialog.isShowing) dialog.dismiss()
            // Cancelling isn't an error, so no message; what was downloaded goes.
            if (cancelled || activity.isFinishing || activity.isDestroyed) {
                withContext(Dispatchers.IO) { apk.delete() }
                return@launch
            }
            if (problem != null) {
                activity.toast(activity.getString(R.string.toast_failed, problem))
            } else {
                onReady(apk)
            }
        }
    }

    private fun megabytes(bytes: Long): String =
        String.format(Locale.getDefault(), "%.1f MB", bytes / 1_000_000.0)
}
