// First run, scanning and pasting invites, and joining a camera
// (the iOS app's Pairing.swift).
package sh.whitebox.app.ui

import android.Manifest
import android.content.ClipboardManager
import android.content.Context
import android.content.pm.PackageManager
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.ImageProxy
import androidx.camera.core.Preview
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Error
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material.icons.outlined.AddCircleOutline
import androidx.compose.material.icons.outlined.ContentPaste
import androidx.compose.material.icons.outlined.PendingActions
import androidx.compose.material.icons.outlined.QrCodeScanner
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ColorFilter
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalLifecycleOwner
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.content.ContextCompat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import sh.whitebox.app.R
import sh.whitebox.app.WhiteboxApp
import sh.whitebox.app.model.PairingFlow
import sh.whitebox.kit.DeviceRole
import sh.whitebox.kit.WhiteboxLink
import java.util.concurrent.Executors

/** First run: name the phone, then set up a camera (show it a code) or join
 *  one with an owner's invite. */
@Composable
fun Onboarding(app: WhiteboxApp) {
    val model = app.model
    var settingUp by remember { mutableStateOf(false) }
    var scanning by remember { mutableStateOf(false) }
    var pasting by remember { mutableStateOf(false) }
    Column(
        Modifier.fillMaxSize().statusBarsPadding().navigationBarsPadding().imePadding(),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Spacer(Modifier.weight(1f))
        Image(
            painterResource(R.drawable.ic_logo), contentDescription = null,
            colorFilter = ColorFilter.tint(Color.White), modifier = Modifier.height(72.dp),
        )
        Spacer(Modifier.height(22.dp))
        Text("Whitebox", fontSize = 34.sp, fontWeight = FontWeight.Bold)
        Text(
            "Your camera, end-to-end encrypted. Only phones you approve can watch it or control it.",
            color = Secondary, textAlign = TextAlign.Center, modifier = Modifier.padding(horizontal = 32.dp, vertical = 8.dp),
        )
        Spacer(Modifier.weight(1f))
        Column(Modifier.fillMaxWidth().padding(horizontal = 24.dp)) {
            Text("This phone's name", fontSize = 13.sp, color = Secondary)
            Spacer(Modifier.height(6.dp))
            TextField(
                value = model.deviceName, onValueChange = model::updateDeviceName, singleLine = true,
                keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
                shape = RoundedCornerShape(12.dp),
                colors = TextFieldDefaults.colors(focusedIndicatorColor = Color.Transparent, unfocusedIndicatorColor = Color.Transparent),
                modifier = Modifier.fillMaxWidth(),
            )
        }
        Spacer(Modifier.height(20.dp))
        AddCameraButtons(Modifier.padding(horizontal = 24.dp), { settingUp = true }, { scanning = true }, { pasting = true })
        Text(
            "Already have a camera set up by someone else? Ask its owner for an invite.",
            fontSize = 13.sp, color = Tertiary, textAlign = TextAlign.Center, modifier = Modifier.padding(horizontal = 32.dp, vertical = 20.dp),
        )
    }
    if (settingUp) SetupSheet(app) { settingUp = false }
    if (scanning) ScanSheet(app) { scanning = false }
    if (pasting) PasteLinkSheet(app) { pasting = false }
}

@Composable
fun AddCameraButtons(modifier: Modifier = Modifier, setUp: () -> Unit, scan: () -> Unit, paste: () -> Unit) {
    Column(modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Button(onClick = setUp, modifier = Modifier.fillMaxWidth().height(52.dp), shape = RoundedCornerShape(14.dp)) {
            Icon(Icons.Outlined.AddCircleOutline, null)
            Spacer(Modifier.width(8.dp))
            Text("Set Up a Camera", fontSize = 17.sp)
        }
        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            OutlinedButton(onClick = scan, modifier = Modifier.weight(1f).height(50.dp), shape = RoundedCornerShape(14.dp)) {
                Icon(Icons.Outlined.QrCodeScanner, null)
                Spacer(Modifier.width(6.dp))
                Text("Scan Invite")
            }
            OutlinedButton(onClick = paste, modifier = Modifier.weight(1f).height(50.dp), shape = RoundedCornerShape(14.dp)) {
                Icon(Icons.Outlined.ContentPaste, null)
                Spacer(Modifier.width(6.dp))
                Text("Paste Invite")
            }
        }
    }
}

