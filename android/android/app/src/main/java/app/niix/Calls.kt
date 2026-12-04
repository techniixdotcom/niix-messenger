package app.niix

import android.Manifest
import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Person
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.AudioAttributes
import android.media.AudioDeviceInfo
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.AudioTrack
import android.media.MediaRecorder
import android.media.Ringtone
import android.media.RingtoneManager
import android.media.audiofx.AcousticEchoCanceler
import android.media.audiofx.NoiseSuppressor
import android.os.Build
import android.os.Process
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import java.util.concurrent.atomic.AtomicBoolean
import uniffi.niix_ffi.CallDetails
import uniffi.niix_ffi.CallEndKind
import uniffi.niix_ffi.CallStatus
import uniffi.niix_ffi.Niix

/** Samples a second, the same as the core's. */
private const val SAMPLE_RATE = 48_000

/** One 20 ms frame. */
private const val FRAME_SAMPLES = 960

/**
 * A call's sound: the microphone into the core, the core out to the earpiece or speaker. The
 * system's voice-call path does the echo cancelling; nothing is ever written anywhere.
 */
class CallAudio(private val niix: Niix, private val call: ULong) {
    private val running = AtomicBoolean(true)
    private val recordThread = Thread({ record() }, "niix-call-record")
    private val playThread = Thread({ play() }, "niix-call-play")

    fun start() {
        recordThread.start()
        playThread.start()
    }

    fun stop() {
        running.set(false)
        recordThread.interrupt()
        playThread.interrupt()
    }

    private fun record() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        val minimum = AudioRecord.getMinBufferSize(SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
        val recorder = try {
            @Suppress("MissingPermission")
            AudioRecord(
                MediaRecorder.AudioSource.VOICE_COMMUNICATION,
                SAMPLE_RATE,
                AudioFormat.CHANNEL_IN_MONO,
                AudioFormat.ENCODING_PCM_16BIT,
                maxOf(minimum, FRAME_SAMPLES * 2 * 4),
            )
        } catch (e: Exception) {
            return
        }
        if (recorder.state != AudioRecord.STATE_INITIALIZED) {
            recorder.release()
            return
        }
        val echo = if (AcousticEchoCanceler.isAvailable()) AcousticEchoCanceler.create(recorder.audioSessionId) else null
        echo?.enabled = true
        val noise = if (NoiseSuppressor.isAvailable()) NoiseSuppressor.create(recorder.audioSessionId) else null
        noise?.enabled = true
        val frame = ByteArray(FRAME_SAMPLES * 2)
        try {
            recorder.startRecording()
            while (running.get()) {
                var filled = 0
                while (filled < frame.size && running.get()) {
                    val read = recorder.read(frame, filled, frame.size - filled)
                    if (read <= 0) return
                    filled += read
                }
                niix.pushCallAudio(call, frame)
            }
        } catch (e: Exception) {
            // The microphone went away: the call goes on, silent from this side.
        } finally {
            runCatching { recorder.stop() }
            echo?.release()
            noise?.release()
            recorder.release()
        }
    }

    private fun play() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        val minimum = AudioTrack.getMinBufferSize(SAMPLE_RATE, AudioFormat.CHANNEL_OUT_MONO, AudioFormat.ENCODING_PCM_16BIT)
        val track = try {
            AudioTrack.Builder()
                .setAudioAttributes(
                    AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_VOICE_COMMUNICATION)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
                        .build(),
                )
                .setAudioFormat(
                    AudioFormat.Builder()
                        .setSampleRate(SAMPLE_RATE)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_MONO)
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .build(),
                )
                .setTransferMode(AudioTrack.MODE_STREAM)
                .setBufferSizeInBytes(maxOf(minimum, FRAME_SAMPLES * 2 * 4))
                .build()
        } catch (e: Exception) {
            return
        }
        try {
            track.play()
            // Writing blocks while the track is full, so its clock sets the pace.
            while (running.get()) {
                val sound = niix.pullCallAudio(call, FRAME_SAMPLES.toUInt())
                if (track.write(sound, 0, sound.size) < 0) break
            }
        } catch (e: Exception) {
            // The speaker went away; the call goes on.
        } finally {
            runCatching { track.stop() }
            track.release()
        }
    }
}

/**
 * What the phone does around calls: rings, shows the incoming call over the lock screen, keeps
 * the microphone allowed while the screen is off, routes sound, and says when one was missed.
 * The notifications never name the caller; the call screen does, as every phone's does.
 */
