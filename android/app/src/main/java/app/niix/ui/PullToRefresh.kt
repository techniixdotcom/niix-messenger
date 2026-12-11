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

object PullToRefresh {
    private const val TIMEOUT_MILLIS = 30_000L

    fun attach(activity: AppCompatActivity, layout: SwipeRefreshLayout, reload: () -> Unit) {
        layout.setColorSchemeColors(activity.themeColor(R.attr.niixPrimary))
        layout.setProgressBackgroundColorSchemeColor(activity.themeColor(R.attr.niixSurface))
        layout.setOnRefreshListener {
            val app = activity.niixApp
            runCatching { ConnectionService.start(activity) }
            activity.lifecycleScope.launch {
                val work = app.appScope.async {
                    val core = app.niix ?: return@async false
                    runCatching { core.retryNow() }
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
