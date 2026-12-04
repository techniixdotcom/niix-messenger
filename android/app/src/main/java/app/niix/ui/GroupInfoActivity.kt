package app.niix.ui

import android.content.Intent
import android.os.Bundle
import android.util.TypedValue
import android.view.View
import android.widget.ImageButton
import android.widget.LinearLayout
import android.widget.TextView
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import androidx.core.graphics.drawable.RoundedBitmapDrawableFactory
import androidx.lifecycle.lifecycleScope
import app.niix.R
import com.google.android.material.appbar.MaterialToolbar
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.niix_ffi.GroupInfo

class GroupInfoActivity : SecureActivity() {

    private var conversationId: Long = -1
    private var amAdmin = false
    private var leaving = false
    private var hasGroupPhoto = false

    private val pickGroupPhoto = registerForActivityResult(ActivityResultContracts.GetContent()) { uri ->
        uri?.let {
            groupCropLauncher.launch(Intent(this, CropActivity::class.java).putExtra(CropActivity.EXTRA_SOURCE_URI, it.toString()))
        }
    }
    private val groupCropLauncher = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
        if (result.resultCode == RESULT_OK) {
            result.data?.getStringExtra(CropActivity.EXTRA_RESULT_PATH)?.let { onGroupPhotoCropped(it) }
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        conversationId = intent.getLongExtra(EXTRA_ID, -1)
        if (conversationId < 0 || app.niix == null) {
            finish()
            return
        }
        setContentView(R.layout.activity_group_info)
        findViewById<MaterialToolbar>(R.id.toolbar).setNavigationOnClickListener { finish() }
        findViewById<ImageButton>(R.id.btn_add_member).setOnClickListener { showAddMembers() }
        findViewById<LinearLayout>(R.id.row_leave_group).setOnClickListener { confirmLeaveGroup() }
        findViewById<TextView>(R.id.group_avatar).apply {
            setOnClickListener { onGroupAvatarTapped() }
            setOnLongClickListener { onGroupAvatarLongPressed(); true }
        }
    }

    override fun onResume() {
        super.onResume()
        if (!isFinishing && app.isOpen()) load()
    }

    private fun load() {
        withCore({ it.group(conversationId) to it.name() }) { (group, me) ->
            amAdmin = group.adminIsMe
            findViewById<ImageButton>(R.id.btn_add_member).visibility = if (amAdmin) View.VISIBLE else View.GONE
            findViewById<TextView>(R.id.group_title_text).text = group.title
            loadGroupAvatar()
            render(group, me)
        }
    }

    private fun render(group: GroupInfo, me: String) {
        val list = findViewById<LinearLayout>(R.id.member_list)
        list.removeAllViews()
        if (!group.left) list.addView(memberRow(null, me, group.adminIsMe))
        group.members.sortedBy { it.name.lowercase() }.forEach { member ->
            list.addView(memberRow(member.id, member.name, member.id == group.admin))
        }
    }

    private fun loadGroupAvatar() {
        val avatar = findViewById<TextView>(R.id.group_avatar)
        val core = app.niix ?: return
        lifecycleScope.launch {
            val bytes = withContext(Dispatchers.IO) { runCatching { core.groupPicture(conversationId) }.getOrNull() }
            hasGroupPhoto = bytes != null
            if (bytes == null) {
                avatar.text = findViewById<TextView>(R.id.group_title_text).text.firstOrNull()?.uppercase() ?: "?"
                avatar.background = ContextCompat.getDrawable(this@GroupInfoActivity, R.drawable.avatar_square)
                return@launch
            }
            val bmp = withContext(Dispatchers.Default) { SafeBitmap.decodeBytes(bytes) } ?: return@launch
            val drawable = RoundedBitmapDrawableFactory.create(resources, bmp)
            drawable.cornerRadius = resources.displayMetrics.density * 10f
            avatar.text = ""
            avatar.background = drawable
        }
    }

    private fun onGroupAvatarTapped() {
        if (!amAdmin) {
            toast(getString(R.string.group_photo_admin_only))
            return
        }
        pickGroupPhoto.launch("image/*")
    }

