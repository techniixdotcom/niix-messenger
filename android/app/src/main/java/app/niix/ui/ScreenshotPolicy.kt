package app.niix.ui

import android.app.Activity
import android.os.Build
import android.view.WindowManager
import app.niix.niixApp

fun Activity.applyScreenshotPolicy() {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) setRecentsScreenshotEnabled(false)
    val block = runCatching { niixApp.niix?.prefs()?.blockScreenshots }.getOrNull() ?: true
    if (block) {
        window.setFlags(WindowManager.LayoutParams.FLAG_SECURE, WindowManager.LayoutParams.FLAG_SECURE)
    } else {
        window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
    }
}
