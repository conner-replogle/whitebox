// Settings, photos and developer mode (the iOS app's SettingsView.swift,
// PhotosView.swift and DeveloperModeView.swift).
package sh.whitebox.app.ui

import android.Manifest
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Delete
import androidx.compose.material.icons.outlined.Key
import androidx.compose.material.icons.outlined.Photo
import androidx.compose.material.icons.outlined.Share
import androidx.compose.material.icons.outlined.Shield
import androidx.compose.material.icons.outlined.VerifiedUser
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.FileProvider
import androidx.core.content.edit
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import sh.whitebox.app.LocalActivity
import sh.whitebox.app.PhotoStore
import sh.whitebox.app.WhiteboxApp
import sh.whitebox.app.alerts.Alerts
import sh.whitebox.app.alerts.Notifications
import sh.whitebox.app.model.CameraSession
import sh.whitebox.app.model.Prefs
import sh.whitebox.app.store.PairedCamera
import sh.whitebox.kit.CloudMode
import sh.whitebox.kit.DevMode
import sh.whitebox.kit.DeviceRole
import sh.whitebox.kit.NotifyMode
import sh.whitebox.kit.StorageConfig
import android.graphics.BitmapFactory
import androidx.compose.material3.LinearProgressIndicator

private val Red = Color(0xFFFF6961)

@Composable
fun SettingsSheet(app: WhiteboxApp, onDismiss: () -> Unit) {
    val model = app.model
    val lock = app.lock
    val alerts = app.alerts
    val context = LocalContext.current
    var forgetting by remember { mutableStateOf<PairedCamera?>(null) }
    var tagging by remember { mutableStateOf(model.prefs.getBoolean(Prefs.MOTION_TAGGING, true)) }
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        alerts.refreshPermission()
        if (granted) alerts.enable(true)
    }
    val fieldColors = TextFieldDefaults.colors(
        focusedContainerColor = Color.Transparent, unfocusedContainerColor = Color.Transparent,
        focusedIndicatorColor = Color.Transparent, unfocusedIndicatorColor = Color.Transparent,
    )
    Sheet("Settings", onDismiss) { pad ->
        Column(Modifier.padding(pad).verticalScroll(rememberScrollState()).navigationBarsPadding()) {
            Section("This phone") {
                Row(Modifier.fillMaxWidth().padding(start = 16.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text("Name")
                    TextField(
                        model.deviceName, model::updateDeviceName, singleLine = true, colors = fieldColors,
                        textStyle = androidx.compose.ui.text.TextStyle(textAlign = TextAlign.End, fontSize = 16.sp), modifier = Modifier.weight(1f),
                    )
                }
                HorizontalDivider(color = Fill)
                Row2("Keys", model.keysDescription)
                model.keys?.id?.let { id ->
                    HorizontalDivider(color = Fill)
                    Row2("Device ID") { Text(id, fontFamily = FontFamily.Monospace, fontSize = 12.sp, color = Secondary) }
                }
            }
            Section(footer = "Ask for your fingerprint, face or screen lock when Whitebox opens.") {
                SwitchRow("Require Unlock", lock.enabled, lock::enable)
            }
            Section(footer = "Draw a box around anything moving in the live picture. Motion tracking, which turns the camera to follow, is on each camera's menu.") {
                SwitchRow("Motion Tagging", tagging) {
                    tagging = it
                    model.prefs.edit { putBoolean(Prefs.MOTION_TAGGING, it) }
                }
            }
            AlertsSection(app) {
                when {
                    Alerts.hasPermission(context) -> alerts.enable(true)
                    Build.VERSION.SDK_INT >= 33 -> ask.launch(Manifest.permission.POST_NOTIFICATIONS)
                    // Android 12: notifications are off for the whole app.
                    else -> context.startActivity(Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName))
                }
            }
            Section("Cameras") {
                model.cameras.forEachIndexed { i, c ->
                    if (i > 0) HorizontalDivider(color = Fill)
                    Row(Modifier.fillMaxWidth().padding(start = 16.dp, end = 4.dp), verticalAlignment = Alignment.CenterVertically) {
                        Text(c.camera.name, modifier = Modifier.weight(1f))
                        Text(if (c.role == DeviceRole.OWNER) "Owner" else "Member", color = Secondary)
                        IconButton(onClick = { forgetting = c }) { Icon(Icons.Outlined.Delete, "Forget ${c.camera.name}", tint = Secondary) }
                    }
                }
            }
            Section("Privacy") {
                Bullet(Icons.Outlined.VerifiedUser, "Only phones you approve can watch, play recordings or control a camera.")
                Bullet(Icons.Outlined.Shield, "Video, audio, photos and controls are end-to-end encrypted. The relay only forwards sealed messages.")
                Bullet(Icons.Outlined.Key, "This phone's keys never leave it and are not backed up.")
            }
        }
    }
    forgetting?.let { c ->
        AlertDialog(
            onDismissRequest = { forgetting = null },
            title = { Text("Forget ${c.camera.name}?") },
            text = { Text("This only removes it from this phone. To stop this phone from connecting, remove it in the camera's Devices.") },
            confirmButton = {
                TextButton(onClick = {
                    forgetting = null
                    model.forget(c.id)
                }) { Text("Forget Camera", color = Red) }
            },
            dismissButton = { TextButton(onClick = { forgetting = null }) { Text("Cancel") } },
        )
    }
}

