package app.niix

import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import uniffi.niix_ffi.Stage

/**
 * Keeps the process alive so messages can arrive with the app in the background: while NiiX is
 * open, and while it is locked but still receiving (unless "Disconnect when locked" is on).
 * There is no server to wake the phone: a device that isn't running can't be reached.
 */
class ConnectionService : Service() {

    override fun onBind(intent: Intent?): IBinder? = null

    private var watch: Job? = null

    /**
     * While running: a mark every few minutes, for noticing that Android stopped NiiX (see
     * [StopEvidence]), and Tor's progress in the notification while it connects, when that is
     * allowed to show.
     */
    private fun watch() {
        if (watch?.isActive == true) return
        val app = application as NiixApp
        watch = app.appScope.launch {
            var lastMark = 0L
            var lastShown: Int? = -1
            while (isActive) {
                val now = System.currentTimeMillis()
                if (now - lastMark >= MARK_INTERVAL_MILLIS) {
                    StopEvidence.recordAlive(this@ConnectionService)
                    lastMark = now
                }
                if (!Notifications.privacy(this@ConnectionService)) {
                    val progress = runCatching { app.niix?.torProgress() }.getOrNull()
                    val shown = progress?.let { if (it.ready) 100 else it.percent.toInt() }
                    if (shown != lastShown) {
                        Notifications.updateRunning(this@ConnectionService, shown)
                        lastShown = shown
                    }
                }
                delay(if (lastShown == 100) MARK_INTERVAL_MILLIS else PROGRESS_INTERVAL_MILLIS)
            }
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val type = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
        } else {
            0
        }
        startForeground(Notifications.RUNNING_ID, Notifications.running(this), type)
        // Restarted by the system after the process died, or started at boot: with nothing to
        // receive until the user opens the app, there is nothing to keep alive.
        val niix = (application as NiixApp).niix
        if (niix == null || (niix.stage() != Stage.OPEN && !niix.receivingWhileLocked())) {
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf()
            return START_NOT_STICKY
        }
        running = this
        watch()
        return START_STICKY
    }

    override fun onDestroy() {
        if (running === this) running = null
        watch?.cancel()
        watch = null
        super.onDestroy()
    }

    companion object {
        private const val MARK_INTERVAL_MILLIS = 5L * 60 * 1000
        private const val PROGRESS_INTERVAL_MILLIS = 2_000L

        /**
         * Lets the microphone go on with the screen off for the length of a call, or stops
         * that. Called while the app is in front (answering or calling), as Android requires.
         */
        fun useMicrophone(context: Context, on: Boolean) {
            val service = running ?: return
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return
            var type = ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE.takeIf { on } ?: 0
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) type = type or ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
            runCatching { service.startForeground(Notifications.RUNNING_ID, Notifications.running(context), type) }
        }

        @Volatile
        private var running: ConnectionService? = null

        /** Starts the service; call when the app has just been opened, or at boot. */
        fun start(context: Context) {
            context.startForegroundService(Intent(context, ConnectionService::class.java))
        }

        /** Stops the service; call when the app locks. */
        fun stop(context: Context) {
            context.stopService(Intent(context, ConnectionService::class.java))
        }
    }
}
