package app.niix.ui

import android.Manifest
import android.annotation.SuppressLint
import android.content.ContentValues
import android.content.Intent
import android.content.pm.PackageManager
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import android.net.Uri
import android.os.Bundle
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.text.Editable
import android.text.TextWatcher
import android.view.GestureDetector
import android.view.HapticFeedbackConstants
import android.view.Menu
import android.view.MenuItem
import android.view.MotionEvent
import android.view.View
import android.view.inputmethod.InputMethodManager
import android.webkit.MimeTypeMap
import android.widget.EditText
import android.widget.ImageButton
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.FileProvider
import androidx.lifecycle.lifecycleScope
import androidx.recyclerview.widget.LinearLayoutManager
import androidx.recyclerview.widget.RecyclerView
import app.niix.R
import app.niix.TempFiles
import com.google.android.material.appbar.MaterialToolbar
import java.io.File
import kotlin.math.abs
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.niix_ffi.ContactInfo
import uniffi.niix_ffi.FileInfo
import uniffi.niix_ffi.FileKind
import uniffi.niix_ffi.MessageInfo
import uniffi.niix_ffi.MessageStatus
import uniffi.niix_ffi.NiixEvent
import uniffi.niix_ffi.VoiceRecording

class ChatActivity : SecureActivity() {
    private var conversationId: Long = -1

    private var isGroupOrNull: Boolean? = null

    private var contact: ContactInfo? = null

    private val isGroup: Boolean get() = isGroupOrNull == true

    private var callAvailability: CallAvailability? = null
    private var cameraOutput: File? = null
    private var audioRecord: AudioRecord? = null
    private var recording: VoiceRecording? = null
    private var recordThread: Thread? = null
    private var recordDialog: androidx.appcompat.app.AlertDialog? = null
    @Volatile private var recordingOn = false

