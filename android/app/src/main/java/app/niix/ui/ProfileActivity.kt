package app.niix.ui

import android.content.Intent
import android.graphics.Bitmap
import android.os.Bundle
import android.text.InputType
import android.view.View
import android.widget.EditText
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.graphics.drawable.RoundedBitmapDrawableFactory
import androidx.lifecycle.lifecycleScope
import app.niix.QrCodes
import app.niix.R
import com.google.android.material.appbar.MaterialToolbar
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * A profile page. Your own, with your photo, name and share code; or, with [EXTRA_CONTACT], a
 * contact's or group member's, with what you can do about them. Opened from group info with
 * [EXTRA_GROUP] it also has what a group admin can do. In both, tapping a photo shows it full size.
 */
class ProfileActivity : SecureActivity() {

    private lateinit var avatar: TextView
    private lateinit var name: TextView
    private var photo: Bitmap? = null

    /** The contact whose page this is, or null for your own. */
    private var contact: Long? = null

    /** The group this page was opened from, if any. */
    private var group: Long? = null
    private val contactDialogs by lazy { ContactDialogs(this) }

    private val pickPhoto = registerForActivityResult(ActivityResultContracts.GetContent()) { uri ->
        uri?.let {
            cropPhoto.launch(Intent(this, CropActivity::class.java).putExtra(CropActivity.EXTRA_SOURCE_URI, it.toString()))
        }
    }
    private val cropPhoto = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        if (result.resultCode == RESULT_OK) {
            result.data?.getStringExtra(CropActivity.EXTRA_RESULT_PATH)?.let { onPhotoCropped(it) }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_profile)
        avatar = findViewById(R.id.profile_avatar)
        name = findViewById(R.id.profile_name)
        contact = intent.getLongExtra(EXTRA_CONTACT, -1).takeIf { it >= 0 }
        group = intent.getLongExtra(EXTRA_GROUP, -1).takeIf { it >= 0 }
        findViewById<MaterialToolbar>(R.id.toolbar).setNavigationOnClickListener { finish() }
        avatar.setOnClickListener {
            val shown = photo
            when {
                shown != null -> showPhotoLarge(shown)
                contact == null -> pickPhoto.launch("image/*")
            }
        }
        val id = contact
        if (id == null) setUpSelf() else setUpContact(id)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus && contact != null) contactDialogs.reassertKeyboard()
    }

    override fun onResume() {
        super.onResume()
        if (isFinishing) return
        // Again on every resume: the chat can rename, block or verify the contact meanwhile.
        val id = contact
        if (id == null) loadProfile() else loadContact(id)
    }

    private fun setUpSelf() {
        findViewById<LinearLayout>(R.id.row_photo).setOnClickListener { pickPhoto.launch("image/*") }
        findViewById<LinearLayout>(R.id.row_remove_photo).setOnClickListener { removePhoto() }
        findViewById<LinearLayout>(R.id.row_name).setOnClickListener { changeNameDialog() }
        findViewById<LinearLayout>(R.id.row_code).setOnClickListener {
            startActivity(Intent(this, MyCodeActivity::class.java))
        }
        loadCode()
    }

    private fun setUpContact(id: Long) {
        findViewById<MaterialToolbar>(R.id.toolbar).setTitle(R.string.contact_profile_title)
        findViewById<View>(R.id.self_card).visibility = View.GONE
        findViewById<View>(R.id.code_card).visibility = View.GONE
        findViewById<View>(R.id.contact_card).visibility = View.VISIBLE
        findViewById<View>(R.id.row_message).setOnClickListener { openChat(id) }
        findViewById<View>(R.id.row_safety).setOnClickListener {
            contactDialogs.showSafetyNumber(id) { loadContact(id) }
        }
        findViewById<View>(R.id.row_mute).setOnClickListener { toggleMute(id) }
        group?.let { groupId ->
            findViewById<View>(R.id.row_group_promote).setOnClickListener {
                groupAction(closeAfter = false) { it.makeAdmin(groupId, id) }
            }
            findViewById<View>(R.id.row_group_remove).setOnClickListener { confirmRemoveFromGroup(groupId, id) }
        }
    }

    private fun loadProfile() {
        val core = app.niix ?: return
        lifecycleScope.launch {
            val loaded = withContext(Dispatchers.IO) { runCatching { core.name() to core.picture() }.getOrNull() } ?: return@launch
            val (username, bytes) = loaded
            val decoded = bytes?.let { withContext(Dispatchers.Default) { SafeBitmap.decodeBytes(it) } }
            name.text = username
            showAvatar(username, decoded)
            findViewById<LinearLayout>(R.id.row_remove_photo).visibility = if (decoded == null) View.GONE else View.VISIBLE
            findViewById<TextView>(R.id.profile_hint).setText(
                if (decoded == null) R.string.profile_photo_hint_add else R.string.profile_photo_hint_view,
            )
        }
    }

    private class ContactPage(
        val info: uniffi.niix_ffi.ContactInfo,
        val picture: ByteArray?,
        val muted: Boolean,
        val group: uniffi.niix_ffi.GroupInfo?,
    )

    private fun loadContact(id: Long) {
        val core = app.niix ?: return
        val groupId = group
        lifecycleScope.launch {
            val page = withContext(Dispatchers.IO) {
                runCatching {
                    val info = core.contact(id)
                    // Muting belongs to the chat; a group member who isn't a contact has none yet.
                    val chat = core.chats().firstOrNull { !it.isGroup && it.contact?.id == id }
                    ContactPage(info, core.contactPicture(id), chat?.muted ?: false, groupId?.let { core.group(it) })
                }.getOrNull()
            } ?: return@launch
            if (isFinishing || isDestroyed) return@launch
            val info = page.info
            val decoded = page.picture?.let { withContext(Dispatchers.Default) { SafeBitmap.decodeBytes(it) } }
            name.text = info.name
            findViewById<TextView>(R.id.profile_address).apply {
                text = info.address
                visibility = View.VISIBLE
            }
            showAvatar(info.name, decoded)
            findViewById<TextView>(R.id.profile_hint).apply {
                setText(R.string.profile_photo_hint_view)
                visibility = if (decoded == null) View.GONE else View.VISIBLE
            }
            findViewById<TextView>(R.id.contact_safety_desc).setText(
                if (info.verified) R.string.contact_profile_verified else R.string.contact_profile_unverified,
            )
            val isContact = info.accepted
            findViewById<TextView>(R.id.row_rename).apply {
                setText(if (isContact) R.string.menu_rename else R.string.group_add_to_contacts)
                setOnClickListener {
                    if (isContact) {
                        contactDialogs.rename(id, null, info.name) { loadContact(id) }
                    } else {
                        addToContacts(id, info.name)
                    }
                }
            }
            findViewById<TextView>(R.id.row_mute).setText(if (page.muted) R.string.conversation_unmute else R.string.conversation_mute)
            findViewById<TextView>(R.id.row_block).apply {
                setText(if (info.blocked) R.string.menu_unblock else R.string.menu_block)
                setOnClickListener { if (info.blocked) confirmUnblock(id) else block(id) }
            }
            // Promote and remove, only for the group's admin, about someone in it. A group has
            // one admin, so anyone else in it can be made the admin.
            val inGroup = page.group?.members?.any { it.id == id } == true
            findViewById<View>(R.id.group_card).visibility = if (page.group?.adminIsMe == true && inGroup) View.VISIBLE else View.GONE
            findViewById<View>(R.id.row_group_promote).visibility = View.VISIBLE
        }
    }

    private fun addToContacts(id: Long, displayName: String) {
        withCore({ it.acceptContact(id) }) {
            toast(getString(R.string.toast_added_to_contacts, displayName))
            loadContact(id)
        }
    }

    private fun confirmRemoveFromGroup(groupId: Long, id: Long) {
        niixDialog(this)
            .setTitle(R.string.group_remove)
            .setMessage(getString(R.string.group_remove_confirm, name.text))
            .setPositiveButton(R.string.group_remove) { _, _ ->
                groupAction(closeAfter = true) { it.removeGroupMember(groupId, id) }
            }
            .setNegativeButton(R.string.dialog_cancel, null)
            .showDestructive()
    }

    /**
     * Runs an admin action, then goes back to group info if [closeAfter] (the page is about a
     * membership that's gone), or shows the page again. Says why if it didn't work.
     */
    private fun groupAction(closeAfter: Boolean, action: (uniffi.niix_ffi.Niix) -> Unit) {
        withCore(action) {
            if (closeAfter) finish() else contact?.let { loadContact(it) }
        }
    }

    /**
     * Goes back to the chat when that's where this page was opened from, so it isn't opened twice.
     * Otherwise opens it, in place of this page.
     */
    private fun openChat(id: Long) {
        if (intent.getBooleanExtra(EXTRA_FROM_CHAT, false)) {
            finish()
            return
        }
        withCore({ core -> core.chat(core.conversationWith(id)) }) { chat ->
            startActivity(
                Intent(this@ProfileActivity, ChatActivity::class.java)
                    .putExtra(ChatActivity.EXTRA_ID, chat.conversation)
                    .putExtra(ChatActivity.EXTRA_TITLE, chat.title),
            )
            finish()
        }
    }

    private fun toggleMute(id: Long) {
        withCore({ core ->
            val conversation = core.conversationWith(id)
            val muted = !core.isMuted(conversation)
            core.setMuted(conversation, muted)
            muted
        }) { muted ->
            toast(getString(if (muted) R.string.conversation_muted else R.string.conversation_unmuted))
            loadContact(id)
        }
    }

    private fun block(id: Long) {
        withCore({ it.setBlocked(id, true) }) {
            toast(getString(R.string.toast_blocked))
            loadContact(id)
        }
    }

    private fun confirmUnblock(id: Long) {
        niixDialog(this)
            .setTitle(R.string.blocked_unblock_title)
            .setMessage(R.string.blocked_unblock_body)
            .setPositiveButton(R.string.menu_unblock) { _, _ ->
                withCore({ it.setBlocked(id, false) }) {
                    toast(getString(R.string.toast_unblocked))
                    loadContact(id)
                }
            }
            .setNegativeButton(R.string.dialog_cancel, null)
            .show()
    }

    private fun showAvatar(username: String, photo: Bitmap?) {
        this.photo = photo
        if (photo == null) {
            avatar.text = username.trim().firstOrNull()?.uppercase() ?: "?"
            avatar.setBackgroundResource(R.drawable.avatar_square)
        } else {
            avatar.text = ""
            avatar.background = RoundedBitmapDrawableFactory.create(resources, photo).apply {
                cornerRadius = resources.displayMetrics.density * 24f
            }
        }
    }

    /** A thumbnail of the QR code. Tries again until the code can be read. */
    private fun loadCode() {
        val core = app.niix ?: return
        lifecycleScope.launch {
            while (isActive) {
                val code = withContext(Dispatchers.IO) { runCatching { core.contactCode() }.getOrNull() }
                if (code != null) {
                    withContext(Dispatchers.Default) { QrCodes.encode(code, 512) }?.let {
                        findViewById<ImageView>(R.id.profile_qr).setImageBitmap(it)
                    }
                    findViewById<TextView>(R.id.profile_code_desc).setText(R.string.profile_code_desc)
                    return@launch
                }
                delay(1500)
            }
        }
    }

    private fun changeNameDialog() {
        val field = EditText(this).apply {
            inputType = InputType.TYPE_CLASS_TEXT
            setText(name.text)
            setSelection(text.length)
        }
        val padded = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(48, 24, 48, 8)
            addView(field)
        }
        niixDialog(this)
            .setTitle(R.string.profile_change_name)
            .setMessage(R.string.profile_change_name_body)
            .setView(padded)
            .setPositiveButton(R.string.dialog_ok) { _, _ ->
                val core = app.niix ?: return@setPositiveButton
                val newName = field.text.toString().trim()
                lifecycleScope.launch {
                    val ok = newName.isNotEmpty() &&
                        withContext(Dispatchers.IO) { runCatching { core.setName(newName) }.isSuccess }
                    toast(getString(if (ok) R.string.profile_name_changed else R.string.profile_name_invalid))
                    if (ok) loadProfile()
                }
            }
            .setNegativeButton(R.string.dialog_cancel, null)
            .show()
    }

    private fun onPhotoCropped(path: String) {
        val file = java.io.File(path)
        val core = app.niix ?: run { file.delete(); return }
        lifecycleScope.launch {
            val ok = withContext(Dispatchers.IO) {
                val bytes = runCatching { file.readBytes() }.getOrNull()
                file.delete()
                bytes != null && runCatching { core.setPicture(bytes) }.isSuccess
            }
            toast(if (ok) getString(R.string.toast_profile_updated) else getString(R.string.toast_failed, ""))
            loadProfile()
        }
    }

    private fun removePhoto() {
        niixDialog(this)
            .setMessage(R.string.profile_remove_photo_confirm)
            .setPositiveButton(R.string.profile_remove_photo) { _, _ ->
                withCore({ it.setPicture(null) }) {
                    toast(getString(R.string.toast_profile_updated))
                    loadProfile()
                }
            }
            .setNegativeButton(R.string.dialog_cancel, null)
            .showDestructive()
    }

    companion object {
        /** A contact's id, to show their page instead of your own. */
        const val EXTRA_CONTACT = "contact"

        /** With EXTRA_CONTACT: the group it was opened from, which adds the admin's options. */
        const val EXTRA_GROUP = "group"

        /** With EXTRA_CONTACT: opened from the chat with them, which "Send message" goes back to. */
        const val EXTRA_FROM_CHAT = "from_chat"
    }
}
