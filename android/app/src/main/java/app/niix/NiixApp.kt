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

class NiixApp : Application() {
    var niix: Niix? = null
        private set

    var startProblem: String? = null
        private set

    private val eventFlow = MutableSharedFlow<NiixEvent>(
        extraBufferCapacity = 64,
        onBufferOverflow = BufferOverflow.DROP_OLDEST,
    )

    val events: SharedFlow<NiixEvent> = eventFlow

    val appScope: CoroutineScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private val mainThread = Handler(Looper.getMainLooper())

    @Volatile
    var ringingLocked = false
        private set

    val lock: LockController = LockController(
        lockApp = { lockNow() },
        keepUnlocked = { CallManager.current != null },
    )

    val uiPrefs by lazy { getSharedPreferences(UI_PREFS, Context.MODE_PRIVATE) }

    fun isOpen(): Boolean = runCatching { niix?.stage() == Stage.OPEN }.getOrDefault(false)

    fun lockNow() {
        TempFiles.purge(this)
        val core = niix ?: return
        val locks = runCatching { core.stage() == Stage.OPEN && core.hasPasscode() }.getOrDefault(false)
        if (!locks) return
        app.niix.ui.Revealed.clear()
        core.lock()
        if (!core.receivingWhileLocked()) ConnectionService.stop(this)
    }

    fun unlockedToAnswer() {
        if (!ringingLocked) return
        ringingLocked = false
        CallManager.onLockedRinging(this, false)
        runCatching { niix?.answerNextCall() }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        followLanguage()
    }

    private fun followLanguage() {
        val system = LocaleList.getDefault().toLanguageTags().split(',').filter { it.isNotBlank() }
        runCatching { useLanguage(null, system) }
        forgetTranslations()
    }

    // ---- Lifecycle ----
    override fun onCreate() {
        super.onCreate()
        NiixTheme.applyToProcess(this)
        followLanguage()
        createChannels()
        registerActivityLifecycleCallbacks(lock)
        TempFiles.purge(this)
        try {
            niix = startCore()
        } catch (problem: Throwable) {
            startProblem = problem.message ?: problem.javaClass.simpleName
        }
        renewDeviceSecret()
        getSystemService(ConnectivityManager::class.java)?.registerDefaultNetworkCallback(
            object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) {
                    runCatching { niix?.retryNow() }
                }
            },
        )
        InactivityCheck.schedule(this)
    }

    private fun startCore(): Niix {
        val secret = DeviceSecret.loadOrCreate(this)
        val core = try {
            Niix(File(filesDir.canonicalFile, "niix").path, secret)
        } finally {
            secret.fill(0)
        }
        core.setListener(object : NiixListener {
            override fun onEvent(event: NiixEvent) = handle(core, event)
        })
        return core
    }

    @Synchronized
    fun renewDeviceSecret() {
        val old = niix ?: return
        if (runCatching { old.stage() }.getOrNull() != Stage.NEW) return
        niix = null
        runCatching { old.setListener(null) }
        try {
            DeviceSecret.destroy(this)
            niix = startCore()
            startProblem = null
        } catch (problem: Throwable) {
            startProblem = problem.message ?: problem.javaClass.simpleName
        }
        runCatching { old.close() }
    }

    private fun handle(core: Niix, event: NiixEvent) {
        eventFlow.tryEmit(event)
        when (event) {
            is NiixEvent.Call -> {
                mainThread.post { CallManager.onCall(this, core, event.call) }
                if (event.call.status == CallStatus.INCOMING && !lock.isInForeground()) {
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
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL_CALLS, getString(R.string.notif_calls_channel), NotificationManager.IMPORTANCE_HIGH)
                .apply { setSound(null, null) },
        )
    }

    // ---- Constants ----
    companion object {
        const val CHANNEL_RUNNING = "running"
        const val CHANNEL_MESSAGES = "messages"
        const val CHANNEL_CALLS = "calls"
        private const val UI_PREFS = "niix_ui"
    }
}

val Context.niixApp: NiixApp get() = applicationContext as NiixApp
