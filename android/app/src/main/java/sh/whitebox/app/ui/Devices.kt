// Who can see this camera. Owners invite, approve (after biometrics) and
// remove (the iOS app's DevicesView.swift).
package sh.whitebox.app.ui

import android.content.Intent
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.outlined.Computer
import androidx.compose.material.icons.outlined.Delete
import androidx.compose.material.icons.outlined.PhoneIphone
import androidx.compose.material.icons.outlined.Shield
import androidx.compose.material.icons.outlined.Smartphone
import androidx.compose.material.icons.outlined.TabletAndroid
import androidx.compose.material.icons.outlined.Share
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import sh.whitebox.app.LocalActivity
import sh.whitebox.app.WhiteboxApp
import sh.whitebox.app.model.CameraSession
import sh.whitebox.kit.DeviceRole
import sh.whitebox.kit.DeviceSummary
import sh.whitebox.kit.PendingJoin
import sh.whitebox.kit.Trust
import sh.whitebox.kit.WhiteboxLink
import sh.whitebox.kit.fromB64u

private fun icon(model: String): ImageVector = when {
    model.startsWith("iPad") -> Icons.Outlined.TabletAndroid
    model.startsWith("iPhone") -> Icons.Outlined.PhoneIphone
    model.isEmpty() -> Icons.Outlined.Computer
    else -> Icons.Outlined.Smartphone
}

@Composable
fun DevicesSheet(app: WhiteboxApp, session: CameraSession, onDismiss: () -> Unit) {
    val activity = LocalActivity.current
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var devices by remember { mutableStateOf<List<DeviceSummary>>(emptyList()) }
    var you by remember { mutableStateOf("") }
    var loading by remember { mutableStateOf(true) }
    var error by remember { mutableStateOf<String?>(null) }
    var inviting by remember { mutableStateOf(false) }
    var confirmRemove by remember { mutableStateOf<DeviceSummary?>(null) }
    var busy by remember { mutableStateOf<String?>(null) }

    suspend fun load() {
        loading = true
        try {
            val (d, y) = session.listDevices()
            devices = d
            you = y
            error = null
        } catch (e: Exception) {
            error = if (session.controlReady) e.message else "Connect to the camera to manage devices."
        } finally {
            loading = false
        }
    }
    LaunchedEffect(session.controlReady) { load() }

    fun decide(r: PendingJoin, approve: Boolean) = scope.launch {
        if (!activity.authenticate(if (approve) "Approve ${r.device.name}" else "Decline ${r.device.name}")) return@launch
        busy = r.requestId
        try {
            if (approve) session.approve(r, asOwner = false) else session.deny(r)
            load()
        } catch (e: Exception) {
            error = e.message
        } finally {
            busy = null
        }
    }

    fun remove(d: DeviceSummary) = scope.launch {
        if (!activity.authenticate("Remove ${d.name}")) return@launch
        try {
            session.revoke(d.id)
            if (d.id == you) {
                onDismiss()
                app.model.forget(session.id)
            } else {
                load()
            }
        } catch (e: Exception) {
            error = e.message
        }
    }

    Sheet("Devices", onDismiss, leading = if (session.isOwner) {
        { IconButton(enabled = session.controlReady, onClick = { inviting = true }) { Icon(Icons.Filled.Add, "Add device") } }
    } else null) { pad ->
        Column(Modifier.padding(pad).verticalScroll(rememberScrollState())) {
            if (session.isOwner && session.pendingJoins.isNotEmpty()) {
                Section("Waiting for approval", "Approve only if the code matches the one on the other phone.") {
                    session.pendingJoins.forEachIndexed { i, r ->
                        if (i > 0) HorizontalDivider(color = Fill)
                        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                            Row(verticalAlignment = Alignment.CenterVertically) {
                                Icon(icon(r.device.model), null, tint = Accent, modifier = Modifier.size(28.dp))
                                Spacer(Modifier.width(10.dp))
                                Column {
                                    Text(r.device.name, fontWeight = FontWeight.SemiBold)
                                    Text(r.device.model, fontSize = 12.sp, color = Secondary)
                                }
                            }
                            Row(verticalAlignment = Alignment.CenterVertically) {
                                Text("Code", color = Secondary, modifier = Modifier.weight(1f))
                                Text(Trust.formatSafety(r.safety), fontFamily = FontFamily.Monospace, fontWeight = FontWeight.SemiBold, fontSize = 20.sp)
                            }
                            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(12.dp, Alignment.End)) {
                                val enabled = busy == null && session.controlReady
                                OutlinedButton(enabled = enabled, onClick = { decide(r, false) }) { Text("Decline", color = Color(0xFFFF6961)) }
                                Button(enabled = enabled, onClick = { decide(r, true) }) { Text("Approve") }
                            }
                        }
                    }
                }
            }
            Section("Paired devices", error, footerColor = Color(0xFFFF6961)) {
                if (loading && devices.isEmpty()) {
                    Box(Modifier.fillMaxWidth().padding(16.dp), contentAlignment = Alignment.Center) { CircularProgressIndicator() }
                }
                devices.forEachIndexed { i, d ->
                    if (i > 0) HorizontalDivider(color = Fill)
                    Row(Modifier.fillMaxWidth().padding(start = 16.dp, top = 10.dp, bottom = 10.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                        Icon(icon(d.model), null, tint = Secondary, modifier = Modifier.width(26.dp))
                        Spacer(Modifier.width(12.dp))
                        Column(Modifier.weight(1f)) {
                            Row(verticalAlignment = Alignment.CenterVertically) {
                                Text(d.name)
                                if (d.id == you) {
                                    Spacer(Modifier.width(6.dp))
                                    Text("This phone", fontSize = 11.sp, fontWeight = FontWeight.SemiBold, color = Accent)
                                }
                            }
                            Text("Added ${Fmt.date(context, d.addedMs)}", fontSize = 12.sp, color = Secondary)
                        }
                        val owner = d.role == DeviceRole.OWNER
                        Text(
                            if (owner) "Owner" else "Member", fontSize = 12.sp, fontWeight = FontWeight.Medium,
                            modifier = Modifier.clip(RoundedCornerShape(50)).background(if (owner) Accent.copy(alpha = 0.2f) else Color.White.copy(alpha = 0.08f))
                                .padding(horizontal = 8.dp, vertical = 3.dp),
                        )
                        if (session.isOwner || d.id == you) {
                            IconButton(onClick = { confirmRemove = d }) { Icon(Icons.Outlined.Delete, "Remove ${d.name}", tint = Secondary) }
                        }
                    }
                }
            }
            Row(Modifier.padding(horizontal = 28.dp, vertical = 8.dp)) {
                Icon(Icons.Outlined.Shield, null, tint = Secondary, modifier = Modifier.size(18.dp))
                Spacer(Modifier.width(8.dp))
                Text(
                    "Video, audio, photos and controls are encrypted between the camera and each device above. The relay server can't see them.",
                    fontSize = 13.sp, color = Secondary,
                )
            }
        }
    }
    confirmRemove?.let { d ->
        val self = d.id == you
        AlertDialog(
            onDismissRequest = { confirmRemove = null },
            title = { Text("Remove ${d.name}?") },
            text = { Text(if (self) "This phone will no longer be able to see the camera." else "It will be disconnected and can't connect again unless invited.") },
            confirmButton = {
                TextButton(onClick = {
                    confirmRemove = null
                    remove(d)
                }) { Text(if (self) "Remove This Phone" else "Remove", color = Color(0xFFFF6961)) }
            },
            dismissButton = { TextButton(onClick = { confirmRemove = null }) { Text("Cancel") } },
        )
    }
    if (inviting) InviteSheet(app, session) { inviting = false }
}

