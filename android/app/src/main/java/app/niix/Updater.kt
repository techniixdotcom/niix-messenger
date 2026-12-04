package app.niix

import android.content.Context
import java.io.File
import uniffi.niix_ffi.Niix
import uniffi.niix_ffi.UpdateOffer

/**
 * Tells the user about new versions. The core finds the newest version from a notice signed with
 * NiiX's update key (over Tor unless that was turned off). NiiX doesn't download or install it:
 * an app that installs its own updates is the kind Play Protect warns about. The user downloads
 * it, and Android installs it only if it is signed by the same developer as the installed app.
 */
object Updater {
    private const val KEY_ENABLED = "update_check_enabled"
    private const val KEY_NEXT_CHECK = "next_update_check"
    private const val KEY_SHOWN_CODE = "update_shown_code"
    private const val KEY_SHOWN_AT = "update_shown_at"
    private const val DAY_MS = 24L * 60 * 60 * 1000
    private const val HOUR_MS = 60L * 60 * 1000

    /** True if this build checks for new versions: the Play build is updated by Play. */
    fun available(niix: Niix?): Boolean =
        BuildConfig.UPDATES && niix != null && runCatching { niix.canUpdate() }.getOrDefault(false)

    /** Whether the automatic check is on. On by default. */
    fun enabled(context: Context): Boolean = context.niixApp.uiPrefs.getBoolean(KEY_ENABLED, true)

    fun setEnabled(context: Context, on: Boolean) {
        context.niixApp.uiPrefs.edit().putBoolean(KEY_ENABLED, on).apply()
    }

    /** Milliseconds until the next automatic check is due; 0 if now. */
    fun untilNextCheck(context: Context): Long =
        (context.niixApp.uiPrefs.getLong(KEY_NEXT_CHECK, 0) - System.currentTimeMillis()).coerceAtLeast(0)

    /**
     * Notes when to look next: in about a day after a check that worked, give or take a couple
     * of hours so checks don't line up into a pattern, or in an hour after one that didn't.
     */
    fun scheduleNext(context: Context, worked: Boolean) {
        val wait = if (worked) DAY_MS + java.security.SecureRandom().nextInt((4 * HOUR_MS).toInt()) - 2 * HOUR_MS else HOUR_MS
        context.niixApp.uiPrefs.edit().putLong(KEY_NEXT_CHECK, System.currentTimeMillis() + wait).apply()
    }

    /** Looks for a newer version. Slow: call off the main thread. */
    fun check(niix: Niix): UpdateOffer? = niix.checkForUpdate()

    /**
     * Whether an automatic check should tell the user about [offer]: a version they haven't been
     * told about yet, or one they were told about more than a day ago. Checking by hand always
     * tells them.
     */
    fun shouldAnnounce(context: Context, offer: UpdateOffer): Boolean {
        val prefs = context.niixApp.uiPrefs
        val sameVersion = prefs.getLong(KEY_SHOWN_CODE, -1) == offer.code.toLong()
        return !sameVersion || System.currentTimeMillis() - prefs.getLong(KEY_SHOWN_AT, 0) >= DAY_MS
    }

    /** Notes that the user has been told about [offer]. */
    fun announced(context: Context, offer: UpdateOffer) {
        context.niixApp.uiPrefs.edit()
            .putLong(KEY_SHOWN_CODE, offer.code.toLong())
            .putLong(KEY_SHOWN_AT, System.currentTimeMillis())
            .apply()
    }

    /** The version as shown to the user, marked if it is a pre-release. */
    fun displayVersion(context: Context, offer: UpdateOffer): String =
        if (offer.prerelease) context.getString(R.string.update_prerelease_version, offer.version) else offer.version

    /** The download address, only if it is https: the notice is signed, but this is checked anyway. */
    fun downloadUrl(offer: UpdateOffer): String? = offer.url.takeIf { it.startsWith("https://") }

    /** Deletes updates downloaded by versions that still installed them themselves. */
    fun removeOldDownloads(context: Context) {
        File(context.cacheDir, "updates").deleteRecursively()
    }
}
