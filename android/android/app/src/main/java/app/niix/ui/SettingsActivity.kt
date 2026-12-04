package app.niix.ui

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.text.InputType
import android.view.View
import android.widget.CompoundButton
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.contract.ActivityResultContracts
import androidx.lifecycle.lifecycleScope
import app.niix.BuildConfig
import app.niix.ConnectionService
import app.niix.InactivityCheck
import app.niix.Notifications
import app.niix.R
import app.niix.Updater
import com.google.android.material.appbar.MaterialToolbar
import com.google.android.material.materialswitch.MaterialSwitch
import java.io.File
import java.text.DateFormat
import java.util.Date
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.niix_ffi.ContactInfo
import uniffi.niix_ffi.Niix
import uniffi.niix_ffi.PrefsInfo
import uniffi.niix_ffi.UpdateOffer

class SettingsActivity : SecureActivity() {

    private lateinit var requirePasscodeListener: CompoundButton.OnCheckedChangeListener

    private val exportPicker = registerForActivityResult(ActivityResultContracts.CreateDocument("application/octet-stream")) { uri ->
        uri?.let { promptBackupPassphrase(exporting = true, uri = it) }
    }
    private val importPicker = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        uri?.let { promptBackupPassphrase(exporting = false, uri = it) }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val core = app.niix
        if (core == null) {
            finish()
            return
        }
        setContentView(R.layout.activity_settings)
        // Back goes through the dispatcher like the other screens. With predictive back,
        // onBackPressed() isn't called at all, so the gesture would leave Settings from inside a
        // section.
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() = navigateBack()
        })
        // Same as the system back button: from a section back to the list, from the list out of
        // settings.
        findViewById<MaterialToolbar>(R.id.toolbar).setNavigationOnClickListener { navigateBack() }

        val prefs = runCatching { core.prefs() }.getOrNull()

        coreSwitch(R.id.switch_allowlist, { it.allowlistOnly() }) { c, on -> c.setAllowlistOnly(on) }

        val privacy = findViewById<MaterialSwitch>(R.id.switch_notif_privacy)
        privacy.isChecked = Notifications.privacy(this)
        privacy.setOnCheckedChangeListener { _, checked ->
            Notifications.setPrivacy(this, checked)
            Notifications.updateRunning(this, null)
            runCatching { ConnectionService.start(this) }
        }

        val phoneKeyboard = findViewById<MaterialSwitch>(R.id.switch_phone_keyboard)
        phoneKeyboard.isChecked = NiixKeyboardController.usesPhoneKeyboard(this)
        phoneKeyboard.setOnCheckedChangeListener { _, checked ->
            NiixKeyboardController.setUsesPhoneKeyboard(this, checked)
        }

        val screenshots = findViewById<MaterialSwitch>(R.id.switch_screenshots)
        screenshots.isChecked = prefs?.blockScreenshots != true
        screenshots.setOnCheckedChangeListener { _, checked ->
            updatePrefs({ it.copy(blockScreenshots = !checked) }) { applyScreenshotPolicy() }
        }

        val nostrSwitch = findViewById<MaterialSwitch>(R.id.switch_nostr)
        val nostrRelaysRow = findViewById<LinearLayout>(R.id.row_nostr_relays)
        val nostrOn = runCatching { core.offlineDelivery() }.getOrDefault(true)
        nostrSwitch.isChecked = nostrOn
        nostrRelaysRow.alpha = if (nostrOn) 1f else 0.5f
        nostrSwitch.setOnCheckedChangeListener { _, checked ->
            nostrRelaysRow.alpha = if (checked) 1f else 0.5f
            withCore({ it.setOfflineDelivery(checked) })
        }
        nostrRelaysRow.setOnClickListener { nostrRelaysDialog() }

        coreSwitch(R.id.switch_announce_online, { it.announceOnline() }) { c, on -> c.setAnnounceOnline(on) }
        coreSwitch(R.id.switch_cover_traffic, { it.coverTraffic() }) { c, on -> c.setCoverTraffic(on) }

        val requirePasscode = findViewById<MaterialSwitch>(R.id.switch_require_passcode)
        requirePasscodeListener = CompoundButton.OnCheckedChangeListener { _, checked ->
            if (checked) enablePasscodeDialog(requirePasscode) else confirmDisablePasscode(requirePasscode)
        }
        setSwitchChecked(requirePasscode, core.hasPasscode(), requirePasscodeListener)

        val disconnectLockedSwitch = findViewById<MaterialSwitch>(R.id.switch_disconnect_locked)
        disconnectLockedSwitch.isChecked = prefs?.disconnectWhenLocked == true
        disconnectLockedSwitch.setOnCheckedChangeListener { _, checked ->
            updatePrefs({ it.copy(disconnectWhenLocked = checked) })
        }

        val ringLockedSwitch = findViewById<MaterialSwitch>(R.id.switch_ring_locked)
        ringLockedSwitch.isChecked = prefs?.ringWhenLocked != false
        ringLockedSwitch.setOnCheckedChangeListener { _, checked ->
            updatePrefs({ it.copy(ringWhenLocked = checked) })
        }

        findViewById<LinearLayout>(R.id.row_duress).setOnClickListener { duressDialog() }
        refreshInactivityWipe()
        findViewById<LinearLayout>(R.id.row_inactivity_wipe).setOnClickListener { inactivityWipeDialog() }
        findViewById<LinearLayout>(R.id.row_remote_wipe).setOnClickListener { remoteWipeDialog() }
        findViewById<LinearLayout>(R.id.row_devices).setOnClickListener {
            startActivity(Intent(this, DevicesActivity::class.java))
        }
        findViewById<LinearLayout>(R.id.row_blocked).setOnClickListener {
            startActivity(Intent(this, BlockedActivity::class.java))
        }
        refreshRemoteWipeStatus()
        findViewById<LinearLayout>(R.id.row_wipe_now).setOnClickListener { wipeNowDialog() }
        findViewById<LinearLayout>(R.id.row_export).setOnClickListener { exportPicker.launch(backupFileName()) }
        findViewById<LinearLayout>(R.id.row_import).setOnClickListener { importPicker.launch(arrayOf("*/*")) }

        val updateCheckSwitch = findViewById<MaterialSwitch>(R.id.switch_update_check)
        updateCheckSwitch.isChecked = Updater.enabled(this)
        updateCheckSwitch.setOnCheckedChangeListener { _, checked -> Updater.setEnabled(this, checked) }

        val updateOverTorSwitch = findViewById<MaterialSwitch>(R.id.switch_update_over_tor)
        updateOverTorSwitch.isChecked = prefs?.updateOverTor != false
        updateOverTorSwitch.setOnCheckedChangeListener { _, checked ->
            updatePrefs({ it.copy(updateOverTor = checked) })
        }

        val prereleaseSwitch = findViewById<MaterialSwitch>(R.id.switch_update_prereleases)
        prereleaseSwitch.isChecked = prefs?.prereleases == true
        prereleaseSwitch.setOnCheckedChangeListener { _, checked ->
            updatePrefs({ it.copy(prereleases = checked) })
        }

        findViewById<LinearLayout>(R.id.row_check_update_now).setOnClickListener { checkForUpdateNow() }

        findViewById<LinearLayout>(R.id.row_diagnostics).setOnClickListener { showDiagnostics() }

        wireCategoryMenu()
        setUpThemeOptions()
        // Recreated in a new theme, or brought back after Android ended it: the same section again.
        savedInstanceState?.getInt(STATE_SECTION)
            ?.takeIf { id -> categories.any { it.second == id } }
            ?.let { showSection(it) }

        val wipeNoConfirmSwitch = findViewById<MaterialSwitch>(R.id.switch_wipe_no_confirm)
        wipeNoConfirmSwitch.isChecked = prefs?.wipeWithoutAsking == true
        wipeNoConfirmSwitch.setOnCheckedChangeListener { _, checked ->
            updatePrefs({ it.copy(wipeWithoutAsking = checked) })
        }

        val blurSwitch = findViewById<MaterialSwitch>(R.id.switch_blur_messages)
        blurSwitch.isChecked = prefs?.blurPreviews != false
        blurSwitch.setOnCheckedChangeListener { _, checked ->
            updatePrefs({ it.copy(blurPreviews = checked) })
        }

        findViewById<LinearLayout>(R.id.row_source).setOnClickListener { openInBrowser(R.string.setting_source_full_url) }
        findViewById<LinearLayout>(R.id.row_feedback).setOnClickListener { openInBrowser(R.string.feedback_url) }
        findViewById<LinearLayout>(R.id.row_donate).setOnClickListener {
            val address = getString(R.string.donate_monero_address)
            niixDialog(this)
                .setTitle(R.string.setting_donate)
                .setMessage(getString(R.string.donate_monero_body, address))
                .setPositiveButton(R.string.donate_copy) { _, _ ->
                    // Copy the address instead of opening a monero: link, which would hand it to
                    // whatever random app claims the scheme. Pasting it into their own wallet keeps
                    // that choice with the user.
                    val clip = ClipData.newPlainText("Monero address", address)
                    getSystemService(ClipboardManager::class.java)?.setPrimaryClip(clip)
                    toast(getString(R.string.donate_copied))
                }
                .setNegativeButton(R.string.dialog_ok, null)
                .show()
        }

        findViewById<TextView>(R.id.text_app_version).text =
            getString(
                R.string.setting_app_version,
                BuildConfig.VERSION_NAME,
                BuildConfig.VERSION_CODE,
                signingCertificateSha256(),
            )
    }

    /** A switch for a setting the core keeps on its own, read now and written when flipped. */
    private fun coreSwitch(id: Int, read: (Niix) -> Boolean, write: (Niix, Boolean) -> Unit) {
        val switch = findViewById<MaterialSwitch>(id)
        val listener = CompoundButton.OnCheckedChangeListener { _, checked -> withCore({ write(it, checked) }) }
        val current = runCatching { app.niix?.let(read) }.getOrNull() ?: false
        setSwitchChecked(switch, current, listener)
    }

    /**
     * Changes the settings the core keeps together, from what they are now rather than from when
     * the screen opened, so two changes in a row don't undo each other.
     */
    private fun updatePrefs(change: (PrefsInfo) -> PrefsInfo, done: () -> Unit = {}) {
        withCore({ core -> core.setPrefs(change(core.prefs())) }) { done() }
    }

    private fun signingCertificateSha256(): String = runCatching {
        val flags = android.content.pm.PackageManager.GET_SIGNING_CERTIFICATES
        val first = packageManager.getPackageInfo(packageName, flags).signingInfo?.apkContentsSigners?.firstOrNull()
            ?: return@runCatching null
        java.security.MessageDigest.getInstance("SHA-256")
            .digest(first.toByteArray())
            .joinToString(":") { "%02X".format(it) }
    }.getOrNull() ?: getString(R.string.certificate_unknown)

    /**
     * Category id to the section it shows. One list, so a category can't exist without a section or
     * point at the wrong one.
     */
    private val categories = listOf(
        R.id.cat_privacy to R.id.section_privacy,
        R.id.cat_security to R.id.section_security,
        R.id.cat_backup to R.id.section_backup,
        R.id.cat_updates to R.id.section_updates,
        R.id.cat_about to R.id.section_about,
        R.id.cat_theme to R.id.section_theme,
    )

    /** The section on screen, or null for the list, kept when the screen is recreated. */
    private var openSection: Int? = null

    private fun wireCategoryMenu() {
        // Profile has its own screen, the same one the avatar on the home screen opens.
        findViewById<LinearLayout>(R.id.cat_profile).setOnClickListener {
            startActivity(Intent(this, ProfileActivity::class.java))
        }
        categories.forEach { (catId, sectionId) ->
            findViewById<LinearLayout>(catId).setOnClickListener { showSection(sectionId) }
        }
        // The Play build has no updater (Play doesn't allow apps to update themselves), so
        // Updates isn't offered at all rather than showing controls that could do nothing.
        if (!Updater.available(app.niix)) {
            findViewById<View>(R.id.cat_updates).visibility = View.GONE
            findViewById<View>(R.id.cat_updates_divider).visibility = View.GONE
        }
        showMenu()
    }

    private fun showMenu() {
        openSection = null
        findViewById<LinearLayout>(R.id.settings_menu).visibility = View.VISIBLE
        categories.forEach { (_, sectionId) ->
            findViewById<LinearLayout>(sectionId).visibility = View.GONE
        }
        findViewById<MaterialToolbar>(R.id.toolbar).title = getString(R.string.action_settings)
    }

    private fun showSection(sectionId: Int) {
        openSection = sectionId
        findViewById<LinearLayout>(R.id.settings_menu).visibility = View.GONE
        categories.forEach { (catId, id) ->
            findViewById<LinearLayout>(id).visibility =
                if (id == sectionId) View.VISIBLE else View.GONE
            // Show which section is open.
            if (id == sectionId) {
                findViewById<MaterialToolbar>(R.id.toolbar).title = getString(categoryTitleFor(catId))
            }
        }
    }

    private fun categoryTitleFor(catId: Int): Int = when (catId) {
        R.id.cat_privacy -> R.string.settings_cat_privacy
        R.id.cat_security -> R.string.settings_cat_security
        R.id.cat_backup -> R.string.settings_cat_backup
        R.id.cat_updates -> R.string.settings_cat_updates
        R.id.cat_theme -> R.string.settings_cat_theme
        else -> R.string.settings_cat_about
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        openSection?.let { outState.putInt(STATE_SECTION, it) }
    }

    /**
     * One row per theme: a swatch of its background ringed in its colour, its name, and a mark on
     * the one in use. Choosing one changes the icon straight away and recreates this screen in the
     * new theme; screens behind it follow when they come back. Switching to or from Light changes
     * day and night mode, which recreates every open screen by itself.
     */
    private fun setUpThemeOptions() {
        val list = findViewById<LinearLayout>(R.id.theme_options)
        val current = NiixTheme.current(this)
        val density = resources.displayMetrics.density
        list.removeAllViews()
        NiixTheme.entries.forEachIndexed { index, option ->
            if (index > 0) {
                list.addView(
                    android.view.View(this).apply { setBackgroundColor(themeColor(R.attr.niixDivider)) },
                    LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, density.toInt().coerceAtLeast(1)).also {
                        it.marginStart = (16 * density).toInt()
                    },
                )
            }
            val swatch = android.view.View(this).apply {
                background = android.graphics.drawable.GradientDrawable().apply {
                    shape = android.graphics.drawable.GradientDrawable.OVAL
                    setColor(option.color(this@SettingsActivity, R.attr.niixBg))
                    setStroke((3 * density).toInt(), option.accent(this@SettingsActivity))
                }
            }
            val name = TextView(this).apply {
                setText(option.label)
                setTextAppearance(R.style.SettingsRowTitle)
            }
            val mark = android.widget.RadioButton(this).apply {
                isChecked = option == current
                isClickable = false
                isFocusable = false
                buttonTintList = android.content.res.ColorStateList.valueOf(themeColor(R.attr.niixPrimary))
            }
            val row = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = android.view.Gravity.CENTER_VERTICAL
                val pad = (16 * density).toInt()
                setPadding(pad, pad / 2, pad / 2, pad / 2)
                val ripple = android.util.TypedValue()
                theme.resolveAttribute(android.R.attr.selectableItemBackground, ripple, true)
                setBackgroundResource(ripple.resourceId)
                addView(swatch, LinearLayout.LayoutParams((28 * density).toInt(), (28 * density).toInt()))
                addView(name, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).also {
                    it.marginStart = (16 * density).toInt()
                })
                addView(mark)
                setOnClickListener { chooseTheme(option) }
            }
            list.addView(row)
        }
    }

    private fun chooseTheme(theme: NiixTheme) {
        val previous = NiixTheme.current(this)
        if (theme == previous) return
        NiixTheme.select(this, theme)
        if (theme.isLight == previous.isLight) recreate()
    }

    /**
     * Both back controls come through here so they can't behave differently: section to list, list
     * to out of settings.
     */
    private fun navigateBack() {
        if (findViewById<LinearLayout>(R.id.settings_menu).visibility != View.VISIBLE) {
            showMenu()
        } else {
            finish()
        }
    }

    private fun showDiagnostics() {
        val format = DateFormat.getTimeInstance(DateFormat.MEDIUM)
        val text = runCatching { uniffi.niix_ffi.diagnostics() }.getOrDefault(emptyList())
            .joinToString("\n") { "${format.format(Date(it.at))}  ${it.text}" }
            .ifEmpty { "-" }
        niixDialog(this)
            .setTitle(R.string.setting_diagnostics)
            .setMessage(text)
            .setPositiveButton(R.string.diagnostics_copy) { _, _ ->
                val clipboard = getSystemService(ClipboardManager::class.java)
                // A plain label on purpose: Android 13+ previews copied content, and a descriptive
                // label would announce which app this is.
                clipboard?.setPrimaryClip(ClipData.newPlainText("diagnostics", text))
                toast(getString(R.string.diagnostics_copied))
            }
            .setNegativeButton(R.string.dialog_cancel, null)
            .show()
    }

    private fun setSwitchChecked(switch: MaterialSwitch, checked: Boolean, listener: CompoundButton.OnCheckedChangeListener) {
        switch.setOnCheckedChangeListener(null)
        switch.isChecked = checked
        switch.setOnCheckedChangeListener(listener)
    }

    private fun confirmDisablePasscode(requirePasscode: MaterialSwitch) {
        niixDialog(this)
            .setTitle(R.string.warn_disable_passcode_title)
            .setMessage(R.string.warn_disable_passcode_body)
            .setPositiveButton(R.string.warn_disable_passcode_confirm) { _, _ -> disablePasscodeNow(requirePasscode) }
            .setNegativeButton(R.string.dialog_cancel) { _, _ -> setSwitchChecked(requirePasscode, true, requirePasscodeListener) }
            .setOnCancelListener { setSwitchChecked(requirePasscode, true, requirePasscodeListener) }
            .show()
    }

    private fun disablePasscodeNow(requirePasscode: MaterialSwitch) {
        val core = app.niix ?: return
        lifecycleScope.launch {
            val result = withContext(Dispatchers.Default) { runCatching { core.setPasscode(null) } }
            if (result.isSuccess) {
                toast(getString(R.string.toast_passcode_disabled))
            } else {
                setSwitchChecked(requirePasscode, true, requirePasscodeListener)
                toast(result.exceptionOrNull()?.message ?: getString(R.string.toast_change_failed))
            }
        }
    }

    private fun enablePasscodeDialog(requirePasscode: MaterialSwitch) {
        fun revert() = setSwitchChecked(requirePasscode, false, requirePasscodeListener)
        val field = passwordField()
        niixDialog(this)
            .setTitle(R.string.enable_passcode_title)
            .setMessage(R.string.hint_new_passcode)
            .setView(pad(field))
            .setPositiveButton(R.string.dialog_ok) { _, _ ->
                val code = field.text.toString()
                field.text.clear()
                if (code.length < OnboardingActivity.MIN_PASSCODE_LENGTH) {
                    toast(getString(R.string.lock_too_short, OnboardingActivity.MIN_PASSCODE_LENGTH))
                    revert()
                    return@setPositiveButton
                }
                val core = app.niix ?: return@setPositiveButton
                lifecycleScope.launch {
                    val result = withContext(Dispatchers.Default) { runCatching { core.setPasscode(code) } }
                    if (result.isFailure) {
                        revert()
                        toast(result.exceptionOrNull()?.message ?: getString(R.string.toast_change_failed))
                        return@launch
                    }
                    setSwitchChecked(requirePasscode, true, requirePasscodeListener)
                    toast(getString(R.string.toast_passcode_enabled))
                }
            }
            .setNegativeButton(R.string.dialog_cancel) { _, _ -> revert() }
            .setOnCancelListener { revert() }
            .show()
    }

    private fun refreshRemoteWipeStatus() {
        val status = findViewById<TextView>(R.id.remote_wipe_status)
        withCore({ core -> core.contacts().count { it.mayWipe } }) { nominated ->
            status.text = if (nominated > 0) {
                getString(R.string.setting_remote_wipe_on, nominated)
            } else {
                getString(R.string.setting_remote_wipe_desc)
            }
        }
    }

    /**
     * Remote wipe is on while at least one contact is nominated. "Wipe another device" doesn't
     * depend on it: you shouldn't have to expose your own phone just to be able to wipe another.
     */
    private fun remoteWipeDialog() {
        withCore({ core -> core.contacts() }) { contacts ->
            val nominated = contacts.filter { it.mayWipe }
            val options = if (nominated.isNotEmpty()) {
                arrayOf(
                    getString(R.string.remote_wipe_nominate),
                    getString(R.string.remote_wipe_manage),
                    getString(R.string.remote_wipe_send),
                    getString(R.string.remote_wipe_disable),
                    getString(R.string.remote_wipe_about),
                )
            } else {
                arrayOf(
                    getString(R.string.remote_wipe_nominate),
                    getString(R.string.remote_wipe_send),
                    getString(R.string.remote_wipe_about),
                )
            }
            // No setMessage: AlertDialog shows either a message or a list, and setting both
            // silently drops the list. The explanation goes in as the last item instead.
            niixDialog(this)
                .setTitle(R.string.remote_wipe_title)
                .setItems(options) { _, which ->
                    when (options[which]) {
                        getString(R.string.remote_wipe_nominate) -> nominateDialog(contacts.filter { !it.mayWipe })
                        getString(R.string.remote_wipe_manage) -> manageNominationsDialog(nominated)
                        getString(R.string.remote_wipe_send) -> sendWipeChooseContact(contacts.filter { it.canWipe })
                        getString(R.string.remote_wipe_about) -> niixDialog(this)
                            .setTitle(R.string.remote_wipe_title)
                            .setMessage(R.string.remote_wipe_explain)
                            .setPositiveButton(R.string.dialog_ok, null)
                            .show()
                        getString(R.string.remote_wipe_disable) -> withCore({ core ->
                            nominated.forEach { core.setMayWipe(it.id, false) }
                        }) {
                            toast(getString(R.string.remote_wipe_revoked))
                            refreshRemoteWipeStatus()
                        }
                    }
                }
                .setNegativeButton(R.string.dialog_cancel, null)
                .show()
        }
    }

    private fun sendWipeChooseContact(allowed: List<ContactInfo>) {
        if (allowed.isEmpty()) {
            niixDialog(this)
                .setTitle(R.string.remote_wipe_send)
                .setMessage(R.string.remote_wipe_nobody_nominated_you)
                .setPositiveButton(R.string.dialog_ok, null)
                .show()
            return
        }
        niixDialog(this)
            .setTitle(R.string.remote_wipe_send)
            .setItems(allowed.map { it.name }.toTypedArray()) { _, which -> confirmSendWipe(allowed[which]) }
            .setNegativeButton(R.string.dialog_cancel, null)
            .show()
    }

    private fun confirmSendWipe(contact: ContactInfo) {
        niixDialog(this)
            .setTitle(R.string.remote_wipe_send)
            .setMessage(getString(R.string.remote_wipe_send_body, contact.name))
            .setPositiveButton(R.string.remote_wipe_send_confirm) { _, _ ->
                // "Sent", not "wiped": nothing comes back, so anything stronger would be a guess.
                withCore({ it.wipeContact(contact.id) }) { toast(getString(R.string.remote_wipe_sent)) }
            }
            .setNegativeButton(R.string.dialog_cancel, null)
            .showDestructive()
    }

    private fun nominateDialog(candidates: List<ContactInfo>) {
        if (candidates.isEmpty()) {
            toast(getString(R.string.remote_wipe_none_nominated))
            return
        }
        val labels = candidates.map { "${it.name} (${it.address.take(8)}…)" }
        niixDialog(this)
            .setTitle(R.string.remote_wipe_nominate)
            .setItems(labels.toTypedArray()) { _, which ->
                // They are told straight away; until they know, they can't act on it.
                withCore({ it.setMayWipe(candidates[which].id, true) }) {
                    refreshRemoteWipeStatus()
                    toast(getString(R.string.remote_wipe_nominated_toast))
                }
            }
            .setNegativeButton(R.string.dialog_cancel, null)
            .show()
    }

    /**
     * Revoking is what you need most here (a nominated contact's phone might be compromised), so
     * it's one tap away on the same screen.
     */
    private fun manageNominationsDialog(nominated: List<ContactInfo>) {
        if (nominated.isEmpty()) {
            toast(getString(R.string.remote_wipe_none_nominated))
            return
        }
        val labels = nominated.map { getString(R.string.remote_wipe_revoke, it.name) }
        niixDialog(this)
            .setTitle(R.string.remote_wipe_manage)
            .setItems(labels.toTypedArray()) { _, which ->
                // They hear about it too, or their app keeps offering a wipe this device won't accept.
                withCore({ it.setMayWipe(nominated[which].id, false) }) {
                    refreshRemoteWipeStatus()
                    toast(getString(R.string.remote_wipe_revoked))
                }
            }
            .setNegativeButton(R.string.dialog_cancel, null)
            .show()
    }

    private fun wipeNowDialog() {
        niixDialog(this)
            .setTitle(R.string.wipe_now_title)
            .setMessage(R.string.wipe_now_body)
            .setPositiveButton(R.string.wipe_now_confirm) { _, _ ->
                val core = app.niix ?: return@setPositiveButton
                lifecycleScope.launch {
                    withContext(Dispatchers.IO) {
                        runCatching { core.wipeEverywhere() }.onFailure { runCatching { core.wipe() } }
                    }
                    toast(getString(R.string.wipe_now_done))
                    wiped(this@SettingsActivity)
                }
            }
            .setNegativeButton(R.string.dialog_cancel, null)
            .showDestructive()
    }

    private fun nostrRelaysDialog() {
        withCore({ it.relays() }) { current ->
            val field = EditText(this).apply {
                inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE or
                    InputType.TYPE_TEXT_VARIATION_URI or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
                minLines = 3
                hint = getString(R.string.nostr_relays_hint)
                setText(current.joinToString("\n"))
            }
            niixDialog(this)
                .setTitle(R.string.setting_nostr_relays)
                .setMessage(R.string.nostr_relays_explanation)
                .setView(pad(field))
                .setPositiveButton(R.string.dialog_ok) { _, _ ->
                    val lines = field.text.toString().split('\n', ',', ' ').map { it.trim() }.filter { it.isNotEmpty() }
                    // None means the defaults: an empty list would leave nowhere to be reached.
                    withCore({ core -> core.setRelays(lines); core.relays() }) { saved ->
                        toast(
                            if (saved.isEmpty()) getString(R.string.toast_nostr_relays_none)
                            else getString(R.string.toast_nostr_relays_saved, saved.size),
                        )
                    }
                }
                .setNeutralButton(R.string.nostr_relays_reset) { _, _ ->
                    withCore({ core -> core.setRelays(emptyList()); core.relays() }) { saved ->
                        toast(getString(R.string.toast_nostr_relays_saved, saved.size))
                    }
                }
                .setNegativeButton(R.string.dialog_cancel, null)
                .show()
        }
    }

    /** The duress passcode: needs a passcode of its own to differ from, which it must. */
    private fun duressDialog() {
        val core = app.niix ?: return
        if (!core.hasPasscode()) {
            toast(getString(R.string.duress_needs_passcode))
            return
        }
        val field = passwordField()
        niixDialog(this)
            .setTitle(R.string.setting_set_duress)
            .setMessage(R.string.duress_explanation)
            .setView(pad(field))
            .setPositiveButton(R.string.dialog_ok) { _, _ ->
                val code = field.text.toString()
                field.text.clear()
                if (code.length < OnboardingActivity.MIN_PASSCODE_LENGTH) {
                    toast(getString(R.string.lock_too_short, OnboardingActivity.MIN_PASSCODE_LENGTH))
                    return@setPositiveButton
                }
                lifecycleScope.launch {
                    val result = withContext(Dispatchers.Default) {
                        runCatching {
                            val name = core.name().ifBlank { getString(R.string.default_username) }
                            core.setDuress(code, name)
                        }
                    }
                    toast(
                        if (result.isSuccess) getString(R.string.toast_duress_set)
                        else getString(R.string.toast_failed, result.exceptionOrNull()?.message.orEmpty()),
                    )
                }
            }
            .setNegativeButton(R.string.dialog_cancel, null)
            .show()
    }

    private fun checkForUpdateNow() {
        if (!Updater.enabled(this)) {
            toast(getString(R.string.update_disabled_first))
            return
        }
        val core = app.niix ?: return
        // Updates go over Tor unless that's been turned off, so Tor has to be up first.
        val overTor = runCatching { core.prefs().updateOverTor }.getOrDefault(true)
        if (overTor && runCatching { core.torProgress()?.ready }.getOrNull() != true) {
            toast(getString(R.string.update_not_connected))
            return
        }
        val progress = niixDialog(this)
            .setMessage(R.string.update_checking)
            .setCancelable(false)
            .show()
        lifecycleScope.launch {
            val result = withContext(Dispatchers.IO) { runCatching { Updater.check(core) } }
            progress.dismiss()
            Updater.scheduleNext(this@SettingsActivity, worked = result.isSuccess)
            result.fold(
                onSuccess = { offer ->
                    if (offer == null) toast(getString(R.string.update_up_to_date)) else showUpdateAvailableDialog(offer)
                },
                onFailure = { toast(getString(R.string.toast_failed, it.message ?: getString(R.string.error_unknown))) },
            )
        }
    }

    private fun showUpdateAvailableDialog(offer: UpdateOffer) {
        niixDialog(this)
            .setTitle(getString(R.string.update_available_title, Updater.displayVersion(this, offer)))
            .setMessage(offer.notes.ifBlank { getString(R.string.update_no_changelog) })
            .setPositiveButton(R.string.update_install) { _, _ -> downloadAndOfferInstall(offer) }
            .setNegativeButton(R.string.dialog_cancel, null)
            .show()
    }

    private fun downloadAndOfferInstall(offer: UpdateOffer) {
        UpdateDownloadDialog.start(this, offer) { apkFile ->
            niixDialog(this)
                .setTitle(getString(R.string.update_available_title, Updater.displayVersion(this, offer)))
                .setMessage(getString(R.string.update_verified_prompt, Updater.displayVersion(this, offer)))
                .setPositiveButton(R.string.update_install) { _, _ ->
                    lifecycleScope.launch {
                        val problem = withContext(Dispatchers.IO) { Updater.install(applicationContext, apkFile) }
                        problem?.let { toast(it) }
                    }
                }
                .setNegativeButton(R.string.dialog_cancel) { _, _ -> apkFile.delete() }
                .show()
        }
    }

    private fun backupFileName(): String {
        val stamp = java.text.SimpleDateFormat("yyyyMMdd-HHmmss", java.util.Locale.US).format(java.util.Date())
        return "niix-backup-$stamp.niix"
    }

    private fun displayNameOf(uri: android.net.Uri): String {
        runCatching {
            contentResolver.query(uri, arrayOf(android.provider.OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
                if (cursor.moveToFirst()) {
                    val idx = cursor.getColumnIndex(android.provider.OpenableColumns.DISPLAY_NAME)
                    if (idx >= 0) return cursor.getString(idx) ?: uri.toString()
                }
            }
        }
        return uri.toString()
    }

    /**
     * A backup holds the identity keys and every message, and once it leaves the phone nothing but
     * this passphrase protects it; there's no hardware secret to lean on. So it's free text with a
     * real minimum, not a PIN, and it's typed twice on export, where a typo would make the backup
     * useless. Importing replaces the account here, so it asks for the passcode the restored
     * account opens with when this one has one.
     */
    private fun promptBackupPassphrase(exporting: Boolean, uri: Uri) {
        fun passphraseField(hint: Int) = EditText(this).apply {
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
            setHint(hint)
        }
        val needsPasscode = !exporting && app.niix?.hasPasscode() == true
        val field = passphraseField(R.string.backup_passphrase_hint)
        val confirm = passphraseField(R.string.backup_passphrase_confirm)
        val passcode = passwordField().apply { setHint(R.string.hint_new_passcode) }
        val fields = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(48, 24, 48, 8)
            addView(field)
            if (exporting) addView(confirm)
            if (needsPasscode) addView(passcode)
        }
        niixDialog(this)
            .setTitle(if (exporting) R.string.setting_export else R.string.setting_import)
            .setMessage(getString(R.string.backup_path_hint, displayNameOf(uri)))
            .setView(fields)
            .setPositiveButton(R.string.dialog_ok) { _, _ ->
                if (exporting && field.text.length < MIN_BACKUP_PASSPHRASE) {
                    toast(getString(R.string.lock_too_short, MIN_BACKUP_PASSPHRASE))
                    return@setPositiveButton
                }
                if (exporting && field.text.toString() != confirm.text.toString()) {
                    toast(getString(R.string.backup_passphrase_mismatch))
                    return@setPositiveButton
                }
                val code = passcode.text.toString().takeIf { needsPasscode }
                if (code != null && code.length < OnboardingActivity.MIN_PASSCODE_LENGTH) {
                    toast(getString(R.string.lock_too_short, OnboardingActivity.MIN_PASSCODE_LENGTH))
                    return@setPositiveButton
                }
                val phrase = field.text.toString()
                field.text.clear()
                confirm.text.clear()
                passcode.text.clear()
                val core = app.niix ?: return@setPositiveButton
                lifecycleScope.launch {
                    val result = withContext(Dispatchers.IO) {
                        runCatching { if (exporting) exportToUri(core, phrase, uri) else importFromUri(core, phrase, uri, code) }
                    }
                    toast(
                        when {
                            result.isFailure -> getString(R.string.toast_failed, result.exceptionOrNull()?.message ?: "")
                            exporting -> getString(R.string.toast_exported)
                            else -> getString(R.string.toast_imported)
                        },
                    )
                    if (!exporting && result.isSuccess) {
                        // Everything on screen belonged to the account that was replaced.
                        startActivity(
                            Intent(this@SettingsActivity, HomeActivity::class.java)
                                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK),
                        )
                    }
                }
            }
            .setNegativeButton(R.string.dialog_cancel, null)
            .show()
    }

    private fun exportToUri(core: Niix, passphrase: String, uri: Uri) {
        val temp = File(cacheDir, "export-${System.nanoTime()}.niix")
        try {
            core.backup(passphrase, temp.absolutePath)
            val out = contentResolver.openOutputStream(uri) ?: throw java.io.IOException(getString(R.string.toast_failed, ""))
            out.use { temp.inputStream().use { input -> input.copyTo(it) } }
        } finally {
            temp.delete()
        }
    }

    private fun importFromUri(core: Niix, passphrase: String, uri: Uri, passcode: String?) {
        val temp = File(cacheDir, "import-${System.nanoTime()}.niix")
        try {
            val input = contentResolver.openInputStream(uri) ?: throw java.io.IOException(getString(R.string.toast_failed, ""))
            input.use { temp.outputStream().use { out -> it.copyTo(out) } }
            core.replaceFromBackup(passphrase, temp.absolutePath, passcode)
        } finally {
            temp.delete()
        }
    }

    private fun refreshInactivityWipe() {
        val hours = runCatching { app.niix?.prefs()?.wipeAfterHours?.toInt() }.getOrNull() ?: 0
        findViewById<TextView>(R.id.text_inactivity_wipe).text =
            if (hours == 0) getString(R.string.inactivity_wipe_off) else getString(R.string.inactivity_wipe_after, wipeDuration(hours))
    }

    /** "6 hours" under a day, "3 days" from a day up. */
    private fun wipeDuration(hours: Int): String =
        if (hours < 24) {
            resources.getQuantityString(R.plurals.duration_hours, hours, hours)
        } else {
            resources.getQuantityString(R.plurals.duration_days, hours / 24, hours / 24)
        }

    /**
     * A slider from off through 3 hours to 7 days, in steps that get longer as it goes: hours
     * matter at the short end and nobody needs 101 hours. Saved only on Save. A longer setting
     * from 1.0.1 (14 or 30 days) still shows as itself and stays until the slider is moved.
     */
    private fun inactivityWipeDialog() {
        val current = runCatching { app.niix?.prefs()?.wipeAfterHours?.toInt() }.getOrNull() ?: 0
        val density = resources.displayMetrics.density
        val pad = (20 * density).toInt()
        fun label(hours: Int) = if (hours == 0) getString(R.string.timer_off) else wipeDuration(hours)

        val chosen = TextView(this).apply {
            text = label(current)
            setTextAppearance(R.style.SettingsRowTitle)
            setTextColor(themeColor(R.attr.niixPrimary))
            textSize = 20f
            setPadding(pad, pad / 2, pad, 0)
        }
        var picked = current
        val slider = com.google.android.material.slider.Slider(this).apply {
            valueFrom = 0f
            valueTo = (WIPE_STOPS_HOURS.size - 1).toFloat()
            stepSize = 1f
            value = WIPE_STOPS_HOURS.indices.minBy { kotlin.math.abs(WIPE_STOPS_HOURS[it] - current) }.toFloat()
            setLabelFormatter { label(WIPE_STOPS_HOURS[it.toInt()]) }
            addOnChangeListener { _, value, fromUser ->
                if (!fromUser) return@addOnChangeListener
                picked = WIPE_STOPS_HOURS[value.toInt()]
                chosen.text = label(picked)
            }
        }
        val note = TextView(this).apply {
            setText(R.string.inactivity_wipe_note)
            textSize = 13f
            setTextColor(themeColor(R.attr.niixOnSurfaceMuted))
            setPadding(pad, pad / 2, pad, pad / 2)
        }
        val column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            addView(chosen)
            addView(slider, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).also {
                it.marginStart = pad / 2
                it.marginEnd = pad / 2
            })
            addView(note)
        }
        niixDialog(this)
            .setTitle(R.string.setting_inactivity_wipe)
            .setView(column)
            .setPositiveButton(R.string.dialog_save) { _, _ ->
                if (picked == current) return@setPositiveButton
                updatePrefs({ it.copy(wipeAfterHours = picked.toUInt()) }) {
                    InactivityCheck.schedule(this)
                    refreshInactivityWipe()
                }
            }
            .setNegativeButton(R.string.dialog_cancel, null)
            .show()
    }

    private fun passwordField(): EditText = EditText(this).apply {
        inputType = InputType.TYPE_CLASS_NUMBER or InputType.TYPE_NUMBER_VARIATION_PASSWORD
    }

    private fun pad(view: EditText) = android.widget.LinearLayout(this).apply {
        orientation = android.widget.LinearLayout.VERTICAL
        setPadding(48, 24, 48, 8)
        addView(view)
    }

    /**
     * Opens a link in the browser. An embedded webview would be an odd thing for a messenger that
     * avoids servers.
     */
    private fun openInBrowser(url: Int) {
        runCatching { startActivity(Intent(Intent.ACTION_VIEW, android.net.Uri.parse(getString(url)))) }
            .onFailure { toast(getString(R.string.setting_source_no_browser)) }
    }

    private companion object {
        const val MIN_BACKUP_PASSPHRASE = 12
        const val STATE_SECTION = "open_section"

        /** The slider's stops for the inactivity wipe: off, then 3 hours up to 7 days. */
        val WIPE_STOPS_HOURS = intArrayOf(0, 3, 6, 12, 24, 48, 72, 96, 120, 144, 168)
    }
}
