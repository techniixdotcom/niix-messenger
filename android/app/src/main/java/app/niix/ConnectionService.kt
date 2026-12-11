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

class ConnectionService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    private var watch: Job? = null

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

    // ---- Constants ----
    companion object {
        private const val MARK_INTERVAL_MILLIS = 5L * 60 * 1000
        private const val PROGRESS_INTERVAL_MILLIS = 2_000L

        fun useMicrophone(context: Context, on: Boolean) {
            val service = running ?: return
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return
            var type = ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE.takeIf { on } ?: 0
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) type = type or ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
            runCatching { service.startForeground(Notifications.RUNNING_ID, Notifications.running(context), type) }
        }

        @Volatile
        private var running: ConnectionService? = null

        fun start(context: Context) {
            context.startForegroundService(Intent(context, ConnectionService::class.java))
        }

        fun stop(context: Context) {
            context.stopService(Intent(context, ConnectionService::class.java))
        }
    }
}
