package app.niix.ui

import android.Manifest
import android.app.KeyguardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Bundle
import android.os.PowerManager
import android.view.View
import android.view.WindowManager
import android.widget.TextView
import android.widget.Toast
import androidx.activity.result.contract.ActivityResultContracts
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import app.niix.CallManager
import app.niix.R
import com.google.android.material.button.MaterialButton
import java.util.Locale
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.niix_ffi.CallDetails
import uniffi.niix_ffi.CallEndKind
import uniffi.niix_ffi.CallQualityKind
import uniffi.niix_ffi.CallStatus
import uniffi.niix_ffi.NiixEvent

class CallActivity : SecureActivity() {
    private fun ringingLocked(): Boolean = !app.isOpen() && app.ringingLocked

    private var shownLockedRing = false

    override val showsWhileLocked: Boolean get() = ringingLocked()

    private lateinit var avatar: TextView
    private lateinit var name: TextView
    private lateinit var status: TextView
    private lateinit var code: TextView
    private lateinit var codeHint: TextView
    private lateinit var quality: TextView
    private lateinit var controls: View
    private lateinit var mute: MaterialButton
    private lateinit var speaker: MaterialButton
    private lateinit var end: MaterialButton
    private lateinit var answer: MaterialButton

    private var call: CallDetails? = null

    private var shown: CallDetails? = null
    private var shownPeer: Long? = null
    private var timerJob: Job? = null
    private var closeJob: Job? = null
    private var proximityLock: PowerManager.WakeLock? = null

    private var sawLiveCall = false

    private var placing = false

    private var pendingAction: (() -> Unit)? = null

