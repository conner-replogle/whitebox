// The camera: video first, everything else out of its way
// (the iOS app's CameraScreen.swift).
package sh.whitebox.app.ui

import android.Manifest
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.KeyboardArrowDown
import androidx.compose.material.icons.filled.KeyboardArrowLeft
import androidx.compose.material.icons.filled.KeyboardArrowRight
import androidx.compose.material.icons.filled.KeyboardArrowUp
import androidx.compose.material.icons.filled.Mic
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.PhotoCamera
import androidx.compose.material.icons.filled.VisibilityOff
import androidx.compose.material.icons.outlined.CenterFocusStrong
import androidx.compose.material.icons.outlined.Contrast
import androidx.compose.material.icons.outlined.CropFree
import androidx.compose.material.icons.outlined.DarkMode
import androidx.compose.material.icons.outlined.Group
import androidx.compose.material.icons.outlined.GroupAdd
import androidx.compose.material.icons.outlined.LightMode
import androidx.compose.material.icons.outlined.Mic
import androidx.compose.material.icons.outlined.PhotoLibrary
import androidx.compose.material.icons.outlined.Settings
import androidx.compose.material.icons.outlined.Terminal
import androidx.compose.material.icons.outlined.VisibilityOff
import androidx.compose.material3.BadgedBox
import androidx.compose.material3.Badge
import androidx.compose.material3.Checkbox
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.scale
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.core.content.ContextCompat
import androidx.core.content.edit
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import sh.whitebox.app.LocalActivity
import sh.whitebox.app.WhiteboxApp
import sh.whitebox.app.model.CameraSession
import sh.whitebox.app.model.CameraSession.Mode
import sh.whitebox.app.model.CameraSession.Status
import sh.whitebox.app.model.Prefs
import sh.whitebox.kit.NightMode

