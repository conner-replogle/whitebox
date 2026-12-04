package sh.whitebox.app

import android.content.Intent
import android.media.AudioManager
import android.os.Build
import android.os.Bundle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricManager.Authenticators.BIOMETRIC_STRONG
import androidx.biometric.BiometricManager.Authenticators.DEVICE_CREDENTIAL
import androidx.biometric.BiometricPrompt
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.core.content.ContextCompat
import androidx.fragment.app.FragmentActivity
import kotlinx.coroutines.suspendCancellableCoroutine
import sh.whitebox.app.alerts.Notifications
import sh.whitebox.app.ui.Root
import sh.whitebox.app.ui.WhiteboxTheme
import kotlin.coroutines.resume

val LocalActivity = staticCompositionLocalOf<MainActivity> { error("no activity") }

class MainActivity : FragmentActivity() {
    private val app get() = application as WhiteboxApp

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        // Volume keys change the camera's sound, not the ringer.
        volumeControlStream = AudioManager.STREAM_MUSIC
        // Like the iOS app switcher cover: no picture of a camera in Recents.
        if (Build.VERSION.SDK_INT >= 33) setRecentsScreenshotEnabled(false)
        handle(intent)
        setContent {
            androidx.compose.runtime.CompositionLocalProvider(LocalActivity provides this) {
                WhiteboxTheme { Root(app) }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handle(intent)
    }

    /** whitebox://join links, and taps on alerts (which camera to open). */
    private fun handle(intent: Intent?) {
        intent ?: return
        intent.data?.let { app.model.open(it.toString()) }
        intent.getStringExtra(Notifications.EXTRA_CAMERA)?.let { id ->
            if (app.model.cameras.any { it.id == id }) app.model.path = listOf(id)
        }
    }

    override fun onResume() {
        super.onResume()
        val lock = app.lock
        if (lock.locked) {
            // Asking again while a prompt shows would stack them.
            if (!prompting) {
                prompting = true
                authenticate("Unlock Whitebox") { ok ->
                    prompting = false
                    if (ok) lock.unlocked()
                }
            }
        }
    }

    private var prompting = false

    /** Biometrics, falling back to the screen lock. True when the phone has
     *  neither (as iOS does when it can't evaluate the policy). */
    fun authenticate(reason: String, done: (Boolean) -> Unit) {
        val allowed = BIOMETRIC_STRONG or DEVICE_CREDENTIAL
        if (BiometricManager.from(this).canAuthenticate(allowed) != BiometricManager.BIOMETRIC_SUCCESS) {
            done(true)
            return
        }
        val prompt = BiometricPrompt(this, ContextCompat.getMainExecutor(this), object : BiometricPrompt.AuthenticationCallback() {
            override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) = done(true)
            override fun onAuthenticationError(errorCode: Int, errString: CharSequence) = done(false)
        })
        prompt.authenticate(BiometricPrompt.PromptInfo.Builder().setTitle(reason).setAllowedAuthenticators(allowed).build())
    }

    suspend fun authenticate(reason: String): Boolean = suspendCancellableCoroutine { c -> authenticate(reason) { if (c.isActive) c.resume(it) } }
}
