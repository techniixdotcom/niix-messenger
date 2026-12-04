package app.niix

import android.app.AlarmManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.SystemClock

/**
 * Keeps the inactivity wipe working while nothing else of NiiX runs. The core checks the time
 * whenever it starts and while it runs; with "Disconnect when locked" nothing else of NiiX runs,
 * so a system alarm starts it every quarter of an hour while the wipe is on. Starting the
 * process is enough: the core erases everything at start if the time is up. The alarm is inexact
 * and doesn't wake the phone, so it costs next to nothing.
 */
class InactivityCheck : BroadcastReceiver() {

    override fun onReceive(context: Context, intent: Intent) {
        // The process has started, and with it the core, which checked. If it erased everything,
        // the alarm has nothing left to watch.
        schedule(context)
    }

    companion object {
        private const val INTERVAL_MILLIS = AlarmManager.INTERVAL_FIFTEEN_MINUTES

        /** Starts the alarm if the wipe is on, stops it if not. Safe to call any number of times. */
        fun schedule(context: Context) {
            val alarms = context.getSystemService(AlarmManager::class.java) ?: return
            val pending = PendingIntent.getBroadcast(
                context, 0, Intent(context, InactivityCheck::class.java),
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            val on = runCatching { (context.niixApp.niix?.prefs()?.wipeAfterHours ?: 0u) > 0u }.getOrDefault(false)
            if (on) {
                alarms.setInexactRepeating(
                    AlarmManager.ELAPSED_REALTIME,
                    SystemClock.elapsedRealtime() + INTERVAL_MILLIS,
                    INTERVAL_MILLIS,
                    pending,
                )
            } else {
                alarms.cancel(pending)
            }
        }
    }
}
