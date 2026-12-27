// Set up a camera: Wi-Fi details, then a code to hold up to its lens
// (the iOS app's SetupView.swift).
package sh.whitebox.app.ui

import android.provider.Settings
import android.view.WindowManager
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material.icons.outlined.Visibility
import androidx.compose.material.icons.outlined.VisibilityOff
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardCapitalization
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import sh.whitebox.app.LocalActivity
import sh.whitebox.app.WhiteboxApp
import sh.whitebox.app.model.SetupFlow
import sh.whitebox.kit.SetupCode

@Composable
fun SetupSheet(app: WhiteboxApp, onDismiss: () -> Unit) {
    val model = app.model
    var ssid by remember { mutableStateOf("") }
    var password by remember { mutableStateOf("") }
    var reveal by remember { mutableStateOf(false) }
    var skipWifi by remember { mutableStateOf(false) }
    var server by remember { mutableStateOf(SetupFlow.DEFAULT_SERVER) }
    var flow by remember { mutableStateOf<SetupFlow?>(null) }
    var error by remember { mutableStateOf<String?>(null) }
    DisposableEffect(Unit) { onDispose { flow?.stop() } }
    val wifiValid = skipWifi || SetupCode.Wifi(ssid, password).isValid
    val close = {
        flow?.stop()
        onDismiss()
    }
    val fieldColors = TextFieldDefaults.colors(
        focusedContainerColor = Color.Transparent, unfocusedContainerColor = Color.Transparent,
        focusedIndicatorColor = Color.Transparent, unfocusedIndicatorColor = Color.Transparent,
    )
    Sheet("Set Up Camera", close, dismissLabel = "Cancel", dismissable = flow == null) { pad ->
        val f = flow
        if (f != null) {
            SetupCodeView(f, Modifier.padding(pad)) { camera ->
                onDismiss()
                model.add(camera)
            }
            return@Sheet
        }
        Column(Modifier.padding(pad).verticalScroll(rememberScrollState()).imePadding()) {
            Section(
                "Wi-Fi",
                if (skipWifi) "The camera keeps its current network."
                else "A 2.4 GHz network with a password (8–63 characters). The name can't contain \" or \\. The details go only to the camera, inside the code it reads.",
            ) {
                SwitchRow("Camera is already on Wi-Fi", skipWifi) { skipWifi = it }
                if (!skipWifi) {
                    HorizontalDivider(color = Fill)
                    TextField(
                        ssid, { ssid = it }, placeholder = { Text("Network name") }, singleLine = true, colors = fieldColors,
                        keyboardOptions = KeyboardOptions(capitalization = KeyboardCapitalization.None, autoCorrectEnabled = false),
                        modifier = Modifier.fillMaxWidth(),
                    )
                    HorizontalDivider(color = Fill)
                    TextField(
                        password, { password = it }, placeholder = { Text("Password") }, singleLine = true, colors = fieldColors,
                        visualTransformation = if (reveal) VisualTransformation.None else PasswordVisualTransformation(),
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password, autoCorrectEnabled = false),
                        trailingIcon = {
                            IconButton(onClick = { reveal = !reveal }) {
                                Icon(if (reveal) Icons.Outlined.VisibilityOff else Icons.Outlined.Visibility, if (reveal) "Hide password" else "Show password", tint = Secondary)
                            }
                        },
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
            }
            Section("Advanced", "The relay your camera is set up with. It can't see your video.") {
                TextField(
                    server, { server = it }, singleLine = true, colors = fieldColors,
                    textStyle = androidx.compose.ui.text.TextStyle(fontFamily = FontFamily.Monospace, fontSize = 15.sp),
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, autoCorrectEnabled = false),
                    modifier = Modifier.fillMaxWidth(),
                )
            }
            error?.let { Text(it, color = Color(0xFFFF6961), modifier = Modifier.padding(horizontal = 28.dp, vertical = 4.dp)) }
            Button(
                enabled = wifiValid,
                onClick = {
                    val keys = model.keys
                    val device = model.deviceInfo
                    val url = server.trim().trimEnd('/')
                    if (keys == null || device == null || !url.startsWith("https://")) {
                        error = "The server must be an https:// address."
                    } else {
                        flow = SetupFlow(keys, device, if (skipWifi) null else SetupCode.Wifi(ssid, password), url).also { it.start() }
                    }
                },
                shape = RoundedCornerShape(14.dp),
                modifier = Modifier.fillMaxWidth().padding(16.dp).height(52.dp),
            ) { Text("Show Setup Code", fontSize = 17.sp) }
        }
    }
}

