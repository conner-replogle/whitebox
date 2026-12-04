// Cameras on this phone. With one camera the app opens straight past this
// (the iOS app's HomeView.swift).
package sh.whitebox.app.ui

import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.outlined.AddCircleOutline
import androidx.compose.material.icons.outlined.ContentPaste
import androidx.compose.material.icons.outlined.PersonAdd
import androidx.compose.material.icons.outlined.PhotoLibrary
import androidx.compose.material.icons.outlined.QrCodeScanner
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LargeTopAppBar
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ColorFilter
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import sh.whitebox.app.R
import sh.whitebox.app.WhiteboxApp
import sh.whitebox.app.model.CameraSession

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun Home(app: WhiteboxApp) {
    val model = app.model
    var settingUp by remember { mutableStateOf(false) }
    var scanning by remember { mutableStateOf(false) }
    var pasting by remember { mutableStateOf(false) }
    var showPhotos by remember { mutableStateOf(false) }
    var showSettings by remember { mutableStateOf(false) }
    var menu by remember { mutableStateOf(false) }
    Scaffold(
        containerColor = Color.Black,
        topBar = {
            LargeTopAppBar(
                title = { Text("Cameras", fontWeight = FontWeight.Bold) },
                navigationIcon = { IconButton(onClick = { showSettings = true }) { Icon(Icons.Outlined.Settings, "Settings") } },
                actions = {
                    IconButton(onClick = { showPhotos = true }) { Icon(Icons.Outlined.PhotoLibrary, "Photos") }
                    Box {
                        IconButton(onClick = { menu = true }) { Icon(Icons.Filled.Add, "Add camera") }
                        DropdownMenu(menu, { menu = false }) {
                            DropdownMenuItem({ Text("Set Up a Camera") }, { menu = false; settingUp = true }, leadingIcon = { Icon(Icons.Outlined.AddCircleOutline, null) })
                            DropdownMenuItem({ Text("Scan Invite") }, { menu = false; scanning = true }, leadingIcon = { Icon(Icons.Outlined.QrCodeScanner, null) })
                            DropdownMenuItem({ Text("Paste Invite") }, { menu = false; pasting = true }, leadingIcon = { Icon(Icons.Outlined.ContentPaste, null) })
                        }
                    }
                },
                colors = TopAppBarDefaults.largeTopAppBarColors(containerColor = Color.Black),
            )
        },
    ) { pad ->
        LazyColumn(Modifier.fillMaxSize().padding(pad).padding(horizontal = 16.dp)) {
            item {
                Surface(shape = RoundedCornerShape(12.dp), color = MaterialTheme.colorScheme.surfaceContainer) {
                    Column {
                        model.cameras.forEach { cam ->
                            model.session(cam.id)?.let { s -> CameraRow(s) { model.path = listOf(cam.id) } }
                        }
                    }
                }
            }
        }
    }
    if (settingUp) SetupSheet(app) { settingUp = false }
    if (scanning) ScanSheet(app) { scanning = false }
    if (pasting) PasteLinkSheet(app) { pasting = false }
    if (showPhotos) PhotosSheet(app) { showPhotos = false }
    if (showSettings) SettingsSheet(app) { showSettings = false }
}

@Composable
private fun CameraRow(session: CameraSession, onClick: () -> Unit) {
    val online = session.online
    val dot = when (online) {
        true -> if (session.motion) Motion else Color(0xFF30D158)
        false -> Color(0xFFFF453A)
        null -> Color.Gray
    }
    val status = when (online) {
        true -> if (session.motion) "Motion now" else "Online"
        false -> "Offline"
        null -> "Connecting…"
    }
    Row(Modifier.fillMaxWidth().clickable(onClick = onClick).padding(horizontal = 16.dp, vertical = 12.dp), verticalAlignment = Alignment.CenterVertically) {
        Box(Modifier.size(44.dp).clip(RoundedCornerShape(10.dp)).background(Fill), contentAlignment = Alignment.Center) {
            Image(painterResource(R.drawable.ic_logo), null, colorFilter = ColorFilter.tint(Color.White), modifier = Modifier.height(22.dp))
        }
        Spacer(Modifier.width(14.dp))
        Column(Modifier.weight(1f)) {
            Text(session.name, fontWeight = FontWeight.SemiBold, fontSize = 17.sp)
            Row(verticalAlignment = Alignment.CenterVertically) {
                Box(Modifier.size(7.dp).clip(CircleShape).background(dot))
                Spacer(Modifier.width(6.dp))
                Text(status, color = Secondary, fontSize = 15.sp)
            }
        }
        if (session.pendingJoins.isNotEmpty()) {
            Capsule(Motion.copy(alpha = 0.2f)) {
                Icon(Icons.Outlined.PersonAdd, "${session.pendingJoins.size} waiting for approval", tint = Motion, modifier = Modifier.size(14.dp))
                Text("${session.pendingJoins.size}", color = Motion, fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
            }
        }
    }
}
