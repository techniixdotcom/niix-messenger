package app.niix.ui

import android.content.Intent
import android.os.Bundle
import androidx.appcompat.app.AppCompatActivity
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsControllerCompat
import app.niix.NiixApp
import app.niix.R
import uniffi.niix_ffi.Niix

open class SecureActivity : AppCompatActivity() {
    protected val app: NiixApp get() = application as NiixApp

    protected val niix: Niix get() = app.niix ?: error("NiiX isn't running")

    private lateinit var shownTheme: NiixTheme

    // ---- Lifecycle ----
    override fun onCreate(savedInstanceState: Bundle?) {
        shownTheme = useNiixTheme()
        super.onCreate(savedInstanceState)
        applySystemBars()
        applyScreenshotPolicy()
    }

    private fun applySystemBars() {
        WindowCompat.setDecorFitsSystemWindows(window, false)
        val bg = themeColor(R.attr.niixBg)
        @Suppress("DEPRECATION")
        window.statusBarColor = bg
        @Suppress("DEPRECATION")
        window.navigationBarColor = bg
        WindowInsetsControllerCompat(window, window.decorView).apply {
            isAppearanceLightStatusBars = shownTheme.isLight
            isAppearanceLightNavigationBars = shownTheme.isLight
        }
    }

    protected open val showsWhileLocked: Boolean get() = false

    override fun onResume() {
        super.onResume()
        if (NiixTheme.current(this) != shownTheme) {
            recreate()
            return
        }
        applyScreenshotPolicy()
        if (showsWhileLocked) return
        val core = app.niix
        val open = core != null && app.isOpen()
        val passcode = runCatching { core?.hasPasscode() }.getOrNull() ?: false
        if (open && (!passcode || !app.lock.shouldLock())) {
            app.lock.reset()
            return
        }
        if (open) app.lockNow()
        startActivity(Intent(this, PasscodeActivity::class.java))
        finishAffinity()
    }
}
