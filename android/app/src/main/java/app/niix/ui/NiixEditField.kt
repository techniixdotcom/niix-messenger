package app.niix.ui

import android.content.Context
import android.text.InputType
import android.widget.EditText
import app.niix.R

object NiixEditField {
    fun create(context: Context, hint: String, multiline: Boolean = false): EditText {
        return EditText(context).apply {
            this.hint = hint
            setBackgroundResource(R.drawable.input_bg)
            setPadding(context.dp(14), context.dp(12), context.dp(14), context.dp(12))
            textSize = 15f
            setTextColor(context.themeColor(R.attr.niixOnSurface))
            setHintTextColor(context.themeColor(R.attr.niixOnSurfaceMuted))
            inputType = if (multiline) {
                InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
            } else {
                InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
            }
            maxLines = if (multiline) 5 else 1
            isSingleLine = !multiline
            showSoftInputOnFocus = false
            isFocusableInTouchMode = true
            isLongClickable = true
        }
    }
}
