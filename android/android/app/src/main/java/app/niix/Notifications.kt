package app.niix

import android.Manifest
import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import app.niix.ui.HomeActivity
import app.niix.ui.NiixTheme

/**
 * The app's notifications. A message notification never says who wrote or what: notifications
 * are shown on lock screens and kept by the system. One id for every message, since separate
 * ones per chat would show anyone glancing at the phone how many people are writing.
 */
object Notifications {
    const val RUNNING_ID = 1
    private const val MESSAGE_ID = 2
    private const val KEY_PRIVACY = "notification_privacy"

    /** "Hide app activity from lock screen": on by default. */
    fun privacy(context: Context): Boolean = context.niixApp.uiPrefs.getBoolean(KEY_PRIVACY, true)

    fun setPrivacy(context: Context, on: Boolean) {
        context.niixApp.uiPrefs.edit().putBoolean(KEY_PRIVACY, on).apply()
    }

    private fun open(context: Context): PendingIntent = PendingIntent.getActivity(
        context,
        0,
        Intent(context, HomeActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    /**
     * The permanent notification a foreground service must show. With privacy on it only ever
     * says "Running" and stays off the lock screen; otherwise it shows how far Tor has got.
     */
    fun running(context: Context, progress: Int? = null): Notification {
        val privacy = privacy(context)
        val text = when {
            privacy -> context.getString(R.string.notif_running_private)
            progress != null && progress < 100 -> context.getString(R.string.notif_connecting, progress)
            else -> context.getString(R.string.notif_running)
        }
        return Notification.Builder(context, NiixApp.CHANNEL_RUNNING)
            .setSmallIcon(R.drawable.ic_notify)
            .setColor(NiixTheme.current(context).accent(context))
            .setContentTitle(context.getString(R.string.app_name))
            .setContentText(text)
            .setContentIntent(open(context))
            .setOngoing(true)
            .setShowWhen(false)
            .setVisibility(if (privacy) Notification.VISIBILITY_SECRET else Notification.VISIBILITY_PRIVATE)
            .build()
    }

    /** Shows the running notification again, with Tor's progress. */
    fun updateRunning(context: Context, progress: Int?) {
        if (!allowed(context)) return
        runCatching { context.getSystemService(NotificationManager::class.java)?.notify(RUNNING_ID, running(context, progress)) }
    }

    /** "New message", once however many arrive, until the app is opened. */
    fun newMessage(context: Context) {
        if (!allowed(context)) return
        val notification = Notification.Builder(context, NiixApp.CHANNEL_MESSAGES)
            .setSmallIcon(R.drawable.ic_notify)
            .setColor(NiixTheme.current(context).accent(context))
            .setContentTitle(context.getString(R.string.app_name))
            .setContentText(context.getString(R.string.notif_new_message_generic))
            .setContentIntent(open(context))
            .setAutoCancel(true)
            .setVisibility(Notification.VISIBILITY_PRIVATE)
            .setCategory(Notification.CATEGORY_MESSAGE)
            .build()
        runCatching { context.getSystemService(NotificationManager::class.java)?.notify(MESSAGE_ID, notification) }
    }

    /** Takes the message notification away: the app is being looked at. */
    fun clearMessages(context: Context) {
        context.getSystemService(NotificationManager::class.java)?.cancel(MESSAGE_ID)
    }

    /** Takes every notification away but the running one: after a wipe nothing may hint at what was. */
    fun clearAll(context: Context) {
        val manager = context.getSystemService(NotificationManager::class.java) ?: return
        manager.activeNotifications.filter { it.id != RUNNING_ID }.forEach { manager.cancel(it.tag, it.id) }
    }

    private fun allowed(context: Context): Boolean =
        context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
}