@Composable
fun ScanSheet(app: WhiteboxApp, onDismiss: () -> Unit) {
    var invalid by remember { mutableStateOf(false) }
    Sheet("Scan Invite", onDismiss, dismissLabel = "Cancel") { pad ->
        Box(Modifier.fillMaxSize().padding(pad)) {
            QrScanner(Modifier.fillMaxSize()) { text ->
                val link = WhiteboxLink.parse(text)
                if (link != null) {
                    onDismiss()
                    app.model.pendingLink = link
                } else {
                    invalid = true
                }
            }
            Box(
                Modifier.size(250.dp).align(Alignment.Center)
                    .border(BorderStroke(3.dp, Color.White.copy(alpha = 0.85f)), RoundedCornerShape(28.dp)),
            )
            Text(
                if (invalid) "That isn't a Whitebox invite." else "Point at the invite on the owner's phone",
                fontWeight = FontWeight.Medium,
                modifier = Modifier.align(Alignment.BottomCenter).padding(bottom = 40.dp).clip(RoundedCornerShape(50))
                    .background(Color(0xCC1C1C1E)).padding(horizontal = 16.dp, vertical = 10.dp),
            )
        }
    }
}

/** QR scanning with CameraX frames decoded by ZXing. */
@Composable
fun QrScanner(modifier: Modifier = Modifier, onCode: (String) -> Unit) {
    val context = LocalContext.current
    val owner = LocalLifecycleOwner.current
    var granted by remember {
        mutableStateOf(ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED)
    }
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted = it }
    LaunchedEffect(Unit) { if (!granted) ask.launch(Manifest.permission.CAMERA) }
    if (!granted) {
        Box(modifier, contentAlignment = Alignment.Center) {
            Text("Allow camera access to scan codes, or use Paste Invite instead.", color = Secondary, textAlign = TextAlign.Center, modifier = Modifier.padding(32.dp))
        }
        return
    }
    val latest by rememberUpdatedState(onCode)
    val executor = remember { Executors.newSingleThreadExecutor() }
    var provider by remember { mutableStateOf<ProcessCameraProvider?>(null) }
    DisposableEffect(Unit) {
        onDispose {
            provider?.unbindAll()
            executor.shutdown()
        }
    }
    AndroidView(modifier = modifier, factory = { ctx ->
        val view = PreviewView(ctx)
        val future = ProcessCameraProvider.getInstance(ctx)
        future.addListener({
            val p = future.get()
            provider = p
            val preview = Preview.Builder().build().also { it.setSurfaceProvider(view.surfaceProvider) }
            val analysis = ImageAnalysis.Builder().setBackpressureStrategy(ImageAnalysis.STRATEGY_KEEP_ONLY_LATEST).build()
            var last: String? = null
            analysis.setAnalyzer(executor, QrAnalyzer { text ->
                ContextCompat.getMainExecutor(ctx).execute {
                    if (text != last) {
                        last = text
                        latest(text)
                    }
                }
            })
            runCatching {
                p.unbindAll()
                p.bindToLifecycle(owner, CameraSelector.DEFAULT_BACK_CAMERA, preview, analysis)
            }
        }, ContextCompat.getMainExecutor(ctx))
        view
    })
}

private class QrAnalyzer(private val onCode: (String) -> Unit) : ImageAnalysis.Analyzer {
    private val reader = QRCodeReader()
    private val hints = mapOf(DecodeHintType.TRY_HARDER to true)

    override fun analyze(image: ImageProxy) {
        try {
            val plane = image.planes[0]
            val buf = plane.buffer
            val data = ByteArray(buf.remaining()).also { buf.get(it) }
            val source = PlanarYUVLuminanceSource(data, plane.rowStride, image.height, 0, 0, image.width, image.height, false)
            onCode(reader.decode(BinaryBitmap(HybridBinarizer(source)), hints).text)
        } catch (_: ReaderException) {
        } catch (_: RuntimeException) {
        } finally {
            reader.reset()
            image.close()
        }
    }
}

