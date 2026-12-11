package app.niix

import android.app.Activity
import android.app.Application
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock

class LockController(
    private val lockApp: () -> Unit,
    private val keepUnlocked: () -> Boolean = { false },
) : Application.ActivityLifecycleCallbacks {
    private val handler = Handler(Looper.getMainLooper())
    private val lockNow = Runnable { lockOrHold() }
    @Volatile
    private var startedScreens = 0

    @Volatile
    private var backgroundedAt: Long = 0L

    private fun lockOrHold() {
        if (runCatching(keepUnlocked).getOrDefault(false)) {
            handler.postDelayed(lockNow, HOLD_RECHECK_MILLIS)
            return
        }
        lockApp()
    }

    override fun onActivityStarted(activity: Activity) {
        if (startedScreens++ == 0) handler.removeCallbacks(lockNow)
    }

    override fun onActivityStopped(activity: Activity) {
        startedScreens = (startedScreens - 1).coerceAtLeast(0)
        if (startedScreens == 0 && !activity.isChangingConfigurations) {
            backgroundedAt = SystemClock.elapsedRealtime()
            handler.postDelayed(lockNow, TIMEOUT_MILLIS)
        }
    }

    fun shouldLock(): Boolean =
        !runCatching(keepUnlocked).getOrDefault(false) &&
            backgroundedAt != 0L &&
            SystemClock.elapsedRealtime() - backgroundedAt >= TIMEOUT_MILLIS

    fun isInForeground(): Boolean = startedScreens > 0

    fun reset() {
        backgroundedAt = 0L
    }

    override fun onActivityCreated(activity: Activity, savedInstanceState: Bundle?) = Unit
    override fun onActivityResumed(activity: Activity) = Unit
    override fun onActivityPaused(activity: Activity) = Unit
    override fun onActivitySaveInstanceState(activity: Activity, outState: Bundle) = Unit
    override fun onActivityDestroyed(activity: Activity) = Unit

    private companion object {
        const val TIMEOUT_MILLIS = 60_000L
        const val HOLD_RECHECK_MILLIS = 15_000L
    }
}