/** A one-time invite (10 minutes) as a QR code and a link to share. */
@Composable
private fun InviteSheet(app: WhiteboxApp, session: CameraSession, onDismiss: () -> Unit) {
    val context = LocalContext.current
    var link by remember { mutableStateOf<WhiteboxLink?>(null) }
    var expires by remember { mutableLongStateOf(0L) }
    var error by remember { mutableStateOf<String?>(null) }
    LaunchedEffect(Unit) {
        try {
            val (secret, _) = session.createInvite()
            val cam = session.paired.camera
            val sig = cam.sigPub.fromB64u() ?: return@LaunchedEffect
            val kem = cam.kemPub.fromB64u() ?: return@LaunchedEffect
            link = WhiteboxLink(WhiteboxLink.Kind.JOIN, session.paired.server, cam.hubId, cam.name, sig, kem, secret, app.model.deviceName)
            // The camera's clock may differ from ours: count down from now.
            expires = System.currentTimeMillis() + 10 * 60_000
        } catch (e: Exception) {
            error = e.message
        }
    }
    val now by produceState(System.currentTimeMillis()) {
        while (true) {
            delay(1_000)
            value = System.currentTimeMillis()
        }
    }
    Sheet("Add Device", onDismiss) { pad ->
        Column(
            Modifier.fillMaxSize().padding(pad).padding(24.dp).verticalScroll(rememberScrollState()),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(20.dp),
        ) {
            val l = link
            val e = error
            when {
                l != null -> {
                    Text("On the other phone, open Whitebox and scan this code.", color = Secondary, textAlign = TextAlign.Center)
                    QrCode(l.url, Modifier.widthIn(max = 280.dp), label = "Invite QR code")
                    val left = maxOf(0L, (expires - now) / 1000)
                    Text(
                        if (left > 0) "Expires in ${left / 60}:${"%02d".format(left % 60)}" else "Expired",
                        fontSize = 13.sp, color = if (left > 0) Secondary else Color(0xFFFF6961),
                    )
                    OutlinedButton(onClick = {
                        val send = Intent(Intent.ACTION_SEND).apply {
                            type = "text/plain"
                            putExtra(Intent.EXTRA_SUBJECT, "Join ${l.name}")
                            putExtra(Intent.EXTRA_TEXT, l.url)
                        }
                        context.startActivity(Intent.createChooser(send, "Share Link"))
                    }) {
                        Icon(Icons.Outlined.Share, null)
                        Spacer(Modifier.width(8.dp))
                        Text("Share Link")
                    }
                    Text(
                        "You'll be asked to approve it here, after checking a code shown on both phones. Invites work once.",
                        fontSize = 13.sp, color = Tertiary, textAlign = TextAlign.Center,
                    )
                }
                e != null -> {
                    Icon(Icons.Filled.Warning, null, tint = Secondary, modifier = Modifier.size(40.dp))
                    Text("Couldn't create an invite", fontWeight = FontWeight.Bold, fontSize = 20.sp)
                    Text(e, color = Secondary, textAlign = TextAlign.Center)
                }
                else -> CircularProgressIndicator()
            }
        }
    }
}
