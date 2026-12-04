package app.niix

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/**
 * After the phone starts or NiiX is updated, goes back to receiving while locked, if the user
 * hasn't chosen "Disconnect when locked". Starting the app has already started receiving; this
 * keeps the process alive for it.
 */
class BootReceiver : BroadcastReceiver() {

    override fun onReceive(context: Context, intent: Intent) {
        when (intent.action) {
            Intent.ACTION_BOOT_COMPLETED, Intent.ACTION_MY_PACKAGE_REPLACED -> Unit
            else -> return
        }
        val niix = (context.applicationContext as NiixApp).niix ?: return
        if (niix.receivingWhileLocked()) runCatching { ConnectionService.start(context) }
    }
}