@Composable
private fun SetupCodeView(flow: SetupFlow, modifier: Modifier, onPaired: (sh.whitebox.app.store.PairedCamera) -> Unit) {
    val activity = LocalActivity.current
    // Keep the screen awake. Not full brightness: through the camera a bright
    // screen in a dim room blows out into a white blur.
    DisposableEffect(Unit) {
        val window = activity.window
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        val before = window.attributes.screenBrightness
        val system = runCatching { Settings.System.getInt(activity.contentResolver, Settings.System.SCREEN_BRIGHTNESS) / 255f }.getOrDefault(1f)
        if (system > 0.6f) window.attributes = window.attributes.apply { screenBrightness = 0.6f }
        onDispose {
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            window.attributes = window.attributes.apply { screenBrightness = before }
        }
    }
    Column(
        modifier.fillMaxSize().verticalScroll(rememberScrollState()).padding(24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(22.dp),
    ) {
        when (val phase = flow.phase) {
            SetupFlow.Phase.Showing, is SetupFlow.Phase.Claiming -> {
                QrCode(flow.text, Modifier.widthIn(max = 330.dp), label = "Setup code for the camera")
                Column(verticalArrangement = Arrangement.spacedBy(12.dp), modifier = Modifier.padding(horizontal = 8.dp)) {
                    Step(1, "Hold the camera's button until it double-beeps (5 seconds), then let go. A new camera is already listening.")
                    Step(2, "Hold this screen steady, facing the lens, about 30 cm (1 ft) away.")
                    Step(3, "The camera says when it has read the code, then joins Wi-Fi and may restart.")
                }
                Row(verticalAlignment = Alignment.CenterVertically) {
                    CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
                    Spacer(Modifier.size(8.dp))
                    Text(
                        if (phase is SetupFlow.Phase.Claiming) "${phase.name} read the code. Finishing…" else "Waiting for the camera…",
                        fontSize = 13.sp, color = Secondary,
                    )
                }
                val hint = flow.hint
                if (phase == SetupFlow.Phase.Showing && hint != null) {
                    Text(hint, fontSize = 13.sp, color = Secondary, textAlign = TextAlign.Center)
                }
            }
            is SetupFlow.Phase.Paired -> {
                Spacer(Modifier.height(40.dp))
                Icon(Icons.Filled.CheckCircle, null, tint = Color(0xFF30D158), modifier = Modifier.size(64.dp))
                Text("${phase.camera.camera.name} is yours", fontWeight = FontWeight.Bold, fontSize = 22.sp)
                Text("Only phones you approve can see it.", color = Secondary)
                Button(onClick = { onPaired(phase.camera) }, shape = RoundedCornerShape(14.dp), modifier = Modifier.fillMaxWidth().height(52.dp)) {
                    Text("Open Live View", fontSize = 17.sp)
                }
            }
            is SetupFlow.Phase.Failed -> {
                Spacer(Modifier.height(60.dp))
                Icon(Icons.Filled.Warning, null, tint = Secondary, modifier = Modifier.size(44.dp))
                Text("Setup didn't finish", fontWeight = FontWeight.Bold, fontSize = 22.sp)
                Text(phase.message, color = Secondary, textAlign = TextAlign.Center)
            }
        }
    }
}

@Composable
private fun Step(n: Int, text: String) {
    Row(verticalAlignment = Alignment.Top) {
        Box(Modifier.size(22.dp).clip(CircleShape).background(Accent.copy(alpha = 0.25f)), contentAlignment = Alignment.Center) {
            Text("$n", fontSize = 12.sp, fontWeight = FontWeight.Bold)
        }
        Spacer(Modifier.size(10.dp))
        Text(text, fontSize = 15.sp)
    }
}