    private fun onGroupAvatarLongPressed() {
        if (!amAdmin || !hasGroupPhoto) return
        niixDialog(this)
            .setTitle(R.string.group_photo_remove)
            .setMessage(R.string.group_photo_remove_confirm)
            .setPositiveButton(R.string.dialog_ok) { _, _ -> setGroupPhoto(null) }
            .setNegativeButton(R.string.dialog_cancel, null)
            .show()
    }

    private fun onGroupPhotoCropped(path: String) {
        val file = java.io.File(path)
        lifecycleScope.launch {
            val bytes = withContext(Dispatchers.IO) {
                val b = runCatching { file.readBytes() }.getOrNull()
                file.delete()
                b
            }
            if (bytes == null) {
                toast(getString(R.string.toast_failed, ""))
                return@launch
            }
            setGroupPhoto(bytes)
        }
    }

    private fun setGroupPhoto(bytes: ByteArray?) {
        withCore({ it.setGroupPicture(conversationId, bytes) }) {
            toast(getString(R.string.toast_profile_updated))
            loadGroupAvatar()
        }
    }

    /**
     * A tap opens the member's profile page, which has the admin options when there are any.
     * [contact] is null for this device's own row.
     */
    private fun memberRow(contact: Long?, name: String, admin: Boolean): TextView {
        val label = if (admin) getString(R.string.group_member_admin, name) else name
        return TextView(this).apply {
            text = label
            setTextColor(themeColor(if (admin) R.attr.niixPrimary else R.attr.niixOnSurface))
            textSize = 16f
            setPadding(24, 32, 24, 32)
            val ripple = TypedValue()
            theme.resolveAttribute(android.R.attr.selectableItemBackground, ripple, true)
            setBackgroundResource(ripple.resourceId)
            setOnClickListener {
                val page = Intent(this@GroupInfoActivity, ProfileActivity::class.java)
                if (contact != null) {
                    page.putExtra(ProfileActivity.EXTRA_CONTACT, contact).putExtra(ProfileActivity.EXTRA_GROUP, conversationId)
                }
                startActivity(page)
            }
        }
    }

    private fun showAddMembers() {
        withCore({ core ->
            val existing = core.group(conversationId).members.map { it.id }.toSet()
            core.contacts().filter { it.id !in existing }
        }) { candidates ->
            if (candidates.isEmpty()) {
                toast(getString(R.string.group_no_candidates))
                return@withCore
            }
            val labels = candidates.map { it.name }.toTypedArray()
            val checked = BooleanArray(candidates.size)
            niixDialog(this)
                .setTitle(R.string.group_add_members)
                .setMultiChoiceItems(labels, checked) { _, which, isChecked -> checked[which] = isChecked }
                .setPositiveButton(R.string.dialog_ok) { _, _ ->
                    val selected = candidates.filterIndexed { i, _ -> checked[i] }.map { it.id }
                    if (selected.isNotEmpty()) withCore({ it.addGroupMembers(conversationId, selected) }) { load() }
                }
                .setNegativeButton(R.string.dialog_cancel, null)
                .show()
        }
    }

    private fun confirmLeaveGroup() {
        niixDialog(this)
            .setTitle(R.string.leave_group_title)
            .setMessage(R.string.leave_group_message)
            .setPositiveButton(R.string.leave_group_confirm) { _, _ -> leaveGroupNow() }
            .setNegativeButton(R.string.dialog_cancel, null)
            .show()
    }

    private fun leaveGroupNow() {
        if (leaving) return
        leaving = true
        val core = app.niix ?: return
        lifecycleScope.launch {
            val result = withContext(Dispatchers.IO) { runCatching { core.leaveGroup(conversationId) } }
            if (result.isSuccess) {
                toast(getString(R.string.toast_left_group))
                startActivity(
                    Intent(this@GroupInfoActivity, HomeActivity::class.java)
                        .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP),
                )
                finish()
            } else {
                leaving = false
                toast(getString(R.string.toast_failed, result.exceptionOrNull()?.message.orEmpty()))
            }
        }
    }

    companion object {
        const val EXTRA_ID = "id"
    }
}
