package app.niix.ui

import android.content.Context
import android.view.View
import android.view.ViewGroup
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.EditText
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import app.niix.niixApp

class NiixKeyboardController(context: Context, private val panel: ViewGroup) {
    private val phoneKeyboard = usesPhoneKeyboard(context)
    private var activeField: EditText? = null

    private val keyboard = NiixKeyboard(
        context = context,
        container = panel,
        onKey = { key -> activeField?.let { insertAtSelection(it, key) } },
        onBackspace = { activeField?.let { deleteAtSelection(it) } },
        onDone = { activeField?.clearFocus(); hide() },
    )

    private var guarded = false
    private var rendered = false

    init {
        panel.visibility = View.GONE
    }

    fun attach(field: EditText, digits: Boolean = false) {
        if (phoneKeyboard && !digits) {
            field.showSoftInputOnFocus = true
            field.imeOptions = field.imeOptions or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
            return
        }
        if (!guarded) {
            guarded = true
            installSystemImeGuard()
        }
        field.showSoftInputOnFocus = false
        field.setOnFocusChangeListener { _, hasFocus ->
            if (hasFocus) {
                activeField = field
                globalActiveField = field
                hideSystemIme(field)
                if (keyboard.digitsOnly != digits || !rendered) {
                    keyboard.digitsOnly = digits
                    keyboard.render()
                    rendered = true
                }
                show()
            } else if (activeField === field) {
                activeField = null
                if (globalActiveField === field) globalActiveField = null
                hide()
            }
        }
        field.setOnClickListener { if (field.hasFocus()) show() }
    }

    private fun show() {
        panel.visibility = View.VISIBLE
    }

    private fun hide() {
        panel.visibility = View.GONE
    }

    fun reassertOnWindowFocus() {
        activeField?.let { hideSystemIme(it) }
    }

    private fun installSystemImeGuard() {
        val root = panel.rootView
        ViewCompat.setOnApplyWindowInsetsListener(root) { _, insets ->
            val field = globalActiveField
            if (field != null && insets.isVisible(WindowInsetsCompat.Type.ime())) {
                hideSystemIme(field)
            }
            insets
        }
    }

    private fun hideSystemIme(field: EditText) {
        val imm = field.context.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
        imm?.hideSoftInputFromWindow(field.windowToken, 0)
    }

    private fun insertAtSelection(field: EditText, key: String) {
        val length = field.text.length
        val start = field.selectionStart.coerceIn(0, length)
        val end = field.selectionEnd.coerceIn(0, length)
        field.text.replace(minOf(start, end), maxOf(start, end), key)
    }

    private fun deleteAtSelection(field: EditText) {
        val length = field.text.length
        val start = field.selectionStart.coerceIn(0, length)
        val end = field.selectionEnd.coerceIn(0, length)
        if (start != end) {
            field.text.delete(minOf(start, end), maxOf(start, end))
        } else if (start > 0) {
            field.text.delete(Character.offsetByCodePoints(field.text, start, -1), start)
        }
    }

    // ---- Constants ----
    companion object {
        private var globalActiveField: EditText? = null

        fun usesPhoneKeyboard(context: Context): Boolean {
            val default = !NiixKeyboard.supports(context.resources.configuration.locales[0].language)
            return runCatching {
                val prefs = context.niixApp.uiPrefs
                if (prefs.contains(KEY_PHONE_KEYBOARD)) prefs.getBoolean(KEY_PHONE_KEYBOARD, default) else default
            }.getOrDefault(default)
        }

        fun setUsesPhoneKeyboard(context: Context, phone: Boolean) {
            context.niixApp.uiPrefs.edit().putBoolean(KEY_PHONE_KEYBOARD, phone).apply()
        }

        private const val KEY_PHONE_KEYBOARD = "phone_keyboard"
    }
}
