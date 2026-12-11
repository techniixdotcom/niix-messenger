package app.niix.ui

import android.content.Context
import android.content.DialogInterface
import androidx.appcompat.app.AlertDialog
import androidx.core.content.ContextCompat
import app.niix.R
import com.google.android.material.dialog.MaterialAlertDialogBuilder

fun niixDialog(context: Context): MaterialAlertDialogBuilder =
    MaterialAlertDialogBuilder(context).apply {
        ContextCompat.getDrawable(context, R.drawable.dialog_background)?.let { setBackground(it) }
    }

fun AlertDialog.Builder.showDestructive(): AlertDialog {
    val dialog = show()
    val red = dialog.context.themeColor(R.attr.niixDanger)
    dialog.getButton(DialogInterface.BUTTON_POSITIVE)?.setTextColor(red)
    return dialog
}
