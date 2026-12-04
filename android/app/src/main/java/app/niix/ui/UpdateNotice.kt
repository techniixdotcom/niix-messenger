package app.niix.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.net.Uri
import androidx.appcompat.app.AppCompatActivity
import app.niix.R
import app.niix.Updater
import java.util.Locale
import uniffi.niix_ffi.UpdateOffer

/**
 * Tells the user a new version is available, with what changed, and lets them open the download
 * in their browser or copy its address (to open it in Tor Browser, say). Used by both the manual
 * check in Settings and the automatic one on the home screen, so they behave the same.
 */
object UpdateNotice {

    fun show(activity: AppCompatActivity, offer: UpdateOffer) {
        if (activity.isFinishing || activity.isDestroyed) return
        val version = Updater.displayVersion(activity, offer)
        val notes = offer.notes.ifBlank { activity.getString(R.string.update_no_changelog) }
        val url = Updater.downloadUrl(offer)
        val message = buildString {
            append(notes)
            append("\n\n")
            append(activity.getString(R.string.update_how_to, megabytes(offer.size.toLong())))
        }
        val dialog = niixDialog(activity)
            .setTitle(activity.getString(R.string.update_available_title, version))
            .setMessage(message)
            .setNegativeButton(R.string.dialog_close, null)
        if (url != null) {
            dialog.setPositiveButton(R.string.update_download) { _, _ -> open(activity, url) }
            dialog.setNeutralButton(R.string.update_copy_link) { _, _ -> copy(activity, url) }
        }
        dialog.show()
        Updater.announced(activity, offer)
    }

    private fun open(activity: AppCompatActivity, url: String) {
        runCatching { activity.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(url))) }
            .onFailure {
                copy(activity, url)
                activity.toast(activity.getString(R.string.setting_source_no_browser))
            }
    }

    private fun copy(activity: AppCompatActivity, url: String) {
        activity.getSystemService(ClipboardManager::class.java)?.setPrimaryClip(ClipData.newPlainText("NiiX update", url))
        activity.toast(activity.getString(R.string.toast_copied))
    }

    private fun megabytes(bytes: Long): String = String.format(Locale.getDefault(), "%.1f MB", bytes / 1_048_576.0)
}
