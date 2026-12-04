package app.niix.ui

import android.content.Intent
import android.os.Bundle
import androidx.appcompat.app.AppCompatActivity
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsControllerCompat
import app.niix.NiixApp
import app.niix.R
import uniffi.niix_ffi.Niix

/**
 * Every screen that shows something of the account. It only shows while NiiX is unlocked: once
 * locked, or a minute after the app was left with a passcode set, it goes to the lock screen.
 */
open class SecureActivity : AppCompatActivity() {

    protected val app: NiixApp get() = application as NiixApp

    /** The core. Screens of this kind only exist while it is open. */
    protected val niix: Niix get() = app.niix ?: error("NiiX isn't running")

    /** The theme this screen was made with, so it can follow a change made on another screen. */
    private lateinit var shownTheme: NiixTheme

    override fun onCreate(savedInstanceState: Bundle?) {
        shownTheme = useNiixTheme()
        super.onCreate(savedInstanceState)
        applySystemBars()
        applyScreenshotPolicy()
    }

    /** Bars in the theme's background, with dark icons on the Light theme and light ones otherwise. */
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

    /**
     * True for a screen that may show while the app is locked. Only the call screen is, and only
     * to say that a call is ringing: it shows nothing of the account.
     */
    protected open val showsWhileLocked: Boolean get() = false

    override fun onResume() {
        super.onResume()
        // The theme was changed in Settings while this screen sat behind it.
        if (NiixTheme.current(this) != shownTheme) {
            recreate()
            return
        }
        // On every resume, because FLAG_SECURE belongs to the window.
        applyScreenshotPolicy()
        if (showsWhileLocked) return
        val core = app.niix
        val open = core != null && app.isOpen()
        val passcode = runCatching { core?.hasPasscode() }.getOrNull() ?: false
        if (open && (!passcode || !app.lock.shouldLock())) {
            app.lock.reset()
            return
        }
        // Locked, or the timeout ran out while the timer couldn't run. The lock screen unlocks.
        if (open) app.lockNow()
        startActivity(Intent(this, PasscodeActivity::class.java))
        finishAffinity()
    }
}