private enum class Tab(val label: String) { LIVE("Live"), RECORDINGS("Recordings") }

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun CameraScreen(app: WhiteboxApp, session: CameraSession, onBack: () -> Unit) {
    val activity = LocalActivity.current
    val prefs = app.model.prefs
    val scope = rememberCoroutineScope()
    val haptics = LocalHapticFeedback.current
    var tab by remember { mutableStateOf(Tab.LIVE) }
    var fullscreen by remember { mutableStateOf(false) }
    var fill by remember { mutableStateOf(false) }
    var flash by remember { mutableStateOf(false) }
    var showDevices by remember { mutableStateOf(false) }
    var showPhotos by remember { mutableStateOf(false) }
    var showSettings by remember { mutableStateOf(false) }
    var showDevMode by remember { mutableStateOf(false) }
    var menu by remember { mutableStateOf(false) }
    var tagging by remember { mutableStateOf(prefs.getBoolean(Prefs.MOTION_TAGGING, true)) }

    DisposableEffect(session) {
        session.setWantsStream(true)
        // Its alerts aren't posted while its live view is on screen.
        app.alerts.watching = session.id
        onDispose {
            session.setWantsStream(false)
            if (app.alerts.watching == session.id) app.alerts.watching = null
        }
    }
    LaunchedEffect(tab) {
        if (tab == Tab.LIVE && session.mode == Mode.PLAYBACK) session.goLive()
        if (tab == Tab.RECORDINGS) session.refreshRecordings()
    }
    // Someone asks to join: show who.
    var pendingSeen by remember { mutableIntStateOf(session.pendingJoins.size) }
    LaunchedEffect(session.pendingJoins.size) {
        if (session.pendingJoins.size > pendingSeen) showDevices = true
        pendingSeen = session.pendingJoins.size
    }
    // Full screen: landscape, no system bars; the same video view stays mounted.
    DisposableEffect(fullscreen) {
        val controller = WindowCompat.getInsetsController(activity.window, activity.window.decorView)
        // This effect's value: by onDispose the state already holds the next one.
        val on = fullscreen
        if (on) {
            activity.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            controller.hide(WindowInsetsCompat.Type.systemBars())
        }
        onDispose {
            if (on) {
                activity.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
                controller.show(WindowInsetsCompat.Type.systemBars())
            }
        }
    }
    BackHandler(fullscreen) { fullscreen = false }

    val takePhoto: () -> Unit = {
        scope.launch {
            val image = session.snapshot()
            if (image == null) {
                session.notice = CameraSession.Notice("No picture yet. Try again once video is showing.", true)
                return@launch
            }
            flash = true
            haptics.performHapticFeedback(HapticFeedbackType.LongPress)
            launch {
                delay(150)
                flash = false
            }
            withContext(Dispatchers.IO) { app.photos.save(image, session.name) }
            session.notice = CameraSession.Notice("Photo saved in Whitebox.", false)
        }
    }

    Box(Modifier.fillMaxSize().background(Color.Black)) {
        Column(Modifier.fillMaxSize()) {
            if (!fullscreen) {
                Row(Modifier.fillMaxWidth().statusBarsPadding().height(56.dp), verticalAlignment = Alignment.CenterVertically) {
                    IconButton(onClick = onBack) { Icon(Icons.AutoMirrored.Filled.ArrowBack, "Back") }
                    Text(session.name, fontWeight = FontWeight.SemiBold, fontSize = 18.sp, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
                    IconButton(onClick = { showDevices = true }) {
                        val waiting = session.pendingJoins.size
                        BadgedBox(badge = { if (waiting > 0) Badge { Text("$waiting") } }) {
                            Icon(if (waiting > 0) Icons.Outlined.GroupAdd else Icons.Outlined.Group, if (waiting > 0) "Devices, $waiting waiting" else "Devices")
                        }
                    }
                    Box {
                        IconButton(onClick = { menu = true }) { Icon(Icons.Filled.MoreVert, "More") }
                        DropdownMenu(menu, { menu = false }) {
                            DropdownMenuItem(
                                { Text("Motion Tagging") },
                                {
                                    tagging = !tagging
                                    prefs.edit { putBoolean(Prefs.MOTION_TAGGING, tagging) }
                                },
                                leadingIcon = { Icon(Icons.Outlined.CropFree, null) },
                                trailingIcon = { Checkbox(tagging, null) },
                            )
                            session.state?.tracking?.let { tracking ->
                                DropdownMenuItem(
                                    { Text("Motion Tracking") }, { session.setTracking(!tracking) },
                                    leadingIcon = { Icon(Icons.Outlined.CenterFocusStrong, null) },
                                    trailingIcon = { Checkbox(tracking, null) },
                                )
                            }
                            DropdownMenuItem({ Text("Photos") }, { menu = false; showPhotos = true }, leadingIcon = { Icon(Icons.Outlined.PhotoLibrary, null) })
                            DropdownMenuItem({ Text("Settings") }, { menu = false; showSettings = true }, leadingIcon = { Icon(Icons.Outlined.Settings, null) })
                            if (session.isOwner) {
                                DropdownMenuItem(
                                    { Text("Developer Mode") }, { menu = false; showDevMode = true },
                                    leadingIcon = { Icon(Icons.Outlined.Terminal, null, tint = if (session.state?.devMode == true) Motion else Color.Unspecified) },
                                )
                            }
                        }
                    }
                }
            }
            VideoStage(
                session, tagging, fill, { fill = !fill }, fullscreen, { fullscreen = it }, flash, takePhoto,
                if (fullscreen) Modifier.fillMaxWidth().weight(1f) else Modifier.fillMaxWidth().aspectRatio(16f / 9f),
            )
            if (!fullscreen) {
                SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth().padding(start = 16.dp, end = 16.dp, top = 14.dp, bottom = 4.dp)) {
                    Tab.entries.forEachIndexed { i, t ->
                        SegmentedButton(
                            t == tab, { tab = t }, SegmentedButtonDefaults.itemShape(i, Tab.entries.size),
                            colors = SegmentedButtonDefaults.colors(activeContainerColor = Accent.copy(alpha = 0.3f), activeContentColor = Color.White),
                        ) { Text(t.label) }
                    }
                }
                Box(Modifier.fillMaxWidth().weight(1f).navigationBarsPadding()) {
                    when (tab) {
                        Tab.LIVE -> LivePanel(session, takePhoto)
                        Tab.RECORDINGS -> RecordingsPanel(session)
                    }
                }
            }
        }
        NoticeToast(session, Modifier.align(Alignment.BottomCenter).navigationBarsPadding())
    }
    if (showDevices) DevicesSheet(app, session) { showDevices = false }
    if (showPhotos) PhotosSheet(app) { showPhotos = false }
    if (showSettings) SettingsSheet(app) { showSettings = false }
    if (showDevMode) DeveloperModeSheet(session) { showDevMode = false }
}

@Composable
private fun LivePanel(session: CameraSession, takePhoto: () -> Unit) {
    val isPrivate = session.state?.privacy == true
    val live = session.status == Status.LIVE
    Column(Modifier.fillMaxSize().padding(horizontal = 24.dp), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(22.dp)) {
        Row(Modifier.fillMaxWidth().padding(top = 18.dp), horizontalArrangement = Arrangement.SpaceEvenly) {
            TalkButton(session, enabled = live)
            ControlButton(Icons.Filled.PhotoCamera, "Photo", enabled = live && !isPrivate, onClick = takePhoto)
            NightMenu(session, enabled = live)
            val on = session.state?.privacy == true
            ControlButton(if (on) Icons.Filled.VisibilityOff else Icons.Outlined.VisibilityOff, "Privacy", active = on, enabled = live && session.state != null) {
                session.setPrivacy(!on)
            }
        }
        if (session.state?.ptz != null && !isPrivate) {
            PtzPad(session, enabled = live)
            Text("Or swipe the picture to look around.", fontSize = 13.sp, color = Tertiary)
        }
        val s = session.stats
        if (s != null && live && !isPrivate) Text(Fmt.stats(s), fontSize = 11.sp, color = Tertiary)
    }
}