object CallManager {
    private const val CALL_NOTIFICATION = 10
    private const val MISSED_NOTIFICATION = 11
    const val ACTION_ANSWER = "app.niix.ANSWER"
    const val ACTION_DECLINE = "app.niix.DECLINE"
    const val ACTION_DECLINE_LOCKED = "app.niix.DECLINE_LOCKED"
    private const val LOCKED_CALL_NOTIFICATION = 12

    /**
     * A call rings while NiiX is locked, or stops. Who is calling can't be known until it is
     * unlocked: the notification says only that a call is coming in, and opens the unlock screen.
     */
    fun onLockedRinging(context: Context, ringing: Boolean) {
        val manager = context.getSystemService(NotificationManager::class.java)
        if (!ringing) {
            stopRinging(context)
            manager?.cancel(LOCKED_CALL_NOTIFICATION)
            return
        }
        ring(context)
        if (!allowed(context)) return
        val open = PendingIntent.getActivity(
            context,
            5,
            Intent(context, app.niix.ui.PasscodeActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val decline = PendingIntent.getBroadcast(
            context,
            6,
            Intent(context, CallActionReceiver::class.java).setAction(ACTION_DECLINE_LOCKED),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val builder = Notification.Builder(context, NiixApp.CHANNEL_CALLS)
            .setSmallIcon(R.drawable.ic_notify)
            .setContentTitle(tr("Incoming call"))
            .setContentText(tr("Unlock NiiX to answer it."))
            .setCategory(Notification.CATEGORY_CALL)
            .setOngoing(true)
            .setVisibility(Notification.VISIBILITY_PUBLIC)
            .setFullScreenIntent(open, true)
            .setContentIntent(open)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            val caller = Person.Builder().setName(context.getString(R.string.app_name)).setImportant(true).build()
            builder.setStyle(Notification.CallStyle.forIncomingCall(caller, decline, open))
        } else {
            builder.addAction(Notification.Action.Builder(null, tr("Decline"), decline).build())
            builder.addAction(Notification.Action.Builder(null, tr("Answer"), open).build())
        }
        manager?.notify(LOCKED_CALL_NOTIFICATION, builder.build())
    }
    const val EXTRA_CALL = "call"

    /** The call in progress, as last heard. */
    @Volatile
    var current: CallDetails? = null
        private set

    private var ringtone: Ringtone? = null
    private var audio: CallAudio? = null

    @Volatile
    var speaker = false
        private set

    /** Takes in a call's news from the core. */
    fun onCall(context: Context, niix: Niix, call: CallDetails) {
        val before = current
        current = if (call.status == CallStatus.ENDED) null else call
        when (call.status) {
            CallStatus.INCOMING -> {
                if (before?.id != call.id) {
                    ring(context)
                    showIncoming(context, call)
                }
            }
            CallStatus.CONNECTED -> {
                stopRinging(context)
                if (audio == null) {
                    val manager = context.getSystemService(AudioManager::class.java)
                    manager?.mode = AudioManager.MODE_IN_COMMUNICATION
                    route(context, speaker)
                    ConnectionService.useMicrophone(context, true)
                    audio = CallAudio(niix, call.id).also { it.start() }
                }
                context.getSystemService(NotificationManager::class.java)?.cancel(CALL_NOTIFICATION)
            }
            CallStatus.ENDED -> {
                stopRinging(context)
                audio?.stop()
                audio = null
                speaker = false
                context.getSystemService(AudioManager::class.java)?.let {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) it.clearCommunicationDevice()
                    it.mode = AudioManager.MODE_NORMAL
                }
                ConnectionService.useMicrophone(context, false)
                context.getSystemService(NotificationManager::class.java)?.cancel(CALL_NOTIFICATION)
                if (call.end == CallEndKind.MISSED) showMissed(context)
            }
            else -> {}
        }
    }

    /** Switches between the earpiece and the loudspeaker. */
    fun setSpeaker(context: Context, on: Boolean) {
        speaker = on
        route(context, on)
    }

    private fun route(context: Context, loud: Boolean) {
        val manager = context.getSystemService(AudioManager::class.java) ?: return
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            val wanted = if (loud) AudioDeviceInfo.TYPE_BUILTIN_SPEAKER else AudioDeviceInfo.TYPE_BUILTIN_EARPIECE
            val device = manager.availableCommunicationDevices.firstOrNull { it.type == wanted }
            if (device != null) manager.setCommunicationDevice(device) else manager.clearCommunicationDevice()
        } else {
            @Suppress("DEPRECATION")
            manager.isSpeakerphoneOn = loud
        }
    }

