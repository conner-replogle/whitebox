// Shared pieces: theme, the full-screen "sheet" every modal uses (the iOS
// app's .sheet), control buttons, the notice toast, QR codes and formatting.
package sh.whitebox.app.ui

import android.graphics.Bitmap
import android.text.format.DateFormat
import android.text.format.DateUtils
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.CheckCircle
import androidx.compose.material.icons.filled.Error
import androidx.compose.material3.CenterAlignedTopAppBar
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.FilterQuality
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import com.google.zxing.BarcodeFormat
import com.google.zxing.EncodeHintType
import com.google.zxing.qrcode.QRCodeWriter
import com.google.zxing.qrcode.decoder.ErrorCorrectionLevel
import kotlinx.coroutines.delay
import sh.whitebox.app.model.CameraSession
import sh.whitebox.app.webrtc.StreamStats
import java.util.Date

val Accent = Color(0xFF3D7BFF)
val Motion = Color(0xFFFF9F0A)
val Tag = Color(0xFF33F266)
val Secondary = Color(0xFF9A9AA0)
val Tertiary = Color(0xFF636366)
val Fill = Color.White.copy(alpha = 0.08f)

@Composable
fun WhiteboxTheme(content: @Composable () -> Unit) {
    MaterialTheme(
        colorScheme = darkColorScheme(
            primary = Accent,
            onPrimary = Color.White,
            background = Color.Black,
            surface = Color(0xFF111113),
            surfaceContainer = Color(0xFF1C1C1E),
            surfaceContainerHigh = Color(0xFF2C2C2E),
            onSurfaceVariant = Secondary,
        ),
    ) {
        // Text outside a Surface would otherwise default to black, on black.
        CompositionLocalProvider(LocalContentColor provides Color.White, content = content)
    }
}

/** A full-screen modal with a title bar: the iOS app's sheets. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun Sheet(
    title: String,
    onDismiss: () -> Unit,
    dismissLabel: String = "Done",
    dismissable: Boolean = true,
    leading: (@Composable () -> Unit)? = null,
    actions: @Composable () -> Unit = {},
    content: @Composable (PaddingValues) -> Unit,
) {
    Dialog(
        onDismissRequest = { if (dismissable) onDismiss() },
        properties = DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false, dismissOnClickOutside = false),
    ) {
        Scaffold(
            containerColor = Color.Black,
            topBar = {
                CenterAlignedTopAppBar(
                    title = { Text(title, fontWeight = FontWeight.SemiBold, fontSize = 17.sp) },
                    navigationIcon = { leading?.invoke() ?: TextButton(onClick = onDismiss) { Text(dismissLabel) } },
                    actions = {
                        actions()
                        if (leading != null) TextButton(onClick = onDismiss) { Text(dismissLabel) }
                    },
                    colors = TopAppBarDefaults.centerAlignedTopAppBarColors(containerColor = Color.Black),
                )
            },
        ) { content(it) }
    }
}

/** A titled group of rows, like an iOS form section. */
@Composable
fun Section(header: String? = null, footer: String? = null, footerColor: Color = Tertiary, content: @Composable ColumnScope.() -> Unit) {
    Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp)) {
        header?.let {
            Text(it.uppercase(), color = Secondary, fontSize = 12.sp, modifier = Modifier.padding(start = 12.dp, bottom = 6.dp))
        }
        Surface(shape = RoundedCornerShape(12.dp), color = MaterialTheme.colorScheme.surfaceContainer) {
            Column(Modifier.fillMaxWidth().padding(vertical = 4.dp), content = content)
        }
        footer?.let {
            Text(it, color = footerColor, fontSize = 12.sp, modifier = Modifier.padding(start = 12.dp, end = 12.dp, top = 6.dp))
        }
    }
}

/** A row whose switch the whole row toggles (an iOS Toggle row). */
@Composable
fun SwitchRow(label: String, checked: Boolean, onChange: (Boolean) -> Unit) {
    Row2(label, modifier = Modifier.clickable { onChange(!checked) }) { androidx.compose.material3.Switch(checked, onChange) }
}

@Composable
fun Row2(label: String, value: String? = null, modifier: Modifier = Modifier, trailing: (@Composable () -> Unit)? = null) {
    Row(modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(label, modifier = Modifier.weight(1f))
        value?.let { Text(it, color = Secondary) }
        trailing?.invoke()
    }
}

/** A round control under the video (Talk, Photo, Night, Privacy). */
@Composable
fun ControlButtonLabel(icon: ImageVector, label: String, active: Boolean = false, enabled: Boolean = true) {
    Column(horizontalAlignment = Alignment.CenterHorizontally, modifier = Modifier.alpha(if (enabled) 1f else 0.4f)) {
        Box(
            Modifier.size(62.dp).clip(CircleShape).background(if (active) Accent else Color.White.copy(alpha = 0.1f)),
            contentAlignment = Alignment.Center,
        ) {
            Icon(icon, contentDescription = null, tint = Color.White, modifier = Modifier.size(26.dp))
        }
        Spacer(Modifier.height(8.dp))
        Text(label, fontSize = 12.sp, color = Secondary)
    }
}

