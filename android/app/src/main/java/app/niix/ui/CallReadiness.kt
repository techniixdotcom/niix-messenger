package app.niix.ui

import android.app.Activity
import android.app.NotificationManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.Settings
import android.widget.Toast
import androidx.core.app.NotificationManagerCompat
import app.niix.R
import app.niix.niixApp

object CallReadiness {
    @Volatile private var askedThisRun = false

    @Volatile private var awaitingSettings: Problem? = null

    private enum class Problem { NOTIFICATIONS_OFF, FULL_SCREEN_OFF }

    fun notificationsAllowed(context: Context): Boolean =
        NotificationManagerCompat.from(context).areNotificationsEnabled()

    fun canRingFullScreen(context: Context): Boolean {
        if (Build.VERSION.SDK_INT < 34) return true
        return runCatching {
            context.getSystemService(NotificationManager::class.java).canUseFullScreenIntent()
        }.getOrDefault(false)
    }

    private fun problem(context: Context): Problem? = when {
        !notificationsAllowed(context) -> Problem.NOTIFICATIONS_OFF
        !canRingFullScreen(context) -> Problem.FULL_SCREEN_OFF
        else -> null
    }

    fun promptIfNeeded(activity: Activity, force: Boolean = false) {
        val problem = problem(activity) ?: return
        if (!force && (askedThisRun || dismissed(activity))) return
        askedThisRun = true
        val message = when (problem) {
            Problem.NOTIFICATIONS_OFF -> R.string.call_ring_notifications_off
            Problem.FULL_SCREEN_OFF -> R.string.call_ring_full_screen
        }
        niixDialog(activity)
            .setTitle(R.string.call_ring_title)
            .setMessage(message)
            .setPositiveButton(R.string.call_ring_open_settings) { _, _ -> openSettings(activity, problem) }
            .setNeutralButton(R.string.call_ring_dont_ask) { _, _ -> setDismissed(activity) }
            .setNegativeButton(R.string.dialog_cancel, null)
            .show()
    }

    fun onReturn(activity: Activity) {
        val sentFor = awaitingSettings ?: return
        awaitingSettings = null
        val problem = problem(activity)
        if (problem == null) {
            Toast.makeText(activity, R.string.call_ring_now_on, Toast.LENGTH_LONG).show()
            return
        }
        if (problem != sentFor) {
            promptIfNeeded(activity, force = true)
            return
        }
        niixDialog(activity)
            .setTitle(R.string.call_ring_title)
            .setMessage(
                when (problem) {
                    Problem.NOTIFICATIONS_OFF -> R.string.call_ring_notifications_still_off
                    Problem.FULL_SCREEN_OFF -> R.string.call_ring_full_screen_still_off
                },
            )
            .setPositiveButton(R.string.call_ring_try_again) { _, _ -> openSettings(activity, problem, appDetails = true) }
            .setNeutralButton(R.string.call_ring_dont_ask) { _, _ -> setDismissed(activity) }
            .setNegativeButton(R.string.dialog_cancel, null)
            .show()
    }

    private const val KEY_DISMISSED = "call_ring_prompt_dismissed"

    private fun dismissed(context: Context): Boolean =
        context.niixApp.uiPrefs.getBoolean(KEY_DISMISSED, false)

    private fun setDismissed(context: Context) {
        context.niixApp.uiPrefs.edit().putBoolean(KEY_DISMISSED, true).apply()
    }

    private fun openSettings(activity: Activity, problem: Problem, appDetails: Boolean = false) {
        awaitingSettings = problem
        val opened = when {
            appDetails -> false
            problem == Problem.NOTIFICATIONS_OFF -> start(
                activity,
                Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE, activity.packageName),
            )
            Build.VERSION.SDK_INT >= 34 -> start(
                activity,
                Intent(Settings.ACTION_MANAGE_APP_USE_FULL_SCREEN_INTENT, Uri.parse("package:${activity.packageName}")),
            )
            else -> false
        }
        if (!opened && !start(activity, Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.parse("package:${activity.packageName}")))) {
            awaitingSettings = null
        }
    }

    private fun start(activity: Activity, intent: Intent): Boolean =
        runCatching { activity.startActivity(intent) }.isSuccess
}
