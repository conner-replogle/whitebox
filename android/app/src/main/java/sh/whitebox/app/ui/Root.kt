package sh.whitebox.app.ui

import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Lock
import androidx.compose.material.icons.outlined.Key
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import sh.whitebox.app.LocalActivity
import sh.whitebox.app.WhiteboxApp

@Composable
fun Root(app: WhiteboxApp) {
    val model = app.model
    val lock = app.lock
    val activity = LocalActivity.current
    Box(Modifier.fillMaxSize().background(Color.Black)) {
        val error = model.keyError
        val shown = model.path.lastOrNull()?.let { model.session(it) }
        when {
            error != null -> KeysUnavailable(error)
            model.cameras.isEmpty() -> Onboarding(app)
            shown != null -> {
                BackHandler { model.path = model.path.dropLast(1) }
                CameraScreen(app, shown, onBack = { model.path = model.path.dropLast(1) })
            }
            else -> Home(app)
        }
        AnimatedVisibility(lock.locked, enter = fadeIn(), exit = fadeOut()) {
            LockCover { activity.authenticate("Unlock Whitebox") { if (it) lock.unlocked() } }
        }
    }
    model.pendingLink?.let { link -> PairingSheet(app, link, onDismiss = { model.pendingLink = null }) }
    model.removedNotice?.let { notice ->
        AlertDialog(
            onDismissRequest = { model.removedNotice = null },
            title = { Text("Removed") },
            text = { Text(notice) },
            confirmButton = { TextButton(onClick = { model.removedNotice = null }) { Text("OK") } },
        )
    }
}

@Composable
private fun KeysUnavailable(error: String) {
    Column(Modifier.fillMaxSize().padding(32.dp), verticalArrangement = Arrangement.Center, horizontalAlignment = Alignment.CenterHorizontally) {
        Icon(Icons.Outlined.Key, null, tint = Secondary, modifier = Modifier.size(44.dp))
        Spacer(Modifier.height(12.dp))
        Text("Keys unavailable", fontWeight = FontWeight.Bold, fontSize = 22.sp)
        Spacer(Modifier.height(8.dp))
        Text(error, color = Secondary, textAlign = TextAlign.Center)
    }
}

@Composable
private fun LockCover(onUnlock: () -> Unit) {
    Column(
        // Swallows touches meant for the screen under it.
        Modifier.fillMaxSize().background(Color.Black).pointerInput(Unit) { detectTapGestures {} },
        verticalArrangement = Arrangement.Center,
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Icon(Icons.Filled.Lock, null, tint = Secondary, modifier = Modifier.size(36.dp))
        Spacer(Modifier.height(16.dp))
        Button(onClick = onUnlock) { Text("Unlock") }
    }
}