/** Hold to talk through the camera's speaker. */
@Composable
private fun TalkButton(session: CameraSession, enabled: Boolean) {
    val context = LocalContext.current
    val haptics = LocalHapticFeedback.current
    var pressed by remember { mutableStateOf(false) }
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (!granted) session.notice = CameraSession.Notice("Allow the microphone to talk through the camera.", true)
    }
    val isEnabled by rememberUpdatedState(enabled)
    Box(
        Modifier.scale(if (pressed) 0.94f else 1f).semantics { contentDescription = "Talk. Hold to speak through the camera" }
            .pointerInput(session) {
                detectTapGestures(onPress = {
                    if (!isEnabled) return@detectTapGestures
                    if (ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
                        ask.launch(Manifest.permission.RECORD_AUDIO)
                        return@detectTapGestures
                    }
                    pressed = true
                    haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                    session.talk(true)
                    tryAwaitRelease()
                    pressed = false
                    session.talk(false)
                })
            },
    ) {
        ControlButtonLabel(if (session.talking) Icons.Filled.Mic else Icons.Outlined.Mic, if (session.talking) "Talking" else "Hold to Talk", session.talking, enabled)
    }
}

@Composable
private fun NightMenu(session: CameraSession, enabled: Boolean) {
    var open by remember { mutableStateOf(false) }
    val mode = session.state?.night ?: NightMode.AUTO
    val (icon, label) = nightLook(mode)
    Box {
        ControlButton(icon, label, enabled = enabled) { open = true }
        DropdownMenu(open, { open = false }) {
            for (m in listOf(NightMode.AUTO, NightMode.DAY, NightMode.NIGHT)) {
                val (i, l) = nightLook(m)
                DropdownMenuItem(
                    { Text(if (m == NightMode.AUTO) "Automatic" else l) },
                    { open = false; session.setNight(m) },
                    leadingIcon = { Icon(i, null) },
                    trailingIcon = { if (m == mode) Box(Modifier.size(8.dp).clip(CircleShape).background(Accent)) },
                )
            }
        }
    }
}

private fun nightLook(m: NightMode): Pair<ImageVector, String> = when (m) {
    NightMode.AUTO -> Icons.Outlined.Contrast to "Auto"
    NightMode.DAY -> Icons.Outlined.LightMode to "Day"
    NightMode.NIGHT -> Icons.Outlined.DarkMode to "Night"
}

/** Pan and tilt (motor steps per press, as in the camera's own app); held, it repeats.
 *  The arrows don't mirror in right-to-left layouts: left pans the camera left. */
@Suppress("DEPRECATION")
@Composable
private fun PtzPad(session: CameraSession, enabled: Boolean) {
    Box(Modifier.size(150.dp).clip(CircleShape).background(Color.White.copy(alpha = 0.06f)), contentAlignment = Alignment.Center) {
        Column(horizontalAlignment = Alignment.CenterHorizontally) {
            PtzArrow(Icons.Filled.KeyboardArrowUp, "Tilt up", session, 0, 150, enabled)
            Row(verticalAlignment = Alignment.CenterVertically) {
                PtzArrow(Icons.Filled.KeyboardArrowLeft, "Pan left", session, -300, 0, enabled)
                Box(Modifier.size(50.dp), contentAlignment = Alignment.Center) {
                    Box(Modifier.size(18.dp).clip(CircleShape).background(Color.White.copy(alpha = 0.1f)))
                }
                PtzArrow(Icons.Filled.KeyboardArrowRight, "Pan right", session, 300, 0, enabled)
            }
            PtzArrow(Icons.Filled.KeyboardArrowDown, "Tilt down", session, 0, -150, enabled)
        }
    }
}

@Composable
private fun PtzArrow(icon: ImageVector, label: String, session: CameraSession, pan: Int, tilt: Int, enabled: Boolean) {
    val haptics = LocalHapticFeedback.current
    val isEnabled by rememberUpdatedState(enabled)
    Box(
        Modifier.size(50.dp).semantics { contentDescription = label }.pointerInput(session) {
            detectTapGestures(onPress = {
                if (!isEnabled) return@detectTapGestures
                coroutineScope {
                    val repeat = launch {
                        haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
                        session.ptz(pan, tilt)
                        delay(450)
                        while (true) {
                            session.ptz(pan, tilt)
                            delay(250)
                        }
                    }
                    tryAwaitRelease()
                    repeat.cancel()
                }
            })
        },
        contentAlignment = Alignment.Center,
    ) {
        Icon(icon, null, tint = if (enabled) Color.White else Tertiary, modifier = Modifier.size(28.dp))
    }
}