@Composable
private fun Bullet(icon: androidx.compose.ui.graphics.vector.ImageVector, text: String) {
    Row(Modifier.padding(horizontal = 16.dp, vertical = 10.dp)) {
        Icon(icon, null, tint = Secondary, modifier = Modifier.size(18.dp))
        Spacer(Modifier.width(10.dp))
        Text(text, fontSize = 13.sp, color = Secondary)
    }
}

/** Motion alerts: permission, then which cameras alert this phone. */
@Composable
private fun AlertsSection(app: WhiteboxApp, turnOn: () -> Unit) {
    val alerts = app.alerts
    val context = LocalContext.current
    LaunchedEffect(Unit) { alerts.refreshPermission() }
    val exempt = remember(alerts.enabled) {
        context.getSystemService(PowerManager::class.java)?.isIgnoringBatteryOptimizations(context.packageName) == true
    }
    Section(
        "Motion Alerts",
        "Whitebox stays connected to your cameras while alerts are on, so alerts come straight from each camera, sealed: " +
            "no Google or Apple push service is involved. Android shows a notification for that connection; hide it and alerts keep working. " +
            "Alert pictures and \"quiet at home\" are iPhone-only for now.",
    ) {
        SwitchRow("Motion Alerts", alerts.enabled && alerts.permission) { if (it) turnOn() else alerts.enable(false) }
        if (alerts.enabled && alerts.permission) {
            app.model.cameras.forEach { c ->
                HorizontalDivider(color = Fill)
                var open by remember { mutableStateOf(false) }
                Box {
                    Row2(c.camera.name, if (alerts.mode(c.id) == NotifyMode.OFF) "Off" else "Always", Modifier.clickable { open = true })
                    DropdownMenu(open, { open = false }) {
                        DropdownMenuItem({ Text("Always") }, { open = false; alerts.setMode(NotifyMode.ALWAYS, c.id) })
                        DropdownMenuItem({ Text("Off") }, { open = false; alerts.setMode(NotifyMode.OFF, c.id) })
                    }
                }
            }
            if (alerts.connectionShown) {
                HorizontalDivider(color = Fill)
                Row2("Connection notification", "Hide", Modifier.clickable {
                    context.startActivity(Notifications.connectionSettings(context))
                })
            }
            if (!exempt) {
                HorizontalDivider(color = Fill)
                Row2("Allow in the background", "Battery settings", Modifier.clickable {
                    context.startActivity(
                        Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:${context.packageName}")),
                    )
                })
            }
        }
    }
}

