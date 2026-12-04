package app.niix.ui

import android.app.Activity
import android.view.WindowManager
import app.niix.niixApp

/**
 * Sets or clears screenshot and screen-recording protection to match the user's setting. The
 * setting is kept outside the encrypted data, so the lock screen and setup follow it too.
 *
 * Call it from onResume, not just onCreate: FLAG_SECURE sticks to a window, so a screen opened
 * before the setting changed would keep the old behaviour.
 */
fun Activity.applyScreenshotPolicy() {
    val block = runCatching { niixApp.niix?.prefs()?.blockScreenshots }.getOrNull() ?: false
    if (block) {
        window.setFlags(WindowManager.LayoutParams.FLAG_SECURE, WindowManager.LayoutParams.FLAG_SECURE)
    } else {
        window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
    }
}