@Composable
fun ControlButton(icon: ImageVector, label: String, active: Boolean = false, enabled: Boolean = true, onClick: () -> Unit) {
    Box(Modifier.clip(RoundedCornerShape(12.dp)).clickable(enabled = enabled, onClick = onClick).semantics { contentDescription = label }) {
        ControlButtonLabel(icon, label, active, enabled)
    }
}

/** A small round button over the video. */
@Composable
fun OverlayButton(icon: ImageVector, label: String, onClick: () -> Unit) {
    Box(
        Modifier.size(34.dp).clip(CircleShape).background(Color.Black.copy(alpha = 0.45f)).clickable(onClick = onClick)
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) {
        Icon(icon, contentDescription = null, tint = Color.White, modifier = Modifier.size(18.dp))
    }
}

@Composable
fun Capsule(color: Color = Color.Black.copy(alpha = 0.5f), modifier: Modifier = Modifier, content: @Composable () -> Unit) {
    Row(
        modifier.clip(RoundedCornerShape(50)).background(color).padding(horizontal = 8.dp, vertical = 4.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(5.dp),
    ) { content() }
}

@Composable
fun SafetyCode(code: String) {
    Text(
        sh.whitebox.kit.Trust.formatSafety(code),
        fontFamily = FontFamily.Monospace,
        fontWeight = FontWeight.SemiBold,
        fontSize = 38.sp,
        modifier = Modifier.clip(RoundedCornerShape(16.dp)).background(Fill).padding(horizontal = 24.dp, vertical = 14.dp)
            .semantics { contentDescription = "Safety code ${code.toList().joinToString(" ")}" },
    )
}

/** A QR code on white (black modules), drawn with ZXing. */
@Composable
fun QrCode(text: String, modifier: Modifier = Modifier, correction: ErrorCorrectionLevel = ErrorCorrectionLevel.M, label: String = "QR code") {
    val bmp = remember(text, correction) { renderQr(text, correction) }
    Box(modifier.clip(RoundedCornerShape(22.dp)).background(Color.White).padding(18.dp)) {
        Image(
            bmp.asImageBitmap(), contentDescription = label, contentScale = ContentScale.Fit,
            filterQuality = FilterQuality.None, modifier = Modifier.fillMaxWidth().aspectRatio(1f),
        )
    }
}

fun renderQr(text: String, correction: ErrorCorrectionLevel): Bitmap {
    val m = QRCodeWriter().encode(text, BarcodeFormat.QR_CODE, 0, 0, mapOf(EncodeHintType.ERROR_CORRECTION to correction, EncodeHintType.MARGIN to 0))
    val bmp = Bitmap.createBitmap(m.width, m.height, Bitmap.Config.ARGB_8888)
    for (y in 0 until m.height) for (x in 0 until m.width) bmp.setPixel(x, y, if (m[x, y]) 0xff000000.toInt() else 0xffffffff.toInt())
    return bmp
}

/** The session's notice, at the bottom, for 2.5 s. */
@Composable
fun NoticeToast(session: CameraSession, modifier: Modifier = Modifier) {
    val n = session.notice
    LaunchedEffect(n?.id) {
        if (n == null) return@LaunchedEffect
        delay(2_500)
        if (session.notice?.id == n.id) session.notice = null
    }
    AnimatedVisibility(n != null, modifier = modifier, enter = slideInVertically { it } + fadeIn(), exit = slideOutVertically { it } + fadeOut()) {
        val shown = n ?: return@AnimatedVisibility
        Row(
            Modifier.padding(24.dp).clip(RoundedCornerShape(50)).background(Color(0xEE2C2C2E)).clickable { session.notice = null }
                .padding(horizontal = 16.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(if (shown.isError) Icons.Filled.Error else Icons.Filled.CheckCircle, null, tint = if (shown.isError) Color(0xFFFF6961) else Color(0xFF30D158))
            Spacer(Modifier.width(8.dp))
            Text(shown.text, fontSize = 15.sp, fontWeight = FontWeight.Medium)
        }
    }
}

object Fmt {
    /** With seconds, in the phone's 12/24-hour style. */
    fun clock(context: android.content.Context, ms: Double): String =
        java.text.SimpleDateFormat(if (DateFormat.is24HourFormat(context)) "HH:mm:ss" else "h:mm:ss a", java.util.Locale.getDefault()).format(Date(ms.toLong()))

    fun time(context: android.content.Context, ms: Long): String = DateFormat.getTimeFormat(context).format(Date(ms))

    fun date(context: android.content.Context, ms: Long): String = DateFormat.getMediumDateFormat(context).format(Date(ms))

    fun duration(ms: Long): String {
        val s = (ms / 1000).toInt()
        return if (s < 60) "${maxOf(1, s)}s" else "${s / 60}m ${s % 60}s"
    }

    fun relative(ms: Long): String = DateUtils.getRelativeTimeSpanString(ms, System.currentTimeMillis(), DateUtils.MINUTE_IN_MILLIS).toString()

    fun stats(s: StreamStats): String {
        val res = s.height?.let { "${it}p" } ?: ""
        val rate = if (s.kbps >= 1000) "%.1f Mbps".format(s.kbps / 1000) else "${s.kbps.toInt()} kbps"
        return "$res · ${Math.round(s.fps)} fps · $rate · end-to-end encrypted"
    }
}

@Composable
fun rememberContext() = LocalContext.current
