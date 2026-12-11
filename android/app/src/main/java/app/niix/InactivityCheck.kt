package app.niix

import android.app.AlarmManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.SystemClock

class InactivityCheck : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        schedule(context)
    }

    // ---- Constants ----
    companion object {
        private const val INTERVAL_MILLIS = AlarmManager.INTERVAL_FIFTEEN_MINUTES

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
