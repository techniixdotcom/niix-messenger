package app.niix

import android.app.Application
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.net.ConnectivityManager
import android.net.Network
import android.os.Handler
import android.os.LocaleList
import android.os.Looper
import app.niix.ui.NiixTheme
import java.io.File
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.SharedFlow
import uniffi.niix_ffi.CallStatus
import uniffi.niix_ffi.Niix
import uniffi.niix_ffi.NiixEvent
import uniffi.niix_ffi.NiixListener
import uniffi.niix_ffi.Stage
import uniffi.niix_ffi.useLanguage

/**
 * The process. It owns the one [Niix] object, which is the whole app below the screens, and
 * passes its events on to whoever is showing something.
 */
class NiixApp : Application() {

    /** The core, or null if it couldn't be started; [startProblem] then says why. */
    var niix: Niix? = null
        private set

    /** Why the core couldn't be started. */
    var startProblem: String? = null
        private set

    private val eventFlow = MutableSharedFlow<NiixEvent>(
        extraBufferCapacity = 64,
        onBufferOverflow = BufferOverflow.DROP_OLDEST,
    )

    /** Everything that changes, for the screens to read again. */
    val events: SharedFlow<NiixEvent> = eventFlow

    /** Work that outlives a screen. */
    val appScope: CoroutineScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private val mainThread = Handler(Looper.getMainLooper())

    /** True while a call rings and NiiX is locked: the lock screen says so, and offers Decline. */
    @Volatile
    var ringingLocked = false
        private set

    /** Locks a minute after the last screen leaves, with a passcode. */
    val lock: LockController = LockController(
        lockApp = { lockNow() },
        keepUnlocked = { CallManager.current != null },
    )

    /** Small settings of the screens themselves, readable before unlocking. */
    val uiPrefs by lazy { getSharedPreferences(UI_PREFS, Context.MODE_PRIVATE) }

    /** True when the core is open: unlocked, with the database readable. */
    fun isOpen(): Boolean = runCatching { niix?.stage() == Stage.OPEN }.getOrDefault(false)

    /**
     * Locks now if there is a passcode: the engine stops, the keys leave memory, and receiving
     * goes on while locked unless "Disconnect when locked" is on. Without a passcode there is
     * nothing to lock behind.
     */
    fun lockNow() {
        TempFiles.purge(this)
        val core = niix ?: return
        val locks = runCatching { core.stage() == Stage.OPEN && core.hasPasscode() }.getOrDefault(false)
        if (!locks) return
        app.niix.ui.Revealed.clear()
        core.lock()
        if (!core.receivingWhileLocked()) ConnectionService.stop(this)
    }

    /** After unlocking to answer a call that rang while locked: it is answered as it comes through. */
    fun unlockedToAnswer() {
        if (!ringingLocked) return
        ringingLocked = false
        CallManager.onLockedRinging(this, false)
        runCatching { niix?.answerNextCall() }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        // The phone's language changed: the core's messages follow it.
        followLanguage()
    }

    private fun followLanguage() {
        val system = LocaleList.getDefault().toLanguageTags().split(',').filter { it.isNotBlank() }
        runCatching { useLanguage(null, system) }
        forgetTranslations()
    }

    override fun onCreate() {
        super.onCreate()
        // Before any screen opens, so the first one already has the right theme and icon.
        NiixTheme.applyToProcess(this)
        followLanguage()
        createChannels()
        registerActivityLifecycleCallbacks(lock)
        // Photos and videos left behind if NiiX stopped while sending one, and decrypted copies.
        TempFiles.purge(this)
        try {
            val secret = DeviceSecret.loadOrCreate(this)
            // The real path: /data/user/0 is a link to /data/data, and the database refuses links.
            val core = Niix(File(filesDir.canonicalFile, "niix").path, secret)
            secret.fill(0)
            core.setListener(object : NiixListener {
                override fun onEvent(event: NiixEvent) = handle(core, event)
            })
            niix = core
        } catch (problem: Throwable) {
            startProblem = problem.message ?: problem.javaClass.simpleName
        }
        // The moment the network comes back, try what was waiting instead of sitting out a pause.
        getSystemService(ConnectivityManager::class.java)?.registerDefaultNetworkCallback(
            object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) {
                    runCatching { niix?.retryNow() }
                }
            },
        )
        // Alarms are gone after a reboot or an update, and the process starts for both.
        InactivityCheck.schedule(this)
    }

    private fun handle(core: Niix, event: NiixEvent) {
        eventFlow.tryEmit(event)
        when (event) {
            is NiixEvent.Call -> {
                mainThread.post { CallManager.onCall(this, core, event.call) }
                if (event.call.status == CallStatus.INCOMING && !lock.isInForegroundSafe()) {
                    mainThread.post {
                        runCatching {
                            startActivity(
                                Intent(this, app.niix.ui.CallActivity::class.java)
                                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                            )
                        }
                    }
                }
            }
            // Erased from afar: the core has already let go of everything.
            is NiixEvent.Wiped -> mainThread.post { app.niix.ui.wiped(this) }
            is NiixEvent.IdentityChanged -> {
                val name = runCatching { core.contact(event.contact).name }.getOrNull()
                if (name != null) {
                    mainThread.post {
                        android.widget.Toast.makeText(
                            this,
                            trf("{name}'s safety number changed. Open the chat to check it.", "name" to name),
                            android.widget.Toast.LENGTH_LONG,
                        ).show()
                    }
                }
            }
            is NiixEvent.RingingWhileLocked -> mainThread.post {
                ringingLocked = event.ringing
                CallManager.onLockedRinging(this, event.ringing)
            }
            is NiixEvent.MessageReceived -> {
                val muted = runCatching { core.isMuted(event.conversation) }.getOrDefault(false)
                if (!muted) mainThread.post { if (!lock.isInForeground()) Notifications.newMessage(this) }
            }
            is NiixEvent.ContactRequest, is NiixEvent.ArrivedWhileLocked ->
                mainThread.post { if (!lock.isInForeground()) Notifications.newMessage(this) }
            else -> Unit
        }
    }

    private fun createChannels() {
        val manager = getSystemService(NotificationManager::class.java) ?: return
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL_RUNNING, getString(R.string.notif_channel_name), NotificationManager.IMPORTANCE_MIN)
                .apply {
                    setShowBadge(false)
                    lockscreenVisibility = android.app.Notification.VISIBILITY_SECRET
                },
        )
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL_MESSAGES, getString(R.string.notif_messages_channel), NotificationManager.IMPORTANCE_HIGH),
        )
        // The ring is played by the app, looping until answered: the channel itself is silent.
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL_CALLS, getString(R.string.notif_calls_channel), NotificationManager.IMPORTANCE_HIGH)
                .apply { setSound(null, null) },
        )
    }

    companion object {
        const val CHANNEL_RUNNING = "running"
        const val CHANNEL_MESSAGES = "messages"
        const val CHANNEL_CALLS = "calls"
        private const val UI_PREFS = "niix_ui"
    }
}

/** The app object, from any context. */
val Context.niixApp: NiixApp get() = applicationContext as NiixApp
