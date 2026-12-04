package app.niix

import android.app.Activity
import android.app.Application
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock

/**
 * Locks the app once it has been in the background for a minute, without waiting for it to be
 * opened again. Locking stops the engine and drops its keys from memory, so a memory dump of an
 * unlocked phone no longer finds them. Messages that arrive while locked wait, still encrypted,
 * until the next unlock.
 *
 * Counts started screens rather than reacting to one screen stopping: moving from one screen to
 * the next stops the first while the app is still in front. While [keepUnlocked] says so (a call
 * is going on) it waits for as long as it lasts: locking mid-call would only cut the call off.
 */
class LockController(
    private val lockApp: () -> Unit,
    private val keepUnlocked: () -> Boolean = { false },
) : Application.ActivityLifecycleCallbacks {

    private val handler = Handler(Looper.getMainLooper())
    private val lockNow = Runnable { lockOrHold() }
    private var startedScreens = 0

    @Volatile
    private var started = 0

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
        started = startedScreens
    }

    override fun onActivityStopped(activity: Activity) {
        startedScreens = (startedScreens - 1).coerceAtLeast(0)
        started = startedScreens
        if (startedScreens == 0 && !activity.isChangingConfigurations) {
            backgroundedAt = SystemClock.elapsedRealtime()
            handler.postDelayed(lockNow, TIMEOUT_MILLIS)
        }
    }

    /**
     * Checked when a screen comes back, for when the timer didn't get to run: its clock stops
     * while the phone is asleep.
     */
    fun shouldLock(): Boolean =
        !runCatching(keepUnlocked).getOrDefault(false) &&
            backgroundedAt != 0L &&
            SystemClock.elapsedRealtime() - backgroundedAt >= TIMEOUT_MILLIS

    /** Whether any NiiX screen is started, i.e. the app is in front. Main thread only. */
    fun isInForeground(): Boolean = startedScreens > 0

    /** The same, from any thread. */
    fun isInForegroundSafe(): Boolean = started > 0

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
