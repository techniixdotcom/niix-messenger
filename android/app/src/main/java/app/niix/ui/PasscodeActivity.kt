package app.niix.ui

import android.content.Intent
import android.os.Bundle
import android.widget.Button
import android.widget.GridLayout
import android.widget.TextView
import android.widget.Toast
import androidx.appcompat.app.AppCompatActivity
import androidx.lifecycle.lifecycleScope
import app.niix.ConnectionService
import app.niix.R
import app.niix.TempFiles
import app.niix.niixApp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.niix_ffi.NiixException
import uniffi.niix_ffi.Stage

class PasscodeActivity : AppCompatActivity() {

    private val entered = StringBuilder()
    private lateinit var display: TextView
    private lateinit var console: ConsoleLog
    private lateinit var keys: List<Button>

    // One attempt at a time. Each costs a 64 MB Argon2 run, and a second tap while the first is
    // still working would double the memory and race it for the database.
    private var unlocking = false

    override fun onCreate(savedInstanceState: Bundle?) {
        useNiixTheme()
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_passcode)
        // The passcode screen is exactly what shouldn't be capturable.
        applyScreenshotPolicy()
        display = findViewById(R.id.passcode_display)
        console = ConsoleLog(findViewById(R.id.passcode_console))

        val grid = findViewById<GridLayout>(R.id.passcode_grid)
        keys = (0 until grid.childCount).mapNotNull { grid.getChildAt(it) as? Button }
        keys.filter { it.id != R.id.passcode_unlock }.forEach { key -> key.setOnClickListener { onKey(key.text.toString()) } }
        findViewById<Button>(R.id.passcode_unlock).setOnClickListener { submit() }
    }

    override fun onResume() {
        super.onResume()
        applyScreenshotPolicy()
        // Coming back while an attempt is still running (the screen went off, say). Locking now
        // would close the database under it.
        if (unlocking) return
        TempFiles.purge(this)
        val app = niixApp
        val core = app.niix
        if (core == null) {
            setUnlocking(true)
            console.clear()
            console.step(getString(R.string.step_open))
            console.fail(app.startProblem ?: getString(R.string.console_failed))
            return
        }

        when (runCatching { core.stage() }.getOrDefault(Stage.LOCKED_WITH_PASSCODE)) {
            // No account yet, or the inactivity wipe erased it when the core started.
            Stage.NEW -> {
                startActivity(Intent(this, OnboardingActivity::class.java))
                finish()
            }
            Stage.OPEN -> {
                if (!core.hasPasscode()) {
                    app.lock.reset()
                    goHome()
                } else {
                    // Anyone arriving here with the app open is asked again: the lock screen
                    // always locks.
                    app.lockNow()
                    showPad()
                }
            }
            Stage.LOCKED_WITHOUT_PASSCODE -> {
                setUnlocking(true)
                console.clear()
                console.step(getString(R.string.step_open))
                lifecycleScope.launch {
                    val problem = withContext(Dispatchers.Default) { runCatching { core.unlock(null) }.exceptionOrNull() }
                    setUnlocking(false)
                    if (problem == null) {
                        console.ok()
                        opened()
                    } else {
                        console.fail(problem.message ?: getString(R.string.console_failed))
                    }
                }
            }
            Stage.LOCKED_WITH_PASSCODE -> showPad()
        }
    }

    private fun showPad() {
        entered.clear()
        console.clear()
        render()
    }

    private fun onKey(key: String) {
        if (unlocking) return
        console.clear()
        if (key == "⌫") {
            if (entered.isNotEmpty()) entered.deleteCharAt(entered.length - 1)
        } else {
            entered.append(key)
        }
        render()
    }

    private fun render() {
        display.text = if (entered.isEmpty()) getString(R.string.passcode_placeholder) else "•".repeat(entered.length)
    }

    private fun setUnlocking(value: Boolean) {
        unlocking = value
        keys.forEach { it.isEnabled = !value }
        render()
    }

    private fun submit() {
        if (unlocking) return
        val core = niixApp.niix ?: return
        val raw = entered.toString()
        if (raw.length < MIN_UNLOCK_LENGTH) {
            Toast.makeText(this, getString(R.string.passcode_too_short), Toast.LENGTH_SHORT).show()
            return
        }
        setUnlocking(true)
        console.clear()
        console.step(getString(R.string.step_unlock))
        lifecycleScope.launch {
            val problem = withContext(Dispatchers.Default) { runCatching { core.unlock(raw) }.exceptionOrNull() }
            entered.clear()
            if (problem == null) {
                setUnlocking(false)
                console.ok()
                opened()
                return@launch
            }
            setUnlocking(false)
            val waitSeconds = runCatching { core.passcodeWait() }.getOrDefault(0uL).toLong()
            console.fail(
                when {
                    waitSeconds > 0 -> getString(R.string.passcode_throttled, formatWait(waitSeconds))
                    problem is NiixException.WrongPasscode -> getString(R.string.console_incorrect)
                    else -> problem.message ?: getString(R.string.console_failed)
                },
            )
        }
    }

    private fun formatWait(totalSeconds: Long): String =
        if (totalSeconds < 60) {
            getString(R.string.duration_seconds, totalSeconds)
        } else {
            getString(R.string.duration_minutes, (totalSeconds + 59) / 60)
        }

    /** Unlocked: on to the conversations, or to onboarding if the inactivity wipe just ran. */
    private fun opened() {
        val app = niixApp
        val core = app.niix ?: return
        if (runCatching { core.stage() }.getOrNull() == Stage.NEW) {
            startActivity(Intent(this, OnboardingActivity::class.java))
            finish()
            return
        }
        app.lock.reset()
        runCatching { ConnectionService.start(this) }
        val answering = app.ringingLocked
        app.unlockedToAnswer()
        goHome()
        if (answering) startActivity(Intent(this, CallActivity::class.java))
    }

    private fun goHome() {
        startActivity(Intent(this, HomeActivity::class.java))
        finish()
    }

    private companion object {
        const val MIN_UNLOCK_LENGTH = 6
    }
}