    private val pickImage = registerForActivityResult(ActivityResultContracts.GetContent()) { uri ->
        uri?.let { onPicked(it, "image/*") }
    }
    private val pickVideo = registerForActivityResult(ActivityResultContracts.GetContent()) { uri ->
        uri?.let { onPicked(it, "video/*") }
    }
    private val pickFile = registerForActivityResult(ActivityResultContracts.GetContent()) { uri ->
        uri?.let { onPicked(it, "application/octet-stream") }
    }
    private val takePhoto = registerForActivityResult(ActivityResultContracts.TakePicture()) { ok ->
        val output = cameraOutput
        cameraOutput = null
        if (ok && output != null) {
            sendFile(output, output.name, "image/jpeg", FileKind.IMAGE, 0u)
        } else {
            runCatching { output?.delete() }
        }
    }
    private val micPermission = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) startRecording() else toast(getString(R.string.perm_mic_needed))
    }
    private val cameraPermission = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted) launchCameraInternal() else toast(getString(R.string.perm_camera_needed))
    }
    private lateinit var adapter: MessageAdapter
    private lateinit var list: RecyclerView
    private lateinit var searchBar: LinearLayout
    private lateinit var searchField: EditText
    private lateinit var searchCount: TextView
    private var searchMatchPositions: List<Int> = emptyList()
    private var searchMatchIndex: Int = -1
    private lateinit var inputKeyboardController: NiixKeyboardController
    private val contactDialogs by lazy { ContactDialogs(this) }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            if (::inputKeyboardController.isInitialized) inputKeyboardController.reassertOnWindowFocus()
            contactDialogs.reassertKeyboard()
        }
    }

    // ---- Lifecycle ----
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        conversationId = intent.getLongExtra(EXTRA_ID, -1)
        val title = intent.getStringExtra(EXTRA_TITLE).orEmpty()
        if (conversationId < 0 || app.niix == null) {
            finish()
            return
        }

        setContentView(R.layout.activity_chat)
        val toolbar = findViewById<MaterialToolbar>(R.id.toolbar)
        toolbar.title = title
        setSupportActionBar(toolbar)
        toolbar.setNavigationOnClickListener { finish() }
        toolbar.setOnClickListener { openDetails() }

        wireReplyCancel()
        adapter = MessageAdapter(
            onLongClick = { showMessageActions(it) },
            bindImage = { imageView, id -> bindAttachmentImage(imageView, id) },
            onOpenAttachment = { message, file -> openAttachment(message, file) },
        )
        list = findViewById(R.id.message_list)
        PullToRefresh.attach(this, findViewById(R.id.chat_refresh)) { load() }
        list.layoutManager = LinearLayoutManager(this).apply { stackFromEnd = true }
        list.adapter = adapter

        setUpSearchBar()

        val input = findViewById<EditText>(R.id.input)
        val keyboardPanel = findViewById<LinearLayout>(R.id.keyboard_panel)
        inputKeyboardController = NiixKeyboardController(this, keyboardPanel).apply { attach(input) }

        val send = findViewById<ImageButton>(R.id.send)
        send.setOnClickListener {
            val text = input.text.toString().trim()
            if (text.isNotEmpty()) {
                input.text.clear()
                send(text)
            }
        }

        findViewById<ImageButton>(R.id.attach).setOnClickListener { showAttachMenu() }

        send.setOnLongClickListener {
            if (isGroupOrNull != false) {
                toast(getString(R.string.calls_unavailable))
            } else {
                it.performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
                showQuickCall()
            }
            true
        }
        findViewById<ImageButton>(R.id.call_quick).setOnClickListener {
            hideQuickCall()
            placeCall()
        }

        withCore({ it.chat(conversationId) }) { chat ->
            isGroupOrNull = chat.isGroup
            contact = chat.contact
            adapter.showSenders = chat.isGroup
            updateHeader()
        }

        lifecycleScope.launch {
            app.events.collectLatest { event ->
                if (event is NiixEvent.Call || event is NiixEvent.RingingWhileLocked) return@collectLatest
                delay(100)
                if (!app.isOpen()) return@collectLatest
                load()
                updateHeader()
            }
        }
    }

    private val hideQuickCallLater = Runnable { hideQuickCall() }

    private fun showQuickCall() {
        val button = findViewById<ImageButton>(R.id.call_quick)
        button.removeCallbacks(hideQuickCallLater)
        if (button.visibility != View.VISIBLE) {
            button.scaleX = 0.6f
            button.scaleY = 0.6f
            button.alpha = 0f
            button.visibility = View.VISIBLE
            button.animate().scaleX(1f).scaleY(1f).alpha(1f).setDuration(QUICK_CALL_ANIMATION_MILLIS).start()
        }
        button.postDelayed(hideQuickCallLater, QUICK_CALL_SHOWN_MILLIS)
    }

    private fun hideQuickCall() {
        val button = findViewById<ImageButton>(R.id.call_quick) ?: return
        button.removeCallbacks(hideQuickCallLater)
        if (button.visibility != View.VISIBLE) return
        button.animate().scaleX(0.6f).scaleY(0.6f).alpha(0f).setDuration(QUICK_CALL_ANIMATION_MILLIS)
            .withEndAction { button.visibility = View.GONE }
            .start()
    }

    private fun isOn(view: View, ev: MotionEvent): Boolean {
        if (view.visibility != View.VISIBLE) return false
        val location = IntArray(2)
        view.getLocationInWindow(location)
        return ev.x >= location[0] && ev.x < location[0] + view.width &&
            ev.y >= location[1] && ev.y < location[1] + view.height
    }

    override fun dispatchTouchEvent(ev: MotionEvent): Boolean {
        if (ev.actionMasked == MotionEvent.ACTION_DOWN) {
            val quick = findViewById<View>(R.id.call_quick)
            val send = findViewById<View>(R.id.send)
            if (quick != null && send != null && quick.visibility == View.VISIBLE && !isOn(quick, ev) && !isOn(send, ev)) {
                hideQuickCall()
            }
        }
        edgeSwipeDetector.onTouchEvent(ev)
        return super.dispatchTouchEvent(ev)
    }

    private val edgeSwipeDetector by lazy {
        val edgeZonePx = dp(24)
        val minTravelPx = dp(80)
        val minVelocityPx = dp(400)
        GestureDetector(
            this,
            object : GestureDetector.SimpleOnGestureListener() {
                override fun onFling(e1: MotionEvent?, e2: MotionEvent, velocityX: Float, velocityY: Float): Boolean {
                    val start = e1 ?: return false
                    val dx = e2.x - start.x
                    val dy = e2.y - start.y
                    val startedAtLeftEdge = start.x <= edgeZonePx
                    val swipedRightFarEnough = dx > minTravelPx
                    val mostlyHorizontal = abs(dy) < minTravelPx
                    val fastEnough = abs(velocityX) > minVelocityPx
                    if (startedAtLeftEdge && swipedRightFarEnough && mostlyHorizontal && fastEnough) {
                        if (::searchBar.isInitialized && searchBar.visibility == View.VISIBLE) {
                            closeSearch()
                        } else {
                            finish()
                        }
                        return true
                    }
                    return false
                }
            },
        )
    }

    private fun showChatMenu() {
        val group = isGroupOrNull
        val person = contact
        val calls = callAvailability.takeIf { group == false && it != CallAvailability.UNAVAILABLE }
        val items = ArrayList<Pair<String, () -> Unit>>()
        fun add(label: String, action: () -> Unit) {
            items.add(label to action)
        }
        if (calls != null) {
            add(getString(R.string.menu_voice_call)) { placeCall() }
            val stop = calls == CallAvailability.WAITING_FOR_THEM || calls == CallAvailability.READY
            add(getString(if (stop) R.string.menu_calls_stop else R.string.menu_calls_allow)) { toggleCallsAllowed() }
        }
        add(getString(R.string.action_search)) { openSearch() }
        if (group == true) {
            add(getString(R.string.menu_group_info)) {
                startActivity(Intent(this, GroupInfoActivity::class.java).putExtra(GroupInfoActivity.EXTRA_ID, conversationId))
            }
        }
        add(getString(R.string.menu_rename)) {
            val toolbar = findViewById<MaterialToolbar>(R.id.toolbar)
            contactDialogs.rename(person?.id.takeIf { group == false }, conversationId.takeIf { group == true }, currentTitle()) {
                toolbar.title = it
            }
        }
        if (group == false && person != null) {
            add(getString(R.string.action_safety_number)) {
                contactDialogs.showSafetyNumber(person.id) { updateHeader() }
            }
        }
        add(getString(R.string.menu_disappearing)) { showTimerDialog({ conversationId }) }
        if (group == false && person != null) {
            add(getString(if (person.blocked) R.string.menu_unblock else R.string.menu_block)) {
                if (person.blocked) unblockContact(person.id) else blockContact(person.id)
            }
        }
        niixDialog(this)
            .setTitle(currentTitle())
            .setItems(items.map { it.first }.toTypedArray()) { _, which -> items[which].second() }
            .show()
    }

    private fun setUpSearchBar() {
        searchBar = findViewById(R.id.search_bar)
        searchField = findViewById(R.id.search_field)
        searchCount = findViewById(R.id.search_count)
        searchField.addTextChangedListener(object : TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) = Unit
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) = Unit
            override fun afterTextChanged(s: Editable?) = performSearch(s?.toString().orEmpty())
        })
        findViewById<ImageButton>(R.id.search_prev).setOnClickListener { stepMatch(-1) }
        findViewById<ImageButton>(R.id.search_next).setOnClickListener { stepMatch(1) }
        findViewById<ImageButton>(R.id.search_close).setOnClickListener { closeSearch() }
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                if (searchBar.visibility == View.VISIBLE) {
                    closeSearch()
                    return
                }
                isEnabled = false
                onBackPressedDispatcher.onBackPressed()
                isEnabled = true
            }
        })
    }

    private fun openSearch() {
        searchBar.visibility = View.VISIBLE
        searchField.requestFocus()
        getSystemService(InputMethodManager::class.java)?.showSoftInput(searchField, InputMethodManager.SHOW_IMPLICIT)
        performSearch(searchField.text.toString())
    }

    private fun closeSearch() {
        searchBar.visibility = View.GONE
        searchField.text.clear()
        getSystemService(InputMethodManager::class.java)?.hideSoftInputFromWindow(searchField.windowToken, 0)
        searchMatchPositions = emptyList()
        searchMatchIndex = -1
        adapter.setHighlighted(null)
    }

    private fun performSearch(query: String) {
        val q = query.trim()
        if (q.isEmpty()) {
            searchMatchPositions = emptyList()
            searchMatchIndex = -1
            searchCount.text = "0/0"
            adapter.setHighlighted(null)
            return
        }
        searchMatchPositions = adapter.currentItems().withIndex()
            .filter { (_, m) -> m.notice == null && m.file == null && m.body.contains(q, ignoreCase = true) }
            .map { it.index }
        searchMatchIndex = if (searchMatchPositions.isEmpty()) -1 else searchMatchPositions.lastIndex
        updateSearchCount()
        if (searchMatchIndex >= 0) goToMatch() else adapter.setHighlighted(null)
    }

    private fun stepMatch(delta: Int) {
        if (searchMatchPositions.isEmpty()) return
        searchMatchIndex = (searchMatchIndex + delta + searchMatchPositions.size) % searchMatchPositions.size
        updateSearchCount()
        goToMatch()
    }

    private fun updateSearchCount() {
        searchCount.text = if (searchMatchPositions.isEmpty()) "0/0" else "${searchMatchIndex + 1}/${searchMatchPositions.size}"
    }

    private fun goToMatch() {
        val pos = searchMatchPositions.getOrNull(searchMatchIndex) ?: return
        val message = adapter.currentItems().getOrNull(pos) ?: return
        adapter.setHighlighted(message.id)
        (list.layoutManager as LinearLayoutManager).scrollToPositionWithOffset(pos, list.height / 3)
    }

    private fun showAttachMenu() {
        val options = arrayOf(
            getString(R.string.attach_camera),
            getString(R.string.attach_photo),
            getString(R.string.attach_video),
            getString(R.string.attach_audio),
            getString(R.string.attach_file),
        )
        niixDialog(this)
            .setTitle(R.string.attach_choose)
            .setItems(options) { _, which ->
                when (which) {
                    0 -> launchCamera()
                    1 -> pickImage.launch("image/*")
                    2 -> pickVideo.launch("video/*")
                    3 -> requestAudio()
                    else -> pickFile.launch("*/*")
                }
            }
            .show()
    }

    private fun launchCamera() {
        if (checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) {
            launchCameraInternal()
        } else {
            cameraPermission.launch(Manifest.permission.CAMERA)
        }
    }

    private fun launchCameraInternal() {
        val file = File(TempFiles.shared(this), "cam_${System.currentTimeMillis()}.jpg")
        cameraOutput = file
        val uri = FileProvider.getUriForFile(this, "$packageName.fileprovider", file)
        runCatching { takePhoto.launch(uri) }.onFailure { toast(it.message.orEmpty()) }
    }

    private fun requestAudio() {
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) {
            startRecording()
        } else {
            micPermission.launch(Manifest.permission.RECORD_AUDIO)
        }
    }

    @SuppressLint("MissingPermission")
    private fun startRecording() {
        val minimum = AudioRecord.getMinBufferSize(AUDIO_SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT)
        if (minimum <= 0) {
            toast(getString(R.string.toast_failed, ""))
            return
        }
        val rec = try {
            AudioRecord(
                MediaRecorder.AudioSource.MIC,
                AUDIO_SAMPLE_RATE,
                AudioFormat.CHANNEL_IN_MONO,
                AudioFormat.ENCODING_PCM_16BIT,
                maxOf(minimum, AUDIO_SAMPLE_RATE / 2),
            )
        } catch (e: Exception) {
            toast(getString(R.string.toast_failed, e.message.orEmpty()))
            return
        }
        if (rec.state != AudioRecord.STATE_INITIALIZED) {
            rec.release()
            toast(getString(R.string.toast_failed, ""))
            return
        }
        val voice = try {
            VoiceRecording(AUDIO_SAMPLE_RATE.toUInt())
        } catch (e: Exception) {
            rec.release()
            toast(getString(R.string.toast_failed, e.message.orEmpty()))
            return
        }
        try {
            rec.startRecording()
        } catch (e: Exception) {
            rec.release()
            voice.cancel()
            toast(getString(R.string.toast_failed, e.message.orEmpty()))
            return
        }
        audioRecord = rec
        recording = voice
        recordingOn = true
        recordThread = Thread({
            val chunk = ShortArray(AUDIO_SAMPLE_RATE / 10)
            while (recordingOn) {
                val read = rec.read(chunk, 0, chunk.size)
                if (read < 0) break
                if (read == 0) continue
                val more = voice.push(chunk.copyOf(read).asList())
                if (!more) {
                    runOnUiThread { stopRecording(true) }
                    break
                }
            }
            chunk.fill(0)
        }, "niix-voice").apply { start() }
        recordDialog = niixDialog(this)
            .setTitle(R.string.audio_recording)
            .setCancelable(false)
            .setPositiveButton(R.string.audio_stop_send) { _, _ -> stopRecording(true) }
            .setNegativeButton(R.string.audio_cancel) { _, _ -> stopRecording(false) }
            .show()
    }

    private fun stopRecording(send: Boolean) {
        val rec = audioRecord ?: return
        val voice = recording ?: return
        audioRecord = null
        recording = null
        recordingOn = false
        recordDialog?.dismiss()
        recordDialog = null
        val reader = recordThread
        recordThread = null
        runCatching { rec.stop() }
        runCatching { reader?.join(2_000) }
        rec.release()
        if (!send) {
            voice.cancel()
            return
        }
        val replyTo = pendingReplyTo?.id
        cancelReply()
        val core = app.niix ?: run { voice.cancel(); return }
        lifecycleScope.launch {
            val result = withContext(Dispatchers.IO) {
                runCatching {
                    val clip = voice.finish()
                    try {
                        core.sendVoice(conversationId, clip, replyTo)
                    } finally {
                        clip.ogg.fill(0)
                    }
                }
            }
            result.exceptionOrNull()?.let { toast(getString(R.string.toast_failed, it.message.orEmpty())) }
            load()
        }
    }

    override fun onPause() {
        if (audioRecord != null) stopRecording(false)
        hideQuickCall()
        super.onPause()
    }

    private fun onPicked(uri: Uri, fallbackMime: String) {
        lifecycleScope.launch {
            val prepared = withContext(Dispatchers.IO) {
                val mime = contentResolver.getType(uri) ?: fallbackMime
                val name = displayNameOf(uri)
                val temp = File(cacheDir, "att_${System.currentTimeMillis()}")
                runCatching {
                    val ok = contentResolver.openInputStream(uri)?.use { input ->
                        temp.outputStream().use { input.copyTo(it) }
                        true
                    } ?: false
                    if (ok) Triple(temp, mime, name) else null
                }.getOrNull().also { result ->
                    if (result == null) runCatching { temp.delete() }
                }
            }
            if (prepared == null) {
                toast(getString(R.string.toast_failed, ""))
                return@launch
            }
            val (file, mime, name) = prepared
            val kind = if (mime.startsWith("image/")) FileKind.IMAGE else FileKind.FILE
            sendFile(file, name ?: (file.name + extensionFor(mime)), mime, kind, 0u)
        }
    }

    private fun displayNameOf(uri: Uri): String? = runCatching {
        contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
            if (cursor.moveToFirst()) cursor.getString(0) else null
        }
    }.getOrNull()

    private fun sendFile(file: File, name: String, mime: String, kind: FileKind, durationMs: UInt) {
        val replyTo = pendingReplyTo?.id
        cancelReply()
        val core = app.niix ?: run { file.delete(); return }
        lifecycleScope.launch {
            val result = withContext(Dispatchers.IO) {
                try {
                    runCatching { core.sendFile(conversationId, file.absolutePath, name, mime, kind, durationMs, "", replyTo) }
                } finally {
                    file.delete()
                }
            }
            result.exceptionOrNull()?.let { toast(getString(R.string.toast_failed, it.message.orEmpty())) }
            load()
        }
    }

    override fun onResume() {
        super.onResume()
        if (isFinishing || !app.isOpen()) return
        adapter.blurEnabled = runCatching { app.niix?.prefs()?.blurPreviews }.getOrNull() ?: true
        load()
        withCore({ it.markRead(conversationId) })
        updateHeader()
        CallReadiness.onReturn(this)
    }

    private fun updateHeader() {
        val group = isGroupOrNull ?: return
        val toolbar = findViewById<MaterialToolbar>(R.id.toolbar)
        withCore({ it.chat(conversationId) }) { chat ->
            toolbar.title = chat.title
            if (group) {
                toolbar.subtitle = null
                return@withCore
            }
            val person = chat.contact
            contact = person
            toolbar.subtitle = if (person?.verified == true) null else getString(R.string.unverified_indicator)
            val availability = callAvailability(person)
            if (availability != callAvailability) {
                callAvailability = availability
            }
            if (availability == CallAvailability.READY || availability == CallAvailability.WAITING_FOR_THEM) {
                CallReadiness.promptIfNeeded(this)
            }
        }
    }

    private fun openDetails() {
        val group = isGroupOrNull ?: return
        if (group) {
            startActivity(Intent(this, GroupInfoActivity::class.java).putExtra(GroupInfoActivity.EXTRA_ID, conversationId))
        } else {
            val person = contact ?: return
            startActivity(
                Intent(this, ProfileActivity::class.java)
                    .putExtra(ProfileActivity.EXTRA_CONTACT, person.id)
                    .putExtra(ProfileActivity.EXTRA_FROM_CHAT, true),
            )
        }
    }

    private fun load() {
        val core = app.niix ?: return
        lifecycleScope.launch {
            val messages = withContext(Dispatchers.IO) { runCatching { core.messages(conversationId) }.getOrNull() } ?: return@launch
            if (isFinishing || isDestroyed) return@launch
            adapter.submit(messages)
            if (::searchBar.isInitialized && searchBar.visibility == View.VISIBLE) {
                performSearch(searchField.text.toString())
            } else if (messages.isNotEmpty()) {
                list.scrollToPosition(messages.size - 1)
            }
        }
    }

    private var pendingReplyTo: MessageInfo? = null

    private fun wireReplyCancel() {
        findViewById<View>(R.id.reply_cancel).setOnClickListener { cancelReply() }
    }

    private fun copyMessage(message: MessageInfo) {
        copyText(message.body, R.string.message_copied, sensitive = true)
    }

    private fun beginReply(message: MessageInfo) {
        pendingReplyTo = message
        val banner = findViewById<TextView>(R.id.reply_banner)
        banner.visibility = View.VISIBLE
        banner.text = getString(
            R.string.reply_banner,
            if (message.file != null && message.body.isBlank()) getString(R.string.attachment_label) else message.body.take(60),
        )
        findViewById<View>(R.id.reply_cancel).visibility = View.VISIBLE
    }

    private fun cancelReply() {
        pendingReplyTo = null
        findViewById<TextView>(R.id.reply_banner).visibility = View.GONE
        findViewById<View>(R.id.reply_cancel).visibility = View.GONE
    }

    private fun send(text: String) {
        val replyTo = pendingReplyTo?.id
        cancelReply()
        withCore({ core ->
            if (replyTo != null) core.sendReply(conversationId, text, replyTo) else core.sendText(conversationId, text)
        }) { load() }
    }

    private fun blockContact(contactId: Long) {
        withCore({ it.setBlocked(contactId, true) }) {
            toast(getString(R.string.toast_blocked))
            finish()
        }
    }

    private fun unblockContact(contactId: Long) {
        withCore({ it.setBlocked(contactId, false) }) {
            toast(getString(R.string.toast_unblocked))
            updateHeader()
        }
    }

    override fun onCreateOptionsMenu(menu: Menu): Boolean {
        menuInflater.inflate(R.menu.chat_menu, menu)
        return true
    }

    override fun onOptionsItemSelected(item: MenuItem): Boolean = when (item.itemId) {
        R.id.action_more -> {
            showChatMenu()
            true
        }
        else -> super.onOptionsItemSelected(item)
    }

    private fun placeCall() {
        if (isGroupOrNull != false) {
            toast(getString(R.string.calls_unavailable))
            return
        }
        withCore({ it.chat(conversationId).contact }) { person ->
            contact = person
            val availability = callAvailability(person)
            callAvailability = availability
            when (availability) {
                CallAvailability.READY, CallAvailability.WAITING_FOR_THEM -> CallActivity.call(this, conversationId)
                CallAvailability.NOT_ALLOWED, CallAvailability.NEEDS_VERIFICATION -> confirmAllowCalls(availability)
                CallAvailability.UNAVAILABLE -> toast(getString(R.string.calls_unavailable))
            }
        }
    }

    private fun toggleCallsAllowed() {
        val person = contact ?: return
        when (val availability = callAvailability) {
            CallAvailability.READY, CallAvailability.WAITING_FOR_THEM -> withCore({ it.setCallsAllowed(person.id, false) }) {
                toast(getString(R.string.calls_stopped_toast))
                updateHeader()
            }
            CallAvailability.NOT_ALLOWED, CallAvailability.NEEDS_VERIFICATION -> confirmAllowCalls(availability)
            CallAvailability.UNAVAILABLE, null -> toast(getString(R.string.calls_unavailable))
        }
    }

    private fun confirmAllowCalls(availability: CallAvailability) {
        val person = contact ?: return
        if (availability == CallAvailability.NEEDS_VERIFICATION) {
            niixDialog(this)
                .setTitle(R.string.calls_allow_title)
                .setMessage(R.string.calls_need_verification)
                .setPositiveButton(R.string.action_safety_number) { _, _ ->
                    contactDialogs.showSafetyNumber(person.id) { updateHeader() }
                }
                .setNegativeButton(R.string.dialog_cancel, null)
                .show()
            return
        }
        niixDialog(this)
            .setTitle(R.string.calls_allow_title)
            .setMessage(getString(R.string.calls_allow_body, currentTitle()))
            .setPositiveButton(R.string.call_allow_action) { _, _ ->
                withCore({ it.setCallsAllowed(person.id, true) }) {
                    toast(getString(R.string.calls_allowed_toast))
                    CallReadiness.promptIfNeeded(this, force = true)
                    updateHeader()
                }
            }
            .setNegativeButton(R.string.dialog_cancel, null)
            .show()
    }

    private fun currentTitle(): String =
        findViewById<MaterialToolbar>(R.id.toolbar).title?.toString().orEmpty().ifBlank { getString(R.string.app_name) }

    private fun showMessageActions(message: MessageInfo) {
        val options = mutableListOf(getString(R.string.action_reply))
        if (message.body.isNotBlank()) {
            options.add(getString(R.string.action_copy))
        }
        if (message.outgoing && message.status == MessageStatus.FAILED && message.file == null) {
            options.add(getString(R.string.action_send_again))
        }
        options.add(getString(R.string.delete_for_me))
        if (message.outgoing) options.add(getString(R.string.delete_for_everyone))
        niixDialog(this)
            .setItems(options.toTypedArray()) { _, which ->
                when (options[which]) {
                    getString(R.string.action_reply) -> beginReply(message)
                    getString(R.string.action_copy) -> copyMessage(message)
                    getString(R.string.action_send_again) -> withCore({ it.sendAgain(message.id) }) { load() }
                    getString(R.string.delete_for_me) -> runDelete(false, message.id)
                    getString(R.string.delete_for_everyone) -> runDelete(true, message.id)
                }
            }
            .show()
    }

    private fun runDelete(forEveryone: Boolean, messageId: Long) {
        withCore({ if (forEveryone) it.deleteForEveryone(messageId) else it.deleteMessage(messageId) }) {
            load()
            toast(getString(R.string.toast_deleted))
        }
    }

    private fun bindAttachmentImage(imageView: ImageView, messageId: Long) {
        val core = app.niix ?: return
        lifecycleScope.launch {
            val bytes = withContext(Dispatchers.IO) { runCatching { core.fileBytes(messageId, MAX_INLINE_IMAGE_BYTES) }.getOrNull() } ?: return@launch
            if (imageView.tag != messageId) return@launch
            val bmp = withContext(Dispatchers.Default) { SafeBitmap.decodeBytes(bytes) }
            if (imageView.tag == messageId && bmp != null) imageView.setImageBitmap(bmp)
        }
    }

    private fun openAttachment(message: MessageInfo, file: FileInfo) {
        val core = app.niix ?: return
        lifecycleScope.launch {
            val mime = file.mime
            val dest = File(TempFiles.shared(this@ChatActivity), "open_${message.id}${extensionFor(mime)}")
            val ok = withContext(Dispatchers.IO) { runCatching { core.saveFile(message.id, dest.absolutePath) }.isSuccess }
            if (!ok) {
                dest.delete()
                toast(getString(R.string.attachment_download_failed))
                return@launch
            }
            if (mime.startsWith("image/") || mime.startsWith("video/") || mime.startsWith("audio/") || file.kind == FileKind.VOICE) {
                startActivity(
                    Intent(this@ChatActivity, MediaViewerActivity::class.java)
                        .putExtra(MediaViewerActivity.EXTRA_PATH, dest.absolutePath)
                        .putExtra(MediaViewerActivity.EXTRA_MIME, mime),
                )
            } else {
                confirmSaveToDownloads(message, file, dest)
            }
        }
    }

    private fun confirmSaveToDownloads(message: MessageInfo, file: FileInfo, decrypted: File) {
        val name = "niix-${message.id}${extensionFor(file.mime)}"
        niixDialog(this)
            .setTitle(R.string.attachment_save_title)
            .setMessage(getString(R.string.attachment_save_warning, name))
            .setPositiveButton(R.string.attachment_save_confirm) { _, _ ->
                lifecycleScope.launch {
                    val saved = withContext(Dispatchers.IO) { saveToDownloads(decrypted, name, file.mime) }
                    decrypted.delete()
                    toast(if (saved) getString(R.string.attachment_saved, name) else getString(R.string.attachment_save_failed))
                }
            }
            .setNegativeButton(R.string.dialog_cancel) { _, _ -> decrypted.delete() }
            .setOnCancelListener { decrypted.delete() }
            .show()
    }

    private fun saveToDownloads(source: File, displayName: String, mime: String): Boolean = runCatching {
        val values = ContentValues().apply {
            put(MediaStore.Downloads.DISPLAY_NAME, displayName)
            put(MediaStore.Downloads.MIME_TYPE, mime.ifBlank { "application/octet-stream" })
            put(MediaStore.Downloads.IS_PENDING, 1)
        }
        val resolver = contentResolver
        val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values) ?: return@runCatching false
        val written = resolver.openOutputStream(uri)?.use { out -> source.inputStream().use { it.copyTo(out) } } != null
        if (!written) {
            resolver.delete(uri, null, null)
            return@runCatching false
        }
        values.clear()
        values.put(MediaStore.Downloads.IS_PENDING, 0)
        resolver.update(uri, values, null, null)
        true
    }.getOrDefault(false)

    private fun extensionFor(mime: String): String {
        val ext = MimeTypeMap.getSingleton().getExtensionFromMimeType(mime)
        return if (!ext.isNullOrEmpty()) ".$ext" else ""
    }

    // ---- Constants ----
    companion object {
        const val EXTRA_ID = "conversation_id"
        const val EXTRA_TITLE = "conversation_title"

        private const val QUICK_CALL_SHOWN_MILLIS = 4_000L
        private const val QUICK_CALL_ANIMATION_MILLIS = 150L

        private const val MAX_INLINE_IMAGE_BYTES = 20_971_520uL

        private const val AUDIO_SAMPLE_RATE = 48_000
    }
}
