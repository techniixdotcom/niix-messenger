package app.niix.ui

import android.view.Gravity
import android.view.ViewGroup
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import app.niix.QrCodes
import app.niix.R
import com.google.android.material.bottomsheet.BottomSheetDialog
import com.google.android.material.button.MaterialButton

/** Renaming a contact or group and checking a safety number, shared by the chat, the main screen and the profile. */
internal class ContactDialogs(private val activity: AppCompatActivity) {

    private var renameKeyboard: NiixKeyboardController? = null

    /** For the activity's onWindowFocusChanged, which can take the rename sheet's keyboard away. */
    fun reassertKeyboard() {
        renameKeyboard?.reassertOnWindowFocus()
    }

    /**
     * Renames a contact, or with [group] a group (for everyone in it). [onRenamed] gets the new
     * name once it is stored.
     */
    fun rename(contact: Long?, group: Long?, current: String, onRenamed: (String) -> Unit) {
        val sheet = BottomSheetDialog(activity)
        val field = NiixEditField.create(activity, activity.getString(R.string.hint_contact_name)).apply {
            setText(current)
            setSelection(text.length)
        }
        val keyboardPanel = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(activity.dp(4), activity.dp(6), activity.dp(4), activity.dp(10))
        }
        val saveButton = MaterialButton(activity).apply { text = activity.getString(R.string.dialog_save) }
        // No background of its own: the sheet's glass shows through.
        val content = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(activity.dp(20), activity.dp(20), activity.dp(20), activity.dp(10))
            addView(
                TextView(activity).apply {
                    text = activity.getString(R.string.menu_rename)
                    setTextColor(activity.themeColor(R.attr.niixOnSurface))
                    textSize = 17f
                    setPadding(0, 0, 0, activity.dp(14))
                },
            )
            addView(field, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
            addView(
                saveButton,
                LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT).also {
                    it.topMargin = activity.dp(14)
                },
            )
            addView(keyboardPanel)
        }
        renameKeyboard = NiixKeyboardController(activity, keyboardPanel).apply { attach(field) }

        saveButton.setOnClickListener {
            val newName = field.text.toString().trim()
            if (newName.isNotEmpty()) {
                activity.withCore({ core ->
                    when {
                        group != null -> core.renameGroup(group, newName)
                        contact != null -> core.renameContact(contact, newName)
                        else -> Unit
                    }
                }) { onRenamed(newName) }
            }
            sheet.dismiss()
        }
        sheet.setContentView(content)
        sheet.setOnDismissListener { renameKeyboard = null }
        sheet.show()
        field.requestFocus()
    }

    /** The safety number as digits and a QR code, with the option to mark the contact verified. */
    fun showSafetyNumber(contact: Long, onVerified: () -> Unit) {
        activity.withCore({ it.safetyNumber(contact) }) { number ->
            if (number == null) {
                activity.toast(R.string.toast_no_session)
                return@withCore
            }
            val digits = TextView(activity).apply {
                setPadding(48, 32, 48, 16)
                textSize = 16f
                setTextIsSelectable(true)
                text = formatted(number)
            }
            val code = ImageView(activity).apply { QrCodes.encode(number, 480)?.let { setImageBitmap(it) } }
            val column = LinearLayout(activity).apply {
                orientation = LinearLayout.VERTICAL
                gravity = Gravity.CENTER_HORIZONTAL
                setPadding(32, 24, 32, 8)
                addView(digits)
                addView(code)
            }
            niixDialog(activity)
                .setTitle(R.string.action_safety_number)
                .setMessage(R.string.safety_number_explainer)
                .setView(column)
                .setPositiveButton(R.string.action_mark_verified) { _, _ -> markVerified(contact, onVerified) }
                .setNegativeButton(R.string.dialog_close, null)
                .show()
        }
    }

    private fun markVerified(contact: Long, onVerified: () -> Unit) {
        activity.withCore({ it.setVerified(contact, true) }) {
            activity.toast(R.string.toast_verified)
            onVerified()
        }
    }

    private companion object {
        /** Twelve groups of five digits, four to a line, as both phones show them. */
        fun formatted(number: String): String =
            number.filter { it.isDigit() }.chunked(5).chunked(4).joinToString("\n") { it.joinToString(" ") }
    }
}
