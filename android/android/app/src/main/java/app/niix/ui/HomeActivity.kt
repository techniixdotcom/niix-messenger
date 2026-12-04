package app.niix.ui

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.ColorStateList
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
import android.provider.Settings
import android.text.TextUtils
import android.view.GestureDetector
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.widget.ImageButton
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.activity.BackEventCompat
import androidx.activity.OnBackPressedCallback
import androidx.core.view.GravityCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.drawerlayout.widget.DrawerLayout
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import androidx.recyclerview.widget.LinearLayoutManager
import androidx.recyclerview.widget.RecyclerView
import app.niix.ConnectionService
import app.niix.Notifications
import app.niix.R
import app.niix.StopEvidence
import app.niix.Updater
import com.google.android.material.button.MaterialButton
import kotlin.math.abs
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.niix_ffi.ChatInfo
import uniffi.niix_ffi.Standing
import uniffi.niix_ffi.UpdateOffer

class HomeActivity : SecureActivity() {

    private lateinit var groupAdapter: ConversationAdapter
    private lateinit var contactAdapter: ConversationAdapter
    private lateinit var groupsEmpty: View
    private lateinit var contactsEmpty: View

    private lateinit var drawerLayout: DrawerLayout
    private lateinit var drawerContactAdapter: ConversationAdapter
    private lateinit var drawerContactsEmpty: View

    private val avatars by lazy { Avatars(this) { app.niix } }
    private val contactDialogs by lazy { ContactDialogs(this) }

    private var initialized = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (app.niix == null) {
            finish()
            return
        }
        setContentView(R.layout.activity_home)
        PullToRefresh.attach(this, findViewById(R.id.home_refresh)) { load() }

        groupsEmpty = findViewById(R.id.groups_empty)
        contactsEmpty = findViewById(R.id.contacts_empty)

        drawerLayout = findViewById(R.id.drawer_layout)
        applyStatusBarInsets()
        drawerContactsEmpty = findViewById(R.id.drawer_contacts_empty)
        drawerContactAdapter = ConversationAdapter(
            onClick = { row -> openContactFromDrawer(row) },
            loadAvatar = { tv, key -> avatars.apply(tv, key) },
            onLongClick = { row -> showConversationOptions(row, isGroup = false) },
        )
        findViewById<RecyclerView>(R.id.drawer_contact_list).apply {
            layoutManager = LinearLayoutManager(this@HomeActivity)
            adapter = drawerContactAdapter
            isNestedScrollingEnabled = false
        }
        drawerLayout.addDrawerListener(object : DrawerLayout.SimpleDrawerListener() {
            override fun onDrawerOpened(drawerView: View) = loadDrawerContacts()
        })
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            /** Which edge the back gesture under way came from, where Android says (14 and later). */
            private var edge: Int? = null

            override fun handleOnBackStarted(backEvent: BackEventCompat) {
                edge = backEvent.swipeEdge
            }

            override fun handleOnBackCancelled() {
                edge = null
            }

