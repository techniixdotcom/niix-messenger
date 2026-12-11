package app.niix

import android.content.Context
import java.io.File
import uniffi.niix_ffi.Niix
import uniffi.niix_ffi.UpdateOffer

object Updater {
    private const val KEY_ENABLED = "update_check_enabled"
    private const val KEY_NEXT_CHECK = "next_update_check"
    private const val KEY_SHOWN_CODE = "update_shown_code"
    private const val KEY_SHOWN_AT = "update_shown_at"
    private const val DAY_MS = 24L * 60 * 60 * 1000
    private const val HOUR_MS = 60L * 60 * 1000

    fun available(niix: Niix?): Boolean =
        BuildConfig.UPDATES && niix != null && runCatching { niix.canUpdate() }.getOrDefault(false)

    fun enabled(context: Context): Boolean = context.niixApp.uiPrefs.getBoolean(KEY_ENABLED, true)

    fun setEnabled(context: Context, on: Boolean) {
        context.niixApp.uiPrefs.edit().putBoolean(KEY_ENABLED, on).apply()
    }

    fun untilNextCheck(context: Context): Long =
        (context.niixApp.uiPrefs.getLong(KEY_NEXT_CHECK, 0) - System.currentTimeMillis()).coerceAtLeast(0)

    fun scheduleNext(context: Context, worked: Boolean) {
        val wait = if (worked) DAY_MS + java.security.SecureRandom().nextInt((4 * HOUR_MS).toInt()) - 2 * HOUR_MS else HOUR_MS
        context.niixApp.uiPrefs.edit().putLong(KEY_NEXT_CHECK, System.currentTimeMillis() + wait).apply()
    }

    fun check(niix: Niix): UpdateOffer? = niix.checkForUpdate()

    fun shouldAnnounce(context: Context, offer: UpdateOffer): Boolean {
        val prefs = context.niixApp.uiPrefs
        val sameVersion = prefs.getLong(KEY_SHOWN_CODE, -1) == offer.code.toLong()
        return !sameVersion || System.currentTimeMillis() - prefs.getLong(KEY_SHOWN_AT, 0) >= DAY_MS
    }

    fun announced(context: Context, offer: UpdateOffer) {
        context.niixApp.uiPrefs.edit()
            .putLong(KEY_SHOWN_CODE, offer.code.toLong())
            .putLong(KEY_SHOWN_AT, System.currentTimeMillis())
            .apply()
    }

    fun displayVersion(context: Context, offer: UpdateOffer): String =
        if (offer.prerelease) context.getString(R.string.update_prerelease_version, offer.version) else offer.version

    fun downloadUrl(offer: UpdateOffer): String? = offer.url.takeIf { it.startsWith("https://") }

    fun removeOldDownloads(context: Context) {
        File(context.cacheDir, "updates").deleteRecursively()
    }
}
