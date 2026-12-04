package app.niix

import android.content.Context
import android.os.Process
import android.os.SystemClock
import java.io.File

/**
 * Notices when Android stopped NiiX in the background while the phone stayed on, so the main
 * screen can explain why messages arrived late. The running service leaves a mark every few
 * minutes; the time of day of the last one is all that is kept.
 */
object StopEvidence {
    private const val FILE = "service_alive"
    private const val THRESHOLD_MILLIS = 30L * 60 * 1000

    @Volatile
    private var checked = false

    @Volatile
    private var gapAtStart: Long? = null

    private fun file(context: Context) = File(context.noBackupFilesDir, FILE)

    /**
     * Called by the service every few minutes while it runs. The first call in a new process
     * looks at the previous mark before overwriting it: that is the evidence of whether the last
     * process was killed.
     */
    fun recordAlive(context: Context) {
        if (!checked) {
            checked = true
            gapAtStart = gap(context)
        }
        runCatching { file(context).writeText(System.currentTimeMillis().toString()) }
    }

    /** How long Android kept NiiX stopped before this process started, once; null if it didn't. */
    fun take(context: Context): Long? {
        val found = gapAtStart ?: if (!checked) gap(context) else null
        gapAtStart = null
        checked = true
        return found
    }

    /**
     * How long NiiX wasn't running while the phone stayed on, or null. A gap in the marks alone
     * proves nothing: a sleeping phone pauses the service without killing it. What shows it was
     * killed is that this process started after the last mark, and the phone hasn't restarted
     * since, which would explain it innocently.
     */
    private fun gap(context: Context): Long? = runCatching {
        val last = file(context).readText().trim().toLong()
        val nowWall = System.currentTimeMillis()
        val elapsed = SystemClock.elapsedRealtime()
        val bootedAt = nowWall - elapsed
        val processStartedAt = nowWall - (elapsed - Process.getStartElapsedRealtime())
        val gap = processStartedAt - last
        if (processStartedAt > last && bootedAt < last && gap > THRESHOLD_MILLIS) gap else null
    }.getOrNull()
}