/** Photos taken from the stream. They stay in Whitebox until you share one. */
@Composable
fun PhotosSheet(app: WhiteboxApp, onDismiss: () -> Unit) {
    val store = app.photos
    var selected by remember { mutableStateOf<PhotoStore.Photo?>(null) }
    LaunchedEffect(Unit) { store.reload() }
    Sheet("Photos", onDismiss) { pad ->
        if (store.photos.isEmpty()) {
            Column(Modifier.fillMaxSize().padding(pad), verticalArrangement = Arrangement.Center, horizontalAlignment = Alignment.CenterHorizontally) {
                Icon(Icons.Outlined.Photo, null, tint = Secondary, modifier = Modifier.size(40.dp))
                Text("No Photos", fontSize = 20.sp, modifier = Modifier.padding(top = 8.dp))
                Text("Take one from a camera's live view.", color = Secondary)
            }
        } else {
            LazyVerticalGrid(GridCells.Adaptive(110.dp), Modifier.padding(pad), horizontalArrangement = Arrangement.spacedBy(2.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                items(store.photos, key = { it.file.path }) { p ->
                    val thumb by produceState<android.graphics.Bitmap?>(null, p.file) {
                        value = withContext(Dispatchers.IO) {
                            BitmapFactory.decodeFile(p.file.path, BitmapFactory.Options().apply { inSampleSize = 4 })
                        }
                    }
                    Box(Modifier.aspectRatio(16f / 9f).background(Color.White.copy(alpha = 0.06f)).clickable { selected = p }) {
                        thumb?.let { Image(it.asImageBitmap(), "Photo from ${p.camera}", contentScale = ContentScale.Crop, modifier = Modifier.fillMaxSize()) }
                    }
                }
            }
        }
    }
    selected?.let { PhotoDetail(app, it) { selected = null } }
}

@Composable
private fun PhotoDetail(app: WhiteboxApp, photo: PhotoStore.Photo, onDismiss: () -> Unit) {
    val context = LocalContext.current
    var confirmDelete by remember { mutableStateOf(false) }
    val image by produceState<android.graphics.Bitmap?>(null, photo.file) {
        value = withContext(Dispatchers.IO) { BitmapFactory.decodeFile(photo.file.path) }
    }
    Sheet(
        "${Fmt.date(context, photo.dateMs)} ${Fmt.time(context, photo.dateMs)}", onDismiss, dismissLabel = "Close",
        actions = {
            IconButton(onClick = {
                val uri = FileProvider.getUriForFile(context, "${context.packageName}.photos", photo.file)
                val send = Intent(Intent.ACTION_SEND).apply {
                    type = "image/jpeg"
                    putExtra(Intent.EXTRA_STREAM, uri)
                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                }
                context.startActivity(Intent.createChooser(send, photo.camera))
            }) { Icon(Icons.Outlined.Share, "Share") }
            IconButton(onClick = { confirmDelete = true }) { Icon(Icons.Outlined.Delete, "Delete") }
        },
    ) { pad ->
        Box(Modifier.fillMaxSize().padding(pad).background(Color.Black), contentAlignment = Alignment.Center) {
            image?.let { Image(it.asImageBitmap(), null, contentScale = ContentScale.Fit, modifier = Modifier.fillMaxSize()) }
        }
    }
    if (confirmDelete) {
        AlertDialog(
            onDismissRequest = { confirmDelete = false },
            title = { Text("Delete this photo?") },
            confirmButton = {
                TextButton(onClick = {
                    confirmDelete = false
                    app.photos.delete(photo)
                    onDismiss()
                }) { Text("Delete Photo", color = Red) }
            },
            dismissButton = { TextButton(onClick = { confirmDelete = false }) { Text("Cancel") } },
        )
    }
}

/** Developer mode: SSH into the camera as root with a password you choose.
 *  Owner only, and every change asks for biometrics first. Off, root has no
 *  password and the camera's SSH server is stopped. */
@Composable
fun DeveloperModeSheet(session: CameraSession, onDismiss: () -> Unit) {
    val activity = LocalActivity.current
    val scope = rememberCoroutineScope()
    var password by remember { mutableStateOf("") }
    var confirm by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    val on = session.state?.devMode == true
    val problem = when {
        password.isEmpty() -> null
        password.length !in DevMode.PASSWORD_LENGTH -> "Use ${DevMode.PASSWORD_LENGTH.first} to ${DevMode.PASSWORD_LENGTH.last} characters."
        password.contains(':') || password.any { Character.isISOControl(it) } -> "The password can't contain “:”."
        confirm.isNotEmpty() && confirm != password -> "The passwords don't match."
        else -> null
    }
    val canSet = password.isNotEmpty() && problem == null && confirm == password && !busy && session.controlReady
    fun set(turnOn: Boolean) = scope.launch {
        val reason = if (turnOn) (if (on) "Change the camera's root password" else "Turn on developer mode") else "Turn off developer mode"
        if (!activity.authenticate(reason)) return@launch
        busy = true
        error = null
        try {
            session.setDevMode(turnOn, if (turnOn) password else null)
            password = ""
            confirm = ""
        } catch (e: Exception) {
            error = e.message
        } finally {
            busy = false
        }
    }
    val fieldColors = TextFieldDefaults.colors(
        focusedContainerColor = Color.Transparent, unfocusedContainerColor = Color.Transparent,
        focusedIndicatorColor = Color.Transparent, unfocusedIndicatorColor = Color.Transparent,
    )
    Sheet("Developer Mode", onDismiss) { pad ->
        Column(Modifier.padding(pad).verticalScroll(rememberScrollState())) {
            Section(
                footer = "For working on the camera itself. Anyone on the camera's network who knows the password can sign in as root and change anything, so turn it off when you're done.",
            ) {
                Row2("SSH", if (on) "On" else "Off")
                val address = session.state?.sshAddress
                if (on && address != null) {
                    HorizontalDivider(color = Fill)
                    Row2("Connect with") { Text("ssh root@$address", fontFamily = FontFamily.Monospace, fontSize = 13.sp) }
                }
            }
            Section(if (on) "New root password" else "Root password", problem ?: "${DevMode.PASSWORD_LENGTH.first} or more characters.", if (problem != null) Red else Tertiary) {
                TextField(
                    password, { password = it }, placeholder = { Text("Password") }, singleLine = true, colors = fieldColors,
                    visualTransformation = PasswordVisualTransformation(), keyboardOptions = androidx.compose.foundation.text.KeyboardOptions(keyboardType = KeyboardType.Password),
                    modifier = Modifier.fillMaxWidth(),
                )
                HorizontalDivider(color = Fill)
                TextField(
                    confirm, { confirm = it }, placeholder = { Text("Confirm password") }, singleLine = true, colors = fieldColors,
                    visualTransformation = PasswordVisualTransformation(), keyboardOptions = androidx.compose.foundation.text.KeyboardOptions(keyboardType = KeyboardType.Password),
                    modifier = Modifier.fillMaxWidth(),
                )
                HorizontalDivider(color = Fill)
                TextButton(enabled = canSet, onClick = { set(true) }, modifier = Modifier.padding(horizontal = 4.dp)) { Text(if (on) "Change Password" else "Turn On") }
            }
            if (on) {
                Section(footer = "Clears the password and stops SSH on the camera.") {
                    TextButton(enabled = !busy && session.controlReady, onClick = { set(false) }, modifier = Modifier.padding(horizontal = 4.dp)) {
                        Text("Turn Off", color = Red)
                    }
                }
            }
            error?.let { Text(it, color = Red, modifier = Modifier.padding(horizontal = 28.dp, vertical = 8.dp)) }
        }
    }
}

private fun formatBytes(bytes: Long): String {
    if (bytes < 1024L) return "$bytes B"
    val kib = bytes / 1024.0
    if (kib < 1024.0) return "%.1f KB".format(kib)
    val mib = kib / 1024.0
    if (mib < 1024.0) return "%.1f MB".format(mib)
    return "%.2f GB".format(mib / 1024.0)
}

@Composable
fun StorageSettingsSheet(session: CameraSession, onDismiss: () -> Unit) {
    val scope = rememberCoroutineScope()
    val stats = session.storageStats ?: session.state?.storageStats
    val usage = session.cloudUsage
    val camCloud = usage?.cameras?.firstOrNull { it.camera == session.paired.camera.hubId || it.camera == session.id }
    var draft by remember { mutableStateOf(session.state?.storage ?: StorageConfig()) }
    var saving by remember { mutableStateOf(false) }

    LaunchedEffect(Unit) {
        session.state?.storage?.let { draft = it }
        session.refreshStorageStats()
        session.refreshCloudUsage()
        session.state?.storage?.let { draft = it }
    }

    fun apply(next: StorageConfig) {
        draft = next
        saving = true
        scope.launch {
            session.setStorageConfig(next)
            saving = false
        }
    }

    val canEdit = session.isOwner && session.controlReady && !saving
    val hotChoices = listOf(2, 6, 12, 24, 48)
    val capChoicesMb = listOf(2_048L to "2 GB", 5_120L to "5 GB", 10_240L to "10 GB", 25_600L to "25 GB", 51_200L to "50 GB", 102_400L to "100 GB")
    val dayChoices = listOf(7 to "7 days", 14 to "14 days", 30 to "30 days", 60 to "60 days", 90 to "90 days", 0 to "Unlimited")

    Sheet("Storage & Cloud", onDismiss) { pad ->
        Column(Modifier.padding(pad).verticalScroll(rememberScrollState()).navigationBarsPadding()) {
            Section(
                "Local SD Card",
                "Smart optimization keeps recent footage continuous for the hot window, then deletes older idle clips first while keeping person, pet, vehicle and strong motion clips.",
            ) {
                if (stats != null) {
                    val denom = if (stats.localBudgetBytes == Long.MAX_VALUE || stats.localBudgetBytes <= 0L) {
                        maxOf(stats.localUsedBytes + (stats.localFreeBytes ?: 0L), 1L)
                    } else stats.localBudgetBytes
                    UsageRow("SD Card Used", stats.localUsedBytes, denom, "${stats.localSegments} segments")
                    HorizontalDivider(color = Fill)
                    Row2("Objects (Person/Pet/Vehicle)", formatBytes(stats.localObjectBytes))
                    HorizontalDivider(color = Fill)
                    Row2("Motion", formatBytes(stats.localMotionBytes))
                    HorizontalDivider(color = Fill)
                    Row2("Continuous Idle", formatBytes(stats.localIdleBytes))
                    stats.localFreeBytes?.let { free ->
                        HorizontalDivider(color = Fill)
                        Row2("Free Space", formatBytes(free))
                    }
                    HorizontalDivider(color = Fill)
                }
                SwitchRow("Smart Local Optimization", draft.smartRetention) { if (canEdit) apply(draft.copy(smartRetention = it)) }
                if (draft.smartRetention) {
                    HorizontalDivider(color = Fill)
                    var open by remember { mutableStateOf(false) }
                    Box {
                        Row2("Continuous Hot Window", "${draft.hotWindowHours} hours", Modifier.clickable(enabled = canEdit) { open = true })
                        DropdownMenu(open, { open = false }) {
                            hotChoices.forEach { h ->
                                DropdownMenuItem({ Text("$h hours") }, { open = false; apply(draft.copy(hotWindowHours = h)) })
                            }
                        }
                    }
                }
            }

            Section(
                "Cloud Storage (E2E Encrypted R2)",
                "Footage and manifests are encrypted on the camera with rotating epoch keys wrapped via HPKE for paired devices. 24/7 Continuous uploads important events first.",
            ) {
                val camUsed = camCloud?.usedBytes ?: stats?.cloudUsedBytes ?: 0L
                val camQuota = camCloud?.quotaBytes ?: stats?.cloudQuotaBytes ?: (draft.cloudMaxMb * 1024L * 1024L)
                val camSegs = camCloud?.segmentCount ?: (stats?.cloudSegments?.toLong() ?: 0L)
                val pending = stats?.cloudPendingUploads ?: 0
                UsageRow(
                    "This Camera (Cloud)",
                    camUsed,
                    maxOf(camQuota, 1L),
                    if (pending > 0) "$camSegs segments · $pending pending" else "$camSegs segments",
                )
                if (usage != null) {
                    HorizontalDivider(color = Fill)
                    UsageRow(
                        "Your Total Cloud Storage",
                        usage.totalUsedBytes,
                        maxOf(usage.totalQuotaBytes, 1L),
                        "${usage.cameras.size} camera${if (usage.cameras.size == 1) "" else "s"}",
                    )
                }
                stats?.cloudLastError?.takeIf { it.isNotEmpty() }?.let { err ->
                    HorizontalDivider(color = Fill)
                    Text(err, color = Red, fontSize = 12.sp, modifier = Modifier.padding(horizontal = 16.dp, vertical = 8.dp))
                }
                HorizontalDivider(color = Fill)
                SwitchRow("Cloud Backup (R2)", draft.cloudEnabled) { if (canEdit) apply(draft.copy(cloudEnabled = it)) }
                if (draft.cloudEnabled) {
                    HorizontalDivider(color = Fill)
                    var modeMenu by remember { mutableStateOf(false) }
                    Box {
                        Row2("Backup Mode", draft.cloudMode.label, Modifier.clickable(enabled = canEdit) { modeMenu = true })
                        DropdownMenu(modeMenu, { modeMenu = false }) {
                            CloudMode.choices.forEach { m ->
                                DropdownMenuItem({ Text(m.label) }, { modeMenu = false; apply(draft.copy(cloudMode = m)) })
                            }
                        }
                    }
                    HorizontalDivider(color = Fill)
                    var capMenu by remember { mutableStateOf(false) }
                    Box {
                        val capLabel = capChoicesMb.firstOrNull { it.first == draft.cloudMaxMb }?.second ?: formatBytes(draft.cloudMaxMb * 1024L * 1024L)
                        Row2("Cloud Storage Limit", capLabel, Modifier.clickable(enabled = canEdit) { capMenu = true })
                        DropdownMenu(capMenu, { capMenu = false }) {
                            capChoicesMb.forEach { (mb, label) ->
                                DropdownMenuItem({ Text(label) }, { capMenu = false; apply(draft.copy(cloudMaxMb = mb)) })
                            }
                        }
                    }
                    HorizontalDivider(color = Fill)
                    var dayMenu by remember { mutableStateOf(false) }
                    Box {
                        val dayLabel = dayChoices.firstOrNull { it.first == draft.cloudRetentionDays }?.second ?: "${draft.cloudRetentionDays} days"
                        Row2("Keep Cloud Footage For", dayLabel, Modifier.clickable(enabled = canEdit) { dayMenu = true })
                        DropdownMenu(dayMenu, { dayMenu = false }) {
                            dayChoices.forEach { (d, label) ->
                                DropdownMenuItem({ Text(label) }, { dayMenu = false; apply(draft.copy(cloudRetentionDays = d)) })
                            }
                        }
                    }
                    HorizontalDivider(color = Fill)
                    SwitchRow("Smart Cloud Cleanup", draft.cloudSmartRetention) { if (canEdit) apply(draft.copy(cloudSmartRetention = it)) }
                    HorizontalDivider(color = Fill)
                    SwitchRow("Pause Uploads While Viewing Live", draft.cloudPauseOnLive) { if (canEdit) apply(draft.copy(cloudPauseOnLive = it)) }
                }
            }
        }
    }
}

@Composable
private fun UsageRow(title: String, used: Long, total: Long, subtitle: String) {
    val frac = if (total > 0L) (used.toFloat() / total.toFloat()).coerceIn(0f, 1f) else 0f
    Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 10.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            Text(title)
            Text("${formatBytes(used)} / ${formatBytes(total)}", color = Secondary, fontSize = 13.sp, fontFamily = FontFamily.Monospace)
        }
        LinearProgressIndicator(progress = { frac }, modifier = Modifier.fillMaxWidth())
        Text(subtitle, color = Secondary, fontSize = 12.sp)
    }
}
