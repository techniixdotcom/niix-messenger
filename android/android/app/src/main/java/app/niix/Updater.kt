package app.niix

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.content.pm.PackageManager
import android.os.Build
import android.widget.Toast
import java.io.File
import uniffi.niix_ffi.Niix
import uniffi.niix_ffi.UpdateOffer

/**
 * In-app updates. The core finds the newest version from a notice signed with NiiX's update
 * key, and downloads it (over Tor unless that was turned off), checking it byte for byte against
 * the notice. Here the APK is checked once more (it must be NiiX, at the version announced) and
 * handed to Android, which installs it only if it is signed by the same developer as the
 * installed app, and only after the user says yes.
 */
object Updater {
    private const val KEY_ENABLED = "update_check_enabled"
    private const val KEY_NEXT_CHECK = "next_update_check"
    private const val DAY_MS = 24L * 60 * 60 * 1000
    private const val HOUR_MS = 60L * 60 * 1000

    /** True if this build updates itself: the Play build is updated by Play. */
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

    /** The version as shown to the user, marked if it is a pre-release. */
    fun displayVersion(context: Context, offer: UpdateOffer): String =
        if (offer.prerelease) context.getString(R.string.update_prerelease_version, offer.version) else offer.version

    /** Where [download] writes the offered version. */
    fun apkFile(context: Context, offer: UpdateOffer): File {
        val dir = File(context.cacheDir, "updates").apply { mkdirs() }
        return File(dir, "niix-${offer.code}.apk")
    }

    /**
     * Downloads the offered version to [apkFile]. Slow: call off the main thread. Returns a
     * problem in words, or null once it is downloaded and checked.
     */
    fun download(context: Context, niix: Niix, offer: UpdateOffer): String? {
        val apk = apkFile(context, offer)
        apk.parentFile?.listFiles()?.forEach { it.delete() }
        try {
            niix.downloadUpdate(apk.absolutePath)
        } catch (e: Exception) {
            apk.delete()
            return e.message ?: context.getString(R.string.update_err_download)
        }
        val info = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            context.packageManager.getPackageArchiveInfo(apk.absolutePath, PackageManager.PackageInfoFlags.of(0))
        } else {
            @Suppress("DEPRECATION")
            context.packageManager.getPackageArchiveInfo(apk.absolutePath, 0)
        }
        val code = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            info?.longVersionCode
        } else {
            @Suppress("DEPRECATION")
            info?.versionCode?.toLong()
        }
        if (info?.packageName != context.packageName || code != offer.code.toLong()) {
            apk.delete()
            return context.getString(R.string.update_err_signature)
        }
        return null
    }

    /** Hands a downloaded update to Android. Returns a problem in words, or null once asked. */
    fun install(context: Context, apk: File): String? = try {
        val installer = context.packageManager.packageInstaller
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL).apply {
            setAppPackageName(context.packageName)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_REQUIRED)
        }
        val session = installer.openSession(installer.createSession(params))
        session.use {
            apk.inputStream().use { input ->
                it.openWrite("niix.apk", 0, apk.length()).use { output ->
                    input.copyTo(output)
                    it.fsync(output)
                }
            }
            val done = PendingIntent.getBroadcast(
                context,
                0,
                Intent(context, UpdateReceiver::class.java).setPackage(context.packageName),
                PendingIntent.FLAG_MUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            it.commit(done.intentSender)
        }
        null
    } catch (e: Exception) {
        e.message ?: context.getString(R.string.error_unknown)
    } finally {
        apk.delete()
    }
}

/** Hears back from Android's installer: asks the user to confirm, or reports a failure. */
class UpdateReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        when (intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                val confirm = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent::class.java)
                } else {
                    @Suppress("DEPRECATION")
                    intent.getParcelableExtra(Intent.EXTRA_INTENT)
                }
                confirm?.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)?.let { runCatching { context.startActivity(it) } }
            }
            PackageInstaller.STATUS_SUCCESS, PackageInstaller.STATUS_FAILURE_ABORTED -> Unit
            else -> {
                val why = intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE).orEmpty()
                Toast.makeText(context, context.getString(R.string.toast_failed, why), Toast.LENGTH_LONG).show()
            }
        }
    }
}