@Composable
fun PasteLinkSheet(app: WhiteboxApp, onDismiss: () -> Unit) {
    val context = LocalContext.current
    var text by remember {
        val clip = (context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager).primaryClip
        val s = clip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(context)?.toString() ?: ""
        mutableStateOf(if (WhiteboxLink.parse(s) != null) s else "")
    }
    val link = WhiteboxLink.parse(text)
    Sheet("Paste Invite", onDismiss, dismissLabel = "Cancel", leading = { TextButton(onClick = onDismiss) { Text("Cancel") } }, actions = {
        TextButton(enabled = link != null, onClick = {
            onDismiss()
            app.model.pendingLink = link
        }) { Text("Continue") }
    }) { pad ->
        Column(Modifier.padding(pad).padding(16.dp).imePadding()) {
            OutlinedTextField(
                value = text, onValueChange = { text = it }, placeholder = { Text("whitebox://…") },
                textStyle = androidx.compose.ui.text.TextStyle(fontFamily = FontFamily.Monospace, fontSize = 13.sp),
                minLines = 3, maxLines = 8, modifier = Modifier.fillMaxWidth(),
            )
            Text(
                if (text.isEmpty() || link != null) "The whitebox://join link the owner shared." else "That isn't a valid Whitebox invite.",
                fontSize = 12.sp, color = if (text.isEmpty() || link != null) Tertiary else Color(0xFFFF6961), modifier = Modifier.padding(top = 6.dp, start = 4.dp),
            )
        }
    }
}

/** Asks to join the camera an invite names, and waits for an owner. */
@Composable
fun PairingSheet(app: WhiteboxApp, link: WhiteboxLink, onDismiss: () -> Unit) {
    val model = app.model
    val flow = remember(link) {
        val keys = model.keys
        val device = model.deviceInfo
        if (keys == null || device == null) null else PairingFlow(link, keys, device).also { it.start() }
    }
    DisposableEffect(flow) { onDispose { flow?.stop() } }
    val close = {
        flow?.stop()
        onDismiss()
    }
    Sheet("Join Camera", close, dismissLabel = "Cancel", dismissable = false) { pad ->
        Column(
            Modifier.fillMaxSize().padding(pad).padding(24.dp),
            verticalArrangement = Arrangement.spacedBy(20.dp, Alignment.CenterVertically),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            when (val phase = flow?.phase ?: PairingFlow.Phase.Connecting) {
                PairingFlow.Phase.Connecting, PairingFlow.Phase.Waiting -> {
                    CircularProgressIndicator()
                    Text("Asking ${link.name}…", fontWeight = FontWeight.SemiBold, fontSize = 17.sp)
                }
                is PairingFlow.Phase.Approval -> {
                    Icon(Icons.Outlined.PendingActions, null, tint = Accent, modifier = Modifier.size(48.dp))
                    Text("Waiting for approval", fontWeight = FontWeight.Bold, fontSize = 22.sp)
                    Text(
                        "${link.invitedBy ?: "The owner"} needs to approve this phone. Check that this code matches the one on their screen.",
                        color = Secondary, textAlign = TextAlign.Center,
                    )
                    SafetyCode(phase.safety)
                    if (phase.safety != flow?.localSafety) {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Icon(Icons.Filled.Warning, null, tint = Color(0xFFFF6961))
                            Spacer(Modifier.width(6.dp))
                            Text("This code doesn't match what this phone expects. Cancel.", color = Color(0xFFFF6961))
                        }
                    }
                }
                is PairingFlow.Phase.Paired -> {
                    Icon(Icons.Filled.CheckCircle, null, tint = Color(0xFF30D158), modifier = Modifier.size(60.dp))
                    Text(
                        if (phase.camera.role == DeviceRole.OWNER) "You own ${phase.camera.camera.name}" else "Joined ${phase.camera.camera.name}",
                        fontWeight = FontWeight.Bold, fontSize = 22.sp, textAlign = TextAlign.Center,
                    )
                    Text("Video, photos and controls are encrypted between the camera and this phone.", color = Secondary, textAlign = TextAlign.Center)
                    Button(onClick = {
                        onDismiss()
                        model.add(phase.camera)
                    }, modifier = Modifier.fillMaxWidth().height(52.dp), shape = RoundedCornerShape(14.dp)) { Text("Open Live View", fontSize = 17.sp) }
                }
                is PairingFlow.Phase.Failed -> {
                    Icon(Icons.Filled.Error, null, tint = Color(0xFFFF6961), modifier = Modifier.size(52.dp))
                    Text("Couldn't join", fontWeight = FontWeight.Bold, fontSize = 22.sp)
                    Text(phase.message, color = Secondary, textAlign = TextAlign.Center)
                    OutlinedButton(onClick = close) { Text("Close") }
                }
            }
        }
    }
}