    private fun ring(context: Context) {
        val manager = context.getSystemService(AudioManager::class.java)
        if (manager?.ringerMode == AudioManager.RINGER_MODE_NORMAL) {
            ringtone = RingtoneManager.getRingtone(context, RingtoneManager.getDefaultUri(RingtoneManager.TYPE_RINGTONE))?.apply {
                audioAttributes = AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_NOTIFICATION_RINGTONE).build()
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) isLooping = true
                play()
            }
        }
        if (manager?.ringerMode != AudioManager.RINGER_MODE_SILENT) {
            vibrator(context)?.vibrate(VibrationEffect.createWaveform(longArrayOf(0, 800, 1200), 0))
        }
    }

    private fun stopRinging(context: Context) {
        ringtone?.stop()
        ringtone = null
        vibrator(context)?.cancel()
    }

    private fun vibrator(context: Context): Vibrator? =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            context.getSystemService(VibratorManager::class.java)?.defaultVibrator
        } else {
            @Suppress("DEPRECATION")
            context.getSystemService(Vibrator::class.java)
        }

    private fun allowed(context: Context): Boolean =
        context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED

    private fun callScreen(context: Context, call: ULong, answer: Boolean): PendingIntent = PendingIntent.getActivity(
        context,
        if (answer) 1 else 0,
        Intent(context, app.niix.ui.CallActivity::class.java)
            .setAction(if (answer) ACTION_ANSWER else Intent.ACTION_VIEW)
            .putExtra(EXTRA_CALL, call.toLong())
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    private fun showIncoming(context: Context, call: CallDetails) {
        if (!allowed(context)) return
        val decline = PendingIntent.getBroadcast(
            context,
            2,
            Intent(context, CallActionReceiver::class.java).setAction(ACTION_DECLINE).putExtra(EXTRA_CALL, call.id.toLong()),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        // Answering opens the call screen, which answers: the microphone needs the app in front.
        val answer = callScreen(context, call.id, answer = true)
        val builder = Notification.Builder(context, NiixApp.CHANNEL_CALLS)
            .setSmallIcon(R.drawable.ic_notify)
            .setContentTitle(tr("Incoming call"))
            .setCategory(Notification.CATEGORY_CALL)
            .setOngoing(true)
            .setVisibility(Notification.VISIBILITY_PUBLIC)
            .setFullScreenIntent(callScreen(context, call.id, answer = false), true)
            .setContentIntent(callScreen(context, call.id, answer = false))
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            val caller = Person.Builder().setName(context.getString(R.string.app_name)).setImportant(true).build()
            builder.setStyle(Notification.CallStyle.forIncomingCall(caller, decline, answer))
        } else {
            builder.addAction(Notification.Action.Builder(null, tr("Decline"), decline).build())
            builder.addAction(Notification.Action.Builder(null, tr("Answer"), answer).build())
        }
        context.getSystemService(NotificationManager::class.java)?.notify(CALL_NOTIFICATION, builder.build())
    }

    private fun showMissed(context: Context) {
        if (!allowed(context)) return
        val notification = Notification.Builder(context, NiixApp.CHANNEL_MESSAGES)
            .setSmallIcon(R.drawable.ic_notify)
            .setContentTitle(context.getString(R.string.app_name))
            .setContentText(tr("Missed call"))
            .setContentIntent(
                PendingIntent.getActivity(
                    context,
                    3,
                    Intent(context, app.niix.ui.HomeActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
                    PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
                ),
            )
            .setAutoCancel(true)
            .setVisibility(Notification.VISIBILITY_SECRET)
            .setCategory(Notification.CATEGORY_MISSED_CALL)
            .build()
        context.getSystemService(NotificationManager::class.java)?.notify(MISSED_NOTIFICATION, notification)
    }
}

/** Declines a call from its notification, without opening anything. */
class CallActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action == CallManager.ACTION_DECLINE_LOCKED) {
            runCatching { (context.applicationContext as NiixApp).niix?.declineLockedCall() }
            return
        }
        if (intent.action != CallManager.ACTION_DECLINE) return
        val call = intent.getLongExtra(CallManager.EXTRA_CALL, -1)
        if (call < 0) return
        runCatching { (context.applicationContext as NiixApp).niix?.endCall(call.toULong()) }
    }
}