            /**
             * With gesture navigation, a swipe that starts at the edge of the screen is Android's
             * back gesture and never reaches the screen, so the main screen's own swipes (see
             * swipeDetector) only work from further in. Back here is therefore read the same way:
             * a swipe in from the drawer's edge opens the contacts, as a swipe that way does
             * anywhere else, and every other back puts NiiX in the background, running, as a swipe
             * the other way does. Back never closes the app outright from here.
             */
            override fun handleOnBackPressed() {
                val from = edge
                edge = null
                if (drawerLayout.isDrawerOpen(GravityCompat.START)) {
                    drawerLayout.closeDrawer(GravityCompat.START)
                    return
                }
                val rtl = resources.configuration.layoutDirection == View.LAYOUT_DIRECTION_RTL
                val drawerEdge = if (rtl) BackEventCompat.EDGE_RIGHT else BackEventCompat.EDGE_LEFT
                if (from == drawerEdge) {
                    drawerLayout.openDrawer(GravityCompat.START)
                } else {
                    moveTaskToBack(true)
                }
            }
        })

        groupAdapter = ConversationAdapter(
            onClick = { row -> openChat(row) },
            loadAvatar = { tv, key -> avatars.apply(tv, key) },
            onLongClick = { row -> showConversationOptions(row, isGroup = true) },
            onAvatarClick = { row -> enlargeAvatar(row.avatarKey) },
        )
        contactAdapter = ConversationAdapter(
            onClick = { row -> openChat(row) },
            loadAvatar = { tv, key -> avatars.apply(tv, key) },
            onLongClick = { row -> showConversationOptions(row, isGroup = false) },
            onAvatarClick = { row -> row.contact?.let { openProfile(it) } },
        )
        findViewById<RecyclerView>(R.id.group_list).apply {
            layoutManager = LinearLayoutManager(this@HomeActivity)
            adapter = groupAdapter
            isNestedScrollingEnabled = false
        }
        findViewById<RecyclerView>(R.id.contact_list).apply {
            layoutManager = LinearLayoutManager(this@HomeActivity)
            adapter = contactAdapter
            isNestedScrollingEnabled = false
        }

        findViewById<ImageView>(R.id.action_settings).setOnClickListener {
            startActivity(Intent(this, SettingsActivity::class.java))
        }
        findViewById<TextView>(R.id.self_avatar).setOnClickListener {
            startActivity(Intent(this, ProfileActivity::class.java))
        }
        findViewById<ImageView>(R.id.action_wipe).setOnClickListener { wipeNow() }
        // Straight to the new conversation screen; a group is a tab there.
        findViewById<ImageButton>(R.id.fab_new).setOnClickListener {
            startActivity(Intent(this, NewMessageActivity::class.java))
        }

        lifecycleScope.launch {
            // One reload per burst: each change restarts a short wait and only the last one
            // reloads. 100 ms isn't noticeable, a list flickering like crazy is.
            app.events.collectLatest {
                delay(100)
                if (app.isOpen()) load()
            }
        }
        // Only a fresh start counts as opening the app, not the screen being recreated.
        checkForUpdates(appOpened = savedInstanceState == null)
    }

    private fun wipeNow() {
        val skip = runCatching { app.niix?.prefs()?.wipeWithoutAsking }.getOrNull() ?: false
        if (skip) {
            performWipe()
            return
        }
        niixDialog(this)
            .setTitle(R.string.wipe_now_title)
            .setMessage(R.string.wipe_now_body)
            .setPositiveButton(R.string.wipe_now_confirm) { _, _ -> performWipe() }
            .setNegativeButton(R.string.dialog_cancel, null)
            .showDestructive()
    }

    private fun performWipe() {
        val core = app.niix ?: return
        lifecycleScope.launch {
            // The account's other devices are told first; this one is erased either way.
            withContext(Dispatchers.IO) {
                runCatching { core.wipeEverywhere() }.onFailure { runCatching { core.wipe() } }
            }
            wiped(this@HomeActivity)
        }
    }

    /**
     * Checks for an update each time the app is opened, then about once a day for as long as it
     * stays open. Over Tor unless that has been turned off.
     */
    private fun checkForUpdates(appOpened: Boolean) {
        // Play delivers updates for the Play build, which has no permission to install one itself.
        if (!Updater.available(app.niix)) return
        lifecycleScope.launch {
            if (appOpened) checkForUpdateNow()
            repeatOnLifecycle(Lifecycle.State.STARTED) {
                while (true) {
                    delay(Updater.untilNextCheck(this@HomeActivity))
                    checkForUpdateNow()
                }
            }
        }
    }

    /**
     * One check, offering the update if there is one. Sets when the next is due: in about a day,
     * or in an hour if this one failed or Tor wasn't up in time.
     */
    private suspend fun checkForUpdateNow() {
        if (!Updater.enabled(this)) {
            Updater.scheduleNext(this, worked = true)
            return
        }
        val core = app.niix ?: return
        val overTor = runCatching { core.prefs().updateOverTor }.getOrDefault(true)
        if (overTor) {
            // Tor may still be starting. Checking without it would make the "over Tor" setting
            // a lie, so it waits.
            val up = withTimeoutOrNull(TOR_WAIT_MILLIS) {
                while (runCatching { core.torProgress()?.ready }.getOrNull() != true) delay(1_000)
                true
            }
            if (up == null) {
                Updater.scheduleNext(this, worked = false)
                return
            }
        }
        val result = withContext(Dispatchers.IO) { runCatching { Updater.check(core) } }
        Updater.scheduleNext(this, worked = result.isSuccess)
        val offer = result.getOrNull() ?: return
        if (isFinishing || isDestroyed) return
        offerUpdate(offer)
    }

    private fun offerUpdate(offer: UpdateOffer) {
        niixDialog(this)
            .setTitle(getString(R.string.update_available_title, Updater.displayVersion(this, offer)))
            .setMessage(offer.notes.ifBlank { getString(R.string.update_no_changelog) })
            .setPositiveButton(R.string.update_install) { _, _ ->
                UpdateDownloadDialog.start(this, offer) { apk ->
                    lifecycleScope.launch {
                        val problem = withContext(Dispatchers.IO) { Updater.install(applicationContext, apk) }
                        problem?.let { toast(it) }
                    }
                }
            }
            .setNegativeButton(R.string.dialog_cancel, null)
            .show()
    }

    private fun applyStatusBarInsets() {
        val content = findViewById<LinearLayout>(R.id.home_content_root)
        val drawer = findViewById<LinearLayout>(R.id.contacts_drawer)
        val fab = findViewById<ImageButton>(R.id.fab_new)
        val fabBaseMarginPx = dp(24)
        ViewCompat.setOnApplyWindowInsetsListener(drawerLayout) { _, insets ->
            val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars())
            content.setPadding(content.paddingLeft, bars.top, content.paddingRight, content.paddingBottom)
            drawer.setPadding(drawer.paddingLeft, bars.top, drawer.paddingRight, drawer.paddingBottom)
            (fab.layoutParams as ViewGroup.MarginLayoutParams).bottomMargin = fabBaseMarginPx + bars.bottom
            fab.requestLayout()
            insets
        }
        ViewCompat.requestApplyInsets(drawerLayout)
    }

    /** Whether the contacts drawer was showing when the current touch began. */
    private var drawerShownAtDown = false

    /**
     * Swiping across the main screen. Right opens the contacts (left in right-to-left languages,
     * where the drawer is on the other side); the opposite sends NiiX to the background, like the
     * home button, where it keeps running and receiving. Only clear, fast, mostly sideways swipes
     * count, so scrolling the lists isn't mistaken for one, and none while the drawer is out: the
     * drawer handles its own closing.
     */
    private val swipeDetector by lazy {
        val density = resources.displayMetrics.density
        val minTravel = 80 * density
        val minVelocity = 600 * density
        GestureDetector(
            this,
            object : GestureDetector.SimpleOnGestureListener() {
                override fun onFling(e1: MotionEvent?, e2: MotionEvent, velocityX: Float, velocityY: Float): Boolean {
                    val start = e1 ?: return false
                    if (drawerShownAtDown) return false
                    val dx = e2.x - start.x
                    val dy = e2.y - start.y
                    val sideways = abs(dx) >= minTravel && abs(dy) < abs(dx) * 0.6f
                    if (!sideways || abs(velocityX) < minVelocity) return false
                    val rtl = resources.configuration.layoutDirection == View.LAYOUT_DIRECTION_RTL
                    val towardsContacts = if (rtl) dx < 0 else dx > 0
                    if (towardsContacts) {
                        drawerLayout.openDrawer(GravityCompat.START)
                    } else {
                        moveTaskToBack(true)
                    }
                    return true
                }
            },
        )
    }

    override fun dispatchTouchEvent(ev: MotionEvent): Boolean {
        if (ev.actionMasked == MotionEvent.ACTION_DOWN) {
            drawerShownAtDown = ::drawerLayout.isInitialized && drawerLayout.isDrawerVisible(GravityCompat.START)
        }
        if (::drawerLayout.isInitialized) swipeDetector.onTouchEvent(ev)
        return super.dispatchTouchEvent(ev)
    }

    override fun onResume() {
        super.onResume()
        if (isFinishing || !app.isOpen()) return
        Notifications.clearMessages(this)
        // Setup chose linking and it hasn't happened yet: back to the code, unless the person
        // backed out of it. Closing the app or the phone locking doesn't count as backing out.
        val standing = runCatching { app.niix?.standing() }.getOrNull()
        if (standing == Standing.WAITING && !LinkDeviceActivity.backedOut(this)) {
            startActivity(Intent(this, LinkDeviceActivity::class.java))
            return
        }
        if (!initialized) {
            initialized = true
            requestNotificationPermissionIfNeeded()
            requestBatteryExemptionOnce()
        }
        // Outside the initialised check: the service may have been stopped while the screen was
        // off and has to come back up here. Starting a running service does nothing.
        runCatching { ConnectionService.start(this) }
        avatars.forget(Avatars.SELF)
        loadSelfAvatar()
        load()
        maybeShowStoppedNotice()
    }

    /**
     * Explains late messages when Android stopped NiiX in the background while the phone stayed
     * on. At most once a day, and not with "Disconnect when locked", where stopping is intended.
     */
    private fun maybeShowStoppedNotice() {
        val gap = StopEvidence.take(this) ?: return
        val disconnect = runCatching { app.niix?.prefs()?.disconnectWhenLocked }.getOrNull() ?: false
        if (disconnect) return
        val prefs = app.uiPrefs
        val now = System.currentTimeMillis()
        if (now - prefs.getLong(KEY_STOPPED_NOTICE_AT, 0) < STOPPED_NOTICE_INTERVAL_MILLIS) return
        prefs.edit().putLong(KEY_STOPPED_NOTICE_AT, now).apply()
        val minutes = (gap / 60_000).toInt()
        val duration = if (minutes >= 120) {
            resources.getQuantityString(R.plurals.duration_hours, minutes / 60, minutes / 60)
        } else {
            resources.getQuantityString(R.plurals.duration_minutes, minutes, minutes)
        }
        niixDialog(this)
            .setTitle(R.string.stopped_notice_title)
            .setMessage(getString(R.string.stopped_notice_body, duration))
            .setPositiveButton(R.string.stopped_notice_settings) { _, _ ->
                runCatching { startActivity(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)) }
            }
            .setNegativeButton(R.string.stopped_notice_dismiss, null)
            .show()
    }

    private fun loadSelfAvatar() {
        val tv = findViewById<TextView>(R.id.self_avatar)
        withCore({ it.name() }) { name ->
            avatars.initial(tv, name)
            avatars.apply(tv, Avatars.SELF)
        }
    }

    private fun load() {
        val core = app.niix ?: return
        lifecycleScope.launch {
            val loaded = withContext(Dispatchers.IO) {
                runCatching {
                    // Defaulting to blurred is the safe choice.
                    val blur = runCatching { core.prefs().blurPreviews }.getOrDefault(true)
                    blur to core.chats()
                }.getOrNull()
            } ?: return@launch
            if (isFinishing || isDestroyed) return@launch
            val (blur, chats) = loaded
            val accepted = chats.filter { it.accepted }
            val groups = accepted.filter { it.isGroup }.map { row(it, blur) }.sortedByDescending { it.time }
            val contacts = accepted.filter { !it.isGroup }.map { row(it, blur) }.sortedByDescending { it.time }
            groupAdapter.submit(groups)
            contactAdapter.submit(contacts)
            groupsEmpty.visibility = if (groups.isEmpty()) View.VISIBLE else View.GONE
            contactsEmpty.visibility = if (contacts.isEmpty()) View.VISIBLE else View.GONE
            renderRequests(chats.filter { !it.accepted }.sortedByDescending { it.lastAt })
        }
    }

    private fun row(chat: ChatInfo, blur: Boolean) = ConversationRow(
        avatarKey = if (chat.isGroup) Avatars.group(chat.conversation) else Avatars.contact(chat.contact?.id ?: -1),
        conversation = chat.conversation,
        contact = chat.contact?.id,
        title = chat.title,
        preview = chatPreview(this, chat),
        time = chat.lastAt,
        previewHidden = blur && chat.lastBody != null && !chat.lastOutgoing && chat.lastNotice == null,
    )

    private fun renderRequests(requests: List<ChatInfo>) {
        val section = findViewById<LinearLayout>(R.id.requests_section)
        val list = findViewById<LinearLayout>(R.id.requests_list)
        section.visibility = if (requests.isEmpty()) View.GONE else View.VISIBLE
        list.removeAllViews()
        for (chat in requests) {
            val contact = chat.contact
            if (chat.isGroup) {
                list.addView(
                    requestRow(
                        title = chat.title,
                        preview = getString(R.string.group_invite_preview, chat.members.toInt(), chat.lastSender.orEmpty().take(10)),
                        onAccept = { it.acceptGroup(chat.conversation) },
                        onBlock = { it.deleteGroup(chat.conversation) },
                    ),
                )
            } else if (contact != null) {
                list.addView(
                    requestRow(
                        title = chat.title,
                        preview = getString(R.string.request_unverified_prefix, chatPreview(this, chat)),
                        onAccept = { it.acceptContact(contact.id) },
                        onBlock = { it.setBlocked(contact.id, true) },
                    ),
                )
            }
        }
    }

    private fun requestRow(title: String, preview: String, onAccept: (uniffi.niix_ffi.Niix) -> Unit, onBlock: (uniffi.niix_ffi.Niix) -> Unit): View {
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(16), dp(8), dp(16), dp(8))
        }
        val text = TextView(this).apply {
            text = "${title.take(16)}\n$preview"
            setTextColor(themeColor(R.attr.niixOnSurface))
            textSize = 13f
            maxLines = 2
            ellipsize = TextUtils.TruncateAt.END
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
        }
        val accept = requestButton(getString(R.string.request_accept), themeColor(R.attr.niixPrimary)) {
            withCore(onAccept) { load() }
        }
        val block = requestButton(getString(R.string.request_block), themeColor(R.attr.niixDanger)) {
            withCore(onBlock) { load() }
        }
        row.addView(text)
        row.addView(accept, LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply { marginStart = dp(8) })
        row.addView(block, LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply { marginStart = dp(8) })
        return row
    }

    private fun requestButton(label: String, color: Int, onClick: () -> Unit) =
        MaterialButton(this).apply {
            text = label
            isAllCaps = false
            textSize = 12f
            minWidth = 0
            minimumWidth = 0
            insetTop = 0
            insetBottom = 0
            setPadding(dp(14), 0, dp(14), 0)
            cornerRadius = dp(16)
            backgroundTintList = ColorStateList.valueOf(color)
            setTextColor(themeColor(R.attr.niixBg))
            setOnClickListener { onClick() }
        }

    private fun openChat(row: ConversationRow) {
        val conversation = row.conversation ?: return
        startActivity(
            Intent(this, ChatActivity::class.java)
                .putExtra(ChatActivity.EXTRA_ID, conversation)
                .putExtra(ChatActivity.EXTRA_TITLE, row.title),
        )
    }

    private fun openProfile(contact: Long) {
        startActivity(Intent(this, ProfileActivity::class.java).putExtra(ProfileActivity.EXTRA_CONTACT, contact))
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) contactDialogs.reassertKeyboard()
    }

    private fun loadDrawerContacts() {
        withCore({ it.contacts() }) { contacts ->
            val rows = contacts.map { c ->
                ConversationRow(
                    avatarKey = Avatars.contact(c.id),
                    conversation = null,
                    contact = c.id,
                    title = c.name,
                    preview = c.address,
                    time = 0,
                )
            }.sortedBy { it.title.lowercase() }
            drawerContactAdapter.submit(rows)
            drawerContactsEmpty.visibility = if (rows.isEmpty()) View.VISIBLE else View.GONE
        }
    }

    private fun openContactFromDrawer(row: ConversationRow) {
        val contact = row.contact ?: return
        drawerLayout.closeDrawer(GravityCompat.START)
        withCore({ it.conversationWith(contact) }) { conversation -> openChat(row.copy(conversation = conversation)) }
    }

    private fun enlargeAvatar(key: String) {
        lifecycleScope.launch { avatars.bitmap(key)?.let { showPhotoLarge(it) } }
    }

    /**
     * What a long press on a chat, or on a contact in the contacts drawer, offers: what the chat's
     * own menu does, without opening the chat first.
     */
    private fun showConversationOptions(row: ConversationRow, isGroup: Boolean) {
        withCore({ core ->
            // A contact from the drawer may have no chat yet: it is only looked for, not made.
            val conversation = row.conversation ?: row.contact?.let { c ->
                core.chats().firstOrNull { !it.isGroup && it.contact?.id == c }?.conversation
            }
            val muted = conversation?.let { core.isMuted(it) } ?: false
            val blocked = row.contact?.let { core.contact(it).blocked } ?: false
            Triple(conversation, muted, blocked)
        }) { (conversation, muted, blocked) ->
            val items = ArrayList<Pair<String, () -> Unit>>()
            fun add(label: Int, action: () -> Unit) {
                items.add(getString(label) to action)
            }
            val contact = row.contact
            if (isGroup && conversation != null) {
                add(R.string.menu_group_info) {
                    startActivity(Intent(this, GroupInfoActivity::class.java).putExtra(GroupInfoActivity.EXTRA_ID, conversation))
                }
            } else if (contact != null) {
                add(R.string.contact_profile_title) { openProfile(contact) }
            }
            add(R.string.menu_rename) {
                contactDialogs.rename(contact.takeIf { !isGroup }, conversation.takeIf { isGroup }, row.title) { refreshLists() }
            }
            if (!isGroup && contact != null) {
                add(R.string.action_safety_number) {
                    contactDialogs.showSafetyNumber(contact) { refreshLists() }
                }
            }
            add(R.string.menu_disappearing) {
                showTimerDialog({ core -> conversation ?: core.conversationWith(contact ?: error("no chat")) }) { refreshLists() }
            }
            add(if (muted) R.string.conversation_unmute else R.string.conversation_mute) {
                withCore({ core -> core.setMuted(conversation ?: core.conversationWith(contact ?: error("no chat")), !muted) }) {
                    toast(if (muted) R.string.conversation_unmuted else R.string.conversation_muted)
                }
            }
            if (!isGroup && contact != null) {
                add(if (blocked) R.string.menu_unblock else R.string.menu_block) {
                    withCore({ it.setBlocked(contact, !blocked) }) {
                        toast(if (blocked) R.string.toast_unblocked else R.string.toast_blocked)
                        refreshLists()
                    }
                }
            }
            // A contact with no chat yet has nothing to delete.
            if (conversation != null) add(R.string.action_delete) { confirmDeleteConversation(row, conversation, isGroup) }
            niixDialog(this)
                .setTitle(row.title)
                .setItems(items.map { it.first }.toTypedArray()) { _, which -> items[which].second() }
                .show()
        }
    }

    /** The chats and, when it's open, the contacts drawer, after one of them changed. */
    private fun refreshLists() {
        load()
        if (drawerLayout.isDrawerOpen(GravityCompat.START)) loadDrawerContacts()
    }

    private fun confirmDeleteConversation(row: ConversationRow, conversation: Long, isGroup: Boolean) {
        val message = if (isGroup) {
            getString(R.string.delete_conversation_group_message)
        } else {
            getString(R.string.delete_conversation_message, row.title)
        }
        niixDialog(this)
            .setTitle(R.string.delete_conversation_title)
            .setMessage(message)
            .setPositiveButton(R.string.action_delete) { _, _ ->
                withCore({ if (isGroup) it.deleteGroup(conversation) else it.clearChat(conversation) }) { refreshLists() }
            }
            .setNegativeButton(R.string.dialog_cancel, null)
            .showDestructive()
    }

    private fun requestBatteryExemptionOnce() {
        val prefs = app.uiPrefs
        if (prefs.getBoolean(KEY_BATTERY_ASKED, false)) return
        val power = getSystemService(PowerManager::class.java) ?: return
        if (power.isIgnoringBatteryOptimizations(packageName)) return
        prefs.edit().putBoolean(KEY_BATTERY_ASKED, true).apply()
        runCatching {
            @Suppress("BatteryLife")
            startActivity(
                Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS).setData(Uri.parse("package:$packageName")),
            )
        }
    }

    private fun requestNotificationPermissionIfNeeded() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
        }
    }

    private companion object {
        const val TOR_WAIT_MILLIS = 120_000L
        const val STOPPED_NOTICE_INTERVAL_MILLIS = 24L * 60 * 60 * 1000
        const val KEY_STOPPED_NOTICE_AT = "stopped_notice_at"
        const val KEY_BATTERY_ASKED = "battery_asked"
    }
}
