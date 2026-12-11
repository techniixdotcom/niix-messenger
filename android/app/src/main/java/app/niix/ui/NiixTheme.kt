package app.niix.ui

import android.content.ComponentName
import android.content.Context
import android.content.pm.PackageManager
import android.util.TypedValue
import android.view.ContextThemeWrapper
import androidx.annotation.AttrRes
import androidx.annotation.ColorInt
import androidx.annotation.StringRes
import androidx.annotation.StyleRes
import androidx.appcompat.app.AppCompatActivity
import androidx.appcompat.app.AppCompatDelegate
import app.niix.R

enum class NiixTheme(
    private val key: String,
    @StyleRes val style: Int,
    @StringRes val label: Int,
    private val launcher: String,
    val isLight: Boolean = false,
) {
    PINK("pink", R.style.Theme_Niix_Pink, R.string.theme_pink, "app.niix.LauncherReal"),
    GREEN("green", R.style.Theme_Niix_Green, R.string.theme_green, "app.niix.LauncherGreen"),
    ORANGE("orange", R.style.Theme_Niix_Orange, R.string.theme_orange, "app.niix.LauncherOrange"),
    ROYAL_BLUE("royal_blue", R.style.Theme_Niix_RoyalBlue, R.string.theme_royal_blue, "app.niix.LauncherRoyalBlue"),
    LIGHT("light", R.style.Theme_Niix_Light, R.string.theme_light, "app.niix.LauncherLight", isLight = true),
    DARK("dark", R.style.Theme_Niix_Dark, R.string.theme_dark, "app.niix.LauncherDark");

    @ColorInt
    fun color(context: Context, @AttrRes attr: Int): Int = ContextThemeWrapper(context, style).themeColor(attr)

    @ColorInt
    fun accent(context: Context): Int = color(context, R.attr.niixPrimary)

    // ---- Constants ----
    companion object {
        private const val PREFS = "niix_theme"
        private const val KEY_THEME = "theme"

        fun current(context: Context): NiixTheme {
            val saved = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getString(KEY_THEME, null)
            return entries.firstOrNull { it.key == saved } ?: PINK
        }

        fun select(context: Context, theme: NiixTheme) {
            context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit().putString(KEY_THEME, theme.key).apply()
            applyToProcess(context)
        }

        fun applyToProcess(context: Context) {
            val theme = current(context)
            AppCompatDelegate.setDefaultNightMode(
                if (theme.isLight) AppCompatDelegate.MODE_NIGHT_NO else AppCompatDelegate.MODE_NIGHT_YES,
            )
            showIcon(context, theme)
        }

        private fun showIcon(context: Context, theme: NiixTheme) {
            val pm = context.packageManager
            fun set(entry: NiixTheme, on: Boolean) {
                val component = ComponentName(context.packageName, entry.launcher)
                val wanted = if (on) PackageManager.COMPONENT_ENABLED_STATE_ENABLED else PackageManager.COMPONENT_ENABLED_STATE_DISABLED
                if (pm.getComponentEnabledSetting(component) != wanted) {
                    runCatching { pm.setComponentEnabledSetting(component, wanted, PackageManager.DONT_KILL_APP) }
                }
            }
            set(theme, true)
            entries.filter { it != theme }.forEach { set(it, false) }
        }
    }
}

fun AppCompatActivity.useNiixTheme(): NiixTheme = NiixTheme.current(this).also { setTheme(it.style) }

@ColorInt
fun Context.themeColor(@AttrRes attr: Int): Int {
    val value = TypedValue()
    check(theme.resolveAttribute(attr, value, true)) { "the theme has no colour for ${resources.getResourceEntryName(attr)}" }
    return value.data
}