    private val micPermission = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        val action = pendingAction
        pendingAction = null
        if (granted) {
            action?.invoke()
        } else {
            Toast.makeText(this, R.string.perm_mic_needed, Toast.LENGTH_LONG).show()
            placing = false
            if (call?.status != CallStatus.INCOMING && !ringingLocked()) finish()
        }
    }

    // ---- Lifecycle ----
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setShowWhenLocked(true)
        setTurnScreenOn(true)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        setContentView(R.layout.activity_call)
        avatar = findViewById(R.id.call_avatar)
        name = findViewById(R.id.call_name)
        status = findViewById(R.id.call_status)
        code = findViewById(R.id.call_code)
        codeHint = findViewById(R.id.call_code_hint)
        quality = findViewById(R.id.call_quality)
        controls = findViewById(R.id.call_controls)
        mute = findViewById(R.id.call_mute)
        speaker = findViewById(R.id.call_speaker)
        end = findViewById(R.id.call_end)
        answer = findViewById(R.id.call_answer)

        mute.setOnClickListener {
            val current = call ?: return@setOnClickListener
            withCore({ it.setCallMuted(current.id, !current.muted) })
        }
        speaker.setOnClickListener {
            CallManager.setSpeaker(this, !CallManager.speaker)
            shown?.let { render(it) }
        }
        end.setOnClickListener {
            val current = call
            when {
                ringingLocked() -> {
                    withCore({ it.declineLockedCall() })
                    finish()
                }
                current != null -> withCore({ it.endCall(current.id) })
                else -> finish()
            }
        }
        answer.setOnClickListener {
            val current = call
            when {
                ringingLocked() -> answerAfterUnlock()
                current != null -> withMicrophone { withCore({ it.answerCall(current.id) }) }
            }
        }

        call = CallManager.current
        handleIntent(intent)

        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.STARTED) {
                refresh()
                app.events.collect { event ->
                    when (event) {
                        is NiixEvent.Call -> onCall(event.call)
                        is NiixEvent.RingingWhileLocked -> {
                            if (event.ringing && !app.isOpen()) {
                                renderLockedRing()
                            } else if (shownLockedRing && !app.isOpen()) {
                                finish()
                            }
                        }
                        else -> Unit
                    }
                }
            }
        }
    }

    private suspend fun refresh() {
        if (ringingLocked()) {
            renderLockedRing()
            return
        }
        val core = app.niix ?: return
        if (!app.isOpen()) return
        val live = withContext(Dispatchers.IO) { runCatching { core.calls() }.getOrNull() }?.firstOrNull()
        when {
            live != null -> onCall(live)
            call != null -> call = null
        }
        if (live == null && !placing && pendingAction == null) {
            shown?.let { render(it) } ?: closeSoon(0)
        }
    }

    private fun onCall(details: CallDetails) {
        val ended = details.status == CallStatus.ENDED
        val current = call
        if (current != null && current.id != details.id) return
        call = if (ended) null else details
        if (!ended) placing = false
        render(details)
    }

    private fun renderLockedRing() {
        shownLockedRing = true
        shownPeer = null
        name.setText(R.string.call_hidden_name)
        avatar.text = ""
        status.setText(R.string.call_status_incoming)
        answer.visibility = View.VISIBLE
        end.setText(R.string.call_decline)
        controls.visibility = View.GONE
        code.visibility = View.GONE
        codeHint.visibility = View.GONE
        quality.visibility = View.GONE
    }

    private fun answerAfterUnlock() {
        withMicrophone {
            startActivity(Intent(this, PasscodeActivity::class.java))
            finish()
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleIntent(intent)
    }

    private fun handleIntent(intent: Intent) {
        val conversation = intent.getLongExtra(EXTRA_CONVERSATION, -1)
        when {
            conversation >= 0 -> {
                intent.removeExtra(EXTRA_CONVERSATION)
                placing = true
                withMicrophone { place(conversation) }
            }
            intent.action == CallManager.ACTION_ANSWER -> {
                intent.action = null
                val current = call
                if (ringingLocked()) {
                    answerAfterUnlock()
                } else if (current != null && current.status == CallStatus.INCOMING) {
                    withMicrophone { withCore({ it.answerCall(current.id) }) }
                }
            }
        }
    }

    private fun place(conversation: Long) {
        val niix = app.niix ?: return
        lifecycleScope.launch {
            val result = withContext(Dispatchers.IO) { runCatching { niix.startCall(conversation) } }
            result.onSuccess { onCall(it) }
            result.onFailure { problem ->
                placing = false
                if (call == null) {
                    toast(problem.message ?: getString(R.string.call_failed))
                    finish()
                }
            }
        }
    }

    private fun withMicrophone(action: () -> Unit) {
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
            action()
        } else {
            pendingAction = action
            micPermission.launch(Manifest.permission.RECORD_AUDIO)
        }
    }

    private fun render(state: CallDetails) {
        shown = state
        shownLockedRing = false
        val live = state.status != CallStatus.ENDED
        if (live) {
            sawLiveCall = true
            closeJob?.cancel()
            closeJob = null
        }
        showPeer(state)

        val incoming = state.status == CallStatus.INCOMING
        answer.visibility = if (incoming) View.VISIBLE else View.GONE
        end.setText(
            when (state.status) {
                CallStatus.INCOMING -> R.string.call_decline
                CallStatus.ENDED -> R.string.dialog_close
                else -> R.string.call_hang_up
            },
        )
        controls.visibility = if (live && !incoming) View.VISIBLE else View.GONE
        mute.setText(if (state.muted) R.string.call_unmute else R.string.call_mute)
        speaker.setText(if (CallManager.speaker) R.string.call_earpiece else R.string.call_speaker)

        val talking = state.status == CallStatus.CONNECTED
        val safetyCode = state.code.takeIf { talking && it.isNotBlank() }
        code.text = safetyCode?.let { getString(R.string.call_safety_code, it) }
        code.visibility = if (safetyCode != null) View.VISIBLE else View.GONE
        codeHint.visibility = code.visibility

        showQuality(state)

        timerJob?.cancel()
        timerJob = null
        when (state.status) {
            CallStatus.CALLING -> status.setText(R.string.call_status_calling)
            CallStatus.RINGING -> status.setText(R.string.call_status_calling)
            CallStatus.INCOMING -> status.setText(R.string.call_status_incoming)
            CallStatus.CONNECTED -> {
                val since = state.connectedAt ?: System.currentTimeMillis()
                timerJob = lifecycleScope.launch {
                    while (isActive) {
                        status.text = formatDuration((System.currentTimeMillis() - since) / 1000L)
                        delay(1_000)
                    }
                }
            }
            CallStatus.ENDED -> {
                status.setText(endedText(state.end))
                closeSoon(ENDED_SHOWN_MILLIS)
            }
        }
        updateProximity(talking, CallManager.speaker)
    }

    private fun showQuality(state: CallDetails) {
        val text = when {
            state.status != CallStatus.CONNECTED -> null
            state.quality == CallQualityKind.SLOW -> R.string.call_quality_poor
            state.quality == CallQualityKind.STALLED -> R.string.call_quality_stalled
            else -> null
        }
        if (text == null) {
            quality.visibility = View.GONE
            return
        }
        quality.setText(text)
        quality.setTextColor(themeColor(if (state.quality == CallQualityKind.STALLED) R.attr.niixDanger else R.attr.niixPrimary))
        quality.visibility = View.VISIBLE
    }

    private fun showPeer(state: CallDetails) {
        val keyguard = getSystemService(KeyguardManager::class.java)
        if (keyguard?.isKeyguardLocked == true) {
            shownPeer = null
            name.setText(R.string.call_hidden_name)
            avatar.text = ""
            return
        }
        if (state.contact == shownPeer) return
        shownPeer = state.contact
        name.text = state.name
        avatar.text = state.name.trim().firstOrNull()?.uppercase() ?: "?"
    }

    @Suppress("WakelockTimeout")
    private fun updateProximity(talking: Boolean, onSpeaker: Boolean) {
        val want = talking && !onSpeaker
        val held = proximityLock
        if (want && held == null) {
            val power = getSystemService(PowerManager::class.java) ?: return
            if (!power.isWakeLockLevelSupported(PowerManager.PROXIMITY_SCREEN_OFF_WAKE_LOCK)) return
            proximityLock = power.newWakeLock(PowerManager.PROXIMITY_SCREEN_OFF_WAKE_LOCK, "niix:call-proximity").apply {
                setReferenceCounted(false)
                runCatching { acquire() }
            }
        } else if (!want && held != null) {
            runCatching { held.release() }
            proximityLock = null
        }
    }

    private fun closeSoon(afterMillis: Long) {
        if (closeJob?.isActive == true) return
        closeJob = lifecycleScope.launch {
            delay(afterMillis)
            if (call == null && !placing && !ringingLocked()) finish()
        }
    }

    private fun endedText(reason: CallEndKind?): Int = when (reason) {
        CallEndKind.HUNG_UP, CallEndKind.REMOTE_HUNG_UP, null -> R.string.call_ended
        CallEndKind.DECLINED -> R.string.call_declined
        CallEndKind.BUSY -> R.string.call_busy
        CallEndKind.NOT_PERMITTED -> R.string.call_not_permitted
        CallEndKind.NO_ANSWER -> R.string.call_no_answer
        CallEndKind.MISSED -> R.string.call_missed
        CallEndKind.ANSWERED_ELSEWHERE -> R.string.call_answered_elsewhere
        CallEndKind.UNREACHABLE -> R.string.call_unreachable
        CallEndKind.LOST -> R.string.call_connection_lost
    }

    private fun formatDuration(seconds: Long): String {
        val s = seconds.coerceAtLeast(0)
        return if (s >= 3600) {
            String.format(Locale.ROOT, "%d:%02d:%02d", s / 3600, (s % 3600) / 60, s % 60)
        } else {
            String.format(Locale.ROOT, "%d:%02d", s / 60, s % 60)
        }
    }

    override fun onResume() {
        super.onResume()
        if (isFinishing) return
        shownPeer = null
        shown?.let { showPeer(it) }
    }

    override fun onDestroy() {
        updateProximity(talking = false, onSpeaker = false)
        super.onDestroy()
    }

    // ---- Constants ----
    companion object {
        const val EXTRA_CONVERSATION = "conversation"

        private const val ENDED_SHOWN_MILLIS = 1_800L

        fun call(context: Context, conversation: Long) {
            context.startActivity(
                Intent(context, CallActivity::class.java)
                    .putExtra(EXTRA_CONVERSATION, conversation)
                    .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
            )
        }
    }
}
