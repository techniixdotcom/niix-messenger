package app.niix

import android.content.Context
import android.os.Process
import android.os.SystemClock
import java.io.File

object StopEvidence {
    private const val FILE = "service_alive"
    private const val THRESHOLD_MILLIS = 30L * 60 * 1000

    @Volatile
    private var checked = false

    @Volatile
    private var gapAtStart: Long? = null

    private fun file(context: Context) = File(context.noBackupFilesDir, FILE)

    fun recordAlive(context: Context) {
        if (!checked) {
            checked = true
            gapAtStart = gap(context)
        }
        runCatching { file(context).writeText(System.currentTimeMillis().toString()) }
    }

    fun take(context: Context): Long? {
        val found = gapAtStart ?: if (!checked) gap(context) else null
        gapAtStart = null
        checked = true
        return found
    }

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
