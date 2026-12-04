package app.niix.ui

import androidx.appcompat.app.AppCompatActivity
import androidx.lifecycle.lifecycleScope
import androidx.swiperefreshlayout.widget.SwipeRefreshLayout
import app.niix.ConnectionService
import app.niix.R
import app.niix.niixApp
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Pull down to retry anything waiting to send and check the relays again. Shared by the home
 * screen and conversations.
 */
object PullToRefresh {

    /** How long the spinner waits. Everything goes over Tor, where a slow circuit can take a while. */
    private const val TIMEOUT_MILLIS = 30_000L

    fun attach(activity: AppCompatActivity, layout: SwipeRefreshLayout, reload: () -> Unit) {
        layout.setColorSchemeColors(activity.themeColor(R.attr.niixPrimary))
        layout.setProgressBackgroundColorSchemeColor(activity.themeColor(R.attr.niixSurface))
        layout.setOnRefreshListener {
            val app = activity.niixApp
            // Does nothing if it is already running.
            runCatching { ConnectionService.start(activity) }
            activity.lifecycleScope.launch {
                // Runs in the app scope, so leaving the screen or timing out only stops the
                // spinner; the work itself finishes.
                val work = app.appScope.async {
                    val core = app.niix ?: return@async false
                    runCatching { core.retryNow() }
                    // Connected once Tor is up; the retry itself goes on in the core.
                    var ready = false
                    while (!ready) {
                        val progress = runCatching { core.torProgress() }.getOrNull() ?: return@async false
                        ready = progress.ready
                        if (!ready) delay(500)
                    }
                    true
                }
                val reached = withTimeoutOrNull(TIMEOUT_MILLIS) { work.await() }
                work.cancel()
                layout.isRefreshing = false
                reload()
                val message = when (reached) {
                    null -> R.string.refresh_still_checking
                    false -> R.string.refresh_offline
                    true -> null
                }
                message?.let { activity.toast(it) }
            }
        }
    }
}
