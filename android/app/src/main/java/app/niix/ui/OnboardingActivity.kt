package app.niix.ui

import android.content.Intent
import android.os.Bundle
import androidx.appcompat.app.AppCompatActivity
import androidx.lifecycle.lifecycleScope
import app.niix.ConnectionService
import app.niix.R
import app.niix.niixApp
import com.google.android.material.button.MaterialButton
import com.google.android.material.textfield.TextInputEditText
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.niix_ffi.Stage

class OnboardingActivity : AppCompatActivity() {
    private lateinit var console: ConsoleLog
    private lateinit var create: MaterialButton
    private lateinit var link: MaterialButton
    private lateinit var fields: List<TextInputEditText>
    private var keyboard: NiixKeyboardController? = null

    // ---- Lifecycle ----
    override fun onCreate(savedInstanceState: Bundle?) {
        useNiixTheme()
        super.onCreate(savedInstanceState)
        val core = niixApp.niix
        if (core != null && runCatching { core.stage() }.getOrNull() != Stage.NEW) {
            startActivity(Intent(this, PasscodeActivity::class.java))
            finish()
            return
        }
        setContentView(R.layout.activity_onboarding)
        console = ConsoleLog(findViewById(R.id.onboard_console))
        create = findViewById(R.id.onboard_create)
        fields = listOf(R.id.onboard_username, R.id.onboard_passcode, R.id.onboard_confirm, R.id.onboard_duress).map { findViewById(it) }
        link = findViewById(R.id.onboard_link)
        keyboard = NiixKeyboardController(this, findViewById(R.id.keyboard_panel)).apply {
            fields.forEachIndexed { index, field -> attach(field, digits = index > 0) }
        }
        create.setOnClickListener { submit(linking = false) }
        link.setOnClickListener { submit(linking = true) }
        if (core == null) {
            console.step(getString(R.string.step_setup_device))
            console.fail(niixApp.startProblem ?: getString(R.string.console_failed))
            setBusy(true)
        }
    }

    override fun onResume() {
        super.onResume()
        applyScreenshotPolicy()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) keyboard?.reassertOnWindowFocus()
    }

    private fun submit(linking: Boolean) {
        currentFocus?.clearFocus()
        val (usernameField, passcodeField, confirmField, duressField) = fields
        val username = usernameField.text?.toString()?.trim().orEmpty()
        val passcode = passcodeField.text?.toString().orEmpty()
        val confirm = confirmField.text?.toString().orEmpty()
        val duress = duressField.text?.toString().orEmpty()

        if (passcode.isNotEmpty() && passcode.length < MIN_PASSCODE_LENGTH) {
            toast(getString(R.string.lock_too_short, MIN_PASSCODE_LENGTH)); return
        }
        if (passcode != confirm) {
            toast(getString(R.string.lock_mismatch)); return
        }
        if (duress.isNotEmpty() && passcode.isEmpty()) {
            toast(getString(R.string.duress_needs_passcode)); return
        }
        if (duress.isNotEmpty() && (duress.length < MIN_PASSCODE_LENGTH || duress == passcode)) {
            toast(getString(R.string.duress_invalid)); return
        }

        setBusy(true)
        console.clear()
        lifecycleScope.launch {
            if (createAccount(username, passcode, duress, linking)) {
                ConnectionService.start(this@OnboardingActivity)
                val next = if (linking) LinkDeviceActivity::class.java else HomeActivity::class.java
                startActivity(Intent(this@OnboardingActivity, next))
                finish()
            } else {
                toast(getString(R.string.onboarding_failed))
                setBusy(false)
            }
        }
    }

    private suspend fun createAccount(username: String, passcode: String, duress: String, linking: Boolean): Boolean {
        val core = niixApp.niix ?: return false
        val name = username.ifEmpty { getString(R.string.default_username) }
        val code = passcode.ifEmpty { null }
        val created = step(if (passcode.isEmpty()) R.string.step_setup_device else R.string.step_setup_passcode) {
            if (linking) core.createLinked(code) else core.create(name, code)
        }
        if (!created) return false
        if (duress.isNotEmpty()) {
            val stored = step(R.string.step_duress) { core.setDuress(duress, name) }
            if (!stored) {
                withContext(Dispatchers.Default) { runCatching { core.wipe() } }
                return false
            }
        }
        niixApp.lock.reset()
        console.step(getString(R.string.step_ready))
        console.ok()
        return true
    }

    private suspend fun step(label: Int, work: () -> Unit): Boolean {
        console.step(getString(label))
        val problem = withContext(Dispatchers.Default) { runCatching(work).exceptionOrNull() }
        if (problem == null) console.ok() else console.fail(problem.message ?: getString(R.string.console_failed))
        return problem == null
    }

    private fun setBusy(busy: Boolean) {
        create.isEnabled = !busy
        link.isEnabled = !busy
        create.setText(if (busy) R.string.onboarding_creating else R.string.onboarding_create)
        fields.forEach { it.isEnabled = !busy }
    }

    // ---- Constants ----
    companion object {
        const val MIN_PASSCODE_LENGTH = 8
    }
}
