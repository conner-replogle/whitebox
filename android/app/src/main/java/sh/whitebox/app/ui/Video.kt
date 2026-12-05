// The video surface and what is drawn over it: motion tags, privacy cover,
// the scrub preview, status, badges (the iOS app's VideoView.swift,
// MotionTags.swift and the stage in CameraScreen.swift).
package sh.whitebox.app.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.scaleOut
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.automirrored.filled.DirectionsWalk
import androidx.compose.material.icons.filled.Fullscreen
import androidx.compose.material.icons.filled.History
import androidx.compose.material.icons.filled.PhotoCamera
import androidx.compose.material.icons.filled.VisibilityOff
import androidx.compose.material.icons.automirrored.filled.VolumeOff
import androidx.compose.material.icons.automirrored.filled.VolumeUp
import androidx.compose.material.icons.outlined.Visibility
import androidx.compose.material.icons.outlined.WifiOff
import androidx.compose.material.icons.outlined.Warning
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import kotlinx.coroutines.delay
import org.webrtc.RendererCommon
import org.webrtc.SurfaceViewRenderer
import sh.whitebox.app.model.CameraSession
import sh.whitebox.app.model.CameraSession.Mode
import sh.whitebox.app.model.CameraSession.Status
import sh.whitebox.app.webrtc.Peer
import sh.whitebox.app.webrtc.Rtc
import sh.whitebox.kit.MotionBox
import kotlin.math.abs

/** A WebRTC track on a SurfaceViewRenderer. One view shows live or recorded
 *  video and moves between the two tracks, keeping the last picture until the
 *  other track's first frame, so switching never flashes black. */
@Composable
fun VideoView(peer: Peer?, playback: Boolean, fill: Boolean, modifier: Modifier = Modifier) {
    val bound = remember { arrayOfNulls<Any>(2) } // [peer, playback]
    AndroidView(
        modifier = modifier,
        factory = { ctx ->
            SurfaceViewRenderer(ctx).apply {
                init(Rtc.egl.eglBaseContext, null)
                setEnableHardwareScaler(true)
            }
        },
        update = { v ->
            v.setScalingType(if (fill) RendererCommon.ScalingType.SCALE_ASPECT_FILL else RendererCommon.ScalingType.SCALE_ASPECT_FIT)
            val was = bound[0] as Peer?
            if (was !== peer) was?.detach(v)
            if (was !== peer || bound[1] != playback) peer?.attach(v, playback)
            bound[0] = peer
            bound[1] = playback
        },
        onRelease = { v ->
            (bound[0] as Peer?)?.detach(v)
            v.release()
        },
    )
}

/** Live and recorded video, and everything drawn over them. Swipe to pan and
 *  tilt; double-tap to fill. */
@Composable
fun VideoStage(
    session: CameraSession,
    tagging: Boolean,
    fill: Boolean,
    onFill: () -> Unit,
    fullscreen: Boolean,
    onFullscreen: (Boolean) -> Unit,
    flash: Boolean,
    takePhoto: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val privacy = session.state?.privacy == true
    val canPtz by rememberUpdatedState(session.mode == Mode.LIVE && session.state?.ptz != null && !privacy)
    val toggleFill by rememberUpdatedState(onFill)
    Box(
        modifier.background(Color.Black)
            .pointerInput(Unit) { detectTapGestures(onDoubleTap = { toggleFill() }) }
            .pointerInput(session) {
                var total = Offset.Zero
                detectDragGestures(
                    onDragStart = { total = Offset.Zero },
                    onDragEnd = {
                        if (!canPtz) return@detectDragGestures
                        // Swipe the picture where you want to look: drag right pans left.
                        val pan = (-total.x / density * 3).toInt()
                        val tilt = (total.y / density * 2).toInt()
                        if (abs(pan) > 40 || abs(tilt) > 40) session.ptz(pan, tilt)
                    },
                ) { change, amount ->
                    change.consume()
                    total += amount
                }
            },
    ) {
        VideoView(session.peer, session.mode == Mode.PLAYBACK, fill, Modifier.fillMaxSize())
        if (tagging && session.mode == Mode.LIVE && session.status == Status.LIVE && !privacy) {
            MotionTags(session.motionBoxes, fill, Modifier.fillMaxSize())
        }
        AnimatedVisibility(privacy && session.mode == Mode.LIVE && session.status == Status.LIVE, enter = fadeIn(), exit = fadeOut()) {
            PrivacyCover(session)
        }
        session.scrub?.let { ScrubPreview(session, it.timeMs, it.within, fill) }
        AnimatedVisibility(session.status != Status.LIVE, enter = fadeIn(), exit = fadeOut()) { StatusOverlay(session) }
        if (flash) Box(Modifier.fillMaxSize().background(Color.White.copy(alpha = 0.6f)))
        Overlays(session, fullscreen, onFullscreen, takePhoto)
    }
}

@Composable
private fun BoxScope.Overlays(session: CameraSession, fullscreen: Boolean, onFullscreen: (Boolean) -> Unit, takePhoto: () -> Unit) {
    Column(Modifier.matchParentSize().padding(10.dp)) {
        Row(verticalAlignment = Alignment.Top) {
            if (fullscreen) {
                OverlayButton(Icons.Filled.Close, "Close") { onFullscreen(false) }
                Spacer(Modifier.width(8.dp))
            }
            ModeBadge(session)
            Spacer(Modifier.weight(1f))
            AnimatedVisibility(session.motion, enter = scaleIn() + fadeIn(), exit = scaleOut() + fadeOut()) {
                Capsule(Motion.copy(alpha = 0.9f)) {
                    Icon(Icons.AutoMirrored.Filled.DirectionsWalk, null, tint = Color.Black, modifier = Modifier.size(14.dp))
                    Text("Motion", color = Color.Black, fontSize = 12.sp, fontWeight = FontWeight.SemiBold)
                }
            }
            if (fullscreen) {
                Spacer(Modifier.width(8.dp))
                OverlayButton(Icons.Filled.PhotoCamera, "Take photo", takePhoto)
            }
        }
        Spacer(Modifier.weight(1f))
        Row(verticalAlignment = Alignment.Bottom, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            val v = session.viewers
            if (v != null && v.live + v.playback > 1) {
                Capsule(Color.Black.copy(alpha = 0.45f)) {
                    Icon(Icons.Outlined.Visibility, "${v.live + v.playback} viewers", modifier = Modifier.size(12.dp))
                    Text("${v.live + v.playback}", fontSize = 11.sp, fontWeight = FontWeight.Medium)
                }
            }
            Spacer(Modifier.weight(1f))
            OverlayButton(if (session.soundOn) Icons.AutoMirrored.Filled.VolumeUp else Icons.AutoMirrored.Filled.VolumeOff, if (session.soundOn) "Mute" else "Unmute") {
                session.setSound(!session.soundOn)
            }
            if (!fullscreen) OverlayButton(Icons.Filled.Fullscreen, "Full screen") { onFullscreen(true) }
        }
    }
}

@Composable
private fun ModeBadge(session: CameraSession) {
    if (session.status != Status.LIVE) return
    val context = LocalContext.current
    val now by produceState(System.currentTimeMillis()) {
        while (true) {
            delay(1_000)
            value = System.currentTimeMillis()
        }
    }
    Capsule {
        when {
            session.mode == Mode.LIVE && session.state?.privacy == true -> {
                Icon(Icons.Filled.VisibilityOff, null, modifier = Modifier.size(13.dp))
                Text("PRIVATE", fontSize = 12.sp, fontWeight = FontWeight.Bold)
            }
            session.mode == Mode.LIVE -> {
                Box(Modifier.size(7.dp).clip(CircleShape).background(Color.Red))
                Text("LIVE", fontSize = 12.sp, fontWeight = FontWeight.Bold)
            }
            else -> {
                Icon(Icons.Filled.History, null, modifier = Modifier.size(13.dp))
                Text(session.playback?.let { Fmt.clock(context, it.position(now)) } ?: "Playback", fontSize = 12.sp, fontWeight = FontWeight.Bold)
            }
        }
    }
}

@Composable
private fun StatusOverlay(session: CameraSession) {
    Column(
        Modifier.fillMaxSize().background(Color.Black.copy(alpha = 0.55f)),
        verticalArrangement = Arrangement.spacedBy(10.dp, Alignment.CenterVertically),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        when (session.status) {
            Status.OFFLINE -> Icon(Icons.Outlined.WifiOff, null, modifier = Modifier.size(28.dp))
            Status.FAILED -> Icon(Icons.Outlined.Warning, null, modifier = Modifier.size(28.dp))
            else -> CircularProgressIndicator(color = Color.White, modifier = Modifier.size(28.dp), strokeWidth = 2.5.dp)
        }
        session.message?.let {
            Text(it, fontSize = 13.sp, textAlign = TextAlign.Center, color = Color.White.copy(alpha = 0.85f), modifier = Modifier.padding(horizontal = 32.dp))
        }
        if (session.status == Status.FAILED || session.status == Status.OFFLINE) {
            OutlinedButton(onClick = { session.retryNow() }) { Text("Retry") }
        }
    }
}

/** Over the live picture while privacy mode is on. */
@Composable
private fun PrivacyCover(session: CameraSession) {
    Column(
        Modifier.fillMaxSize().background(Color.Black),
        verticalArrangement = Arrangement.spacedBy(10.dp, Alignment.CenterVertically),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Icon(Icons.Filled.VisibilityOff, null, modifier = Modifier.size(30.dp))
        Text("Privacy Mode", fontWeight = FontWeight.SemiBold, fontSize = 17.sp)
        Text(
            "The camera isn't watching, listening, recording or sending alerts.",
            fontSize = 13.sp, textAlign = TextAlign.Center, color = Color.White.copy(alpha = 0.75f), modifier = Modifier.padding(horizontal = 32.dp),
        )
        OutlinedButton(onClick = { session.setPrivacy(false) }) { Text("Turn Off", color = Color.White) }
    }
}

/** The picture nearest the time under a finger scrubbing the filmstrip. */
@Composable
private fun ScrubPreview(session: CameraSession, timeMs: Double, within: Double, fill: Boolean) {
    val context = LocalContext.current
    @Suppress("UNUSED_VARIABLE") val version = session.thumbsVersion
    Box(Modifier.fillMaxSize().background(Color.Black)) {
        val th = session.thumbs.nearest(maxOf(0.0, timeMs).toLong(), within.toLong())
        val img = th?.let { session.thumbs.full(it) }
        if (img != null) {
            Image(img.asImageBitmap(), null, contentScale = if (fill) ContentScale.Crop else ContentScale.Fit, modifier = Modifier.fillMaxSize())
        } else {
            CircularProgressIndicator(Modifier.align(Alignment.Center))
        }
        Text(
            Fmt.clock(context, timeMs), fontSize = 15.sp, fontWeight = FontWeight.SemiBold,
            modifier = Modifier.align(Alignment.BottomCenter).padding(bottom = 10.dp).clip(CircleShape)
                .background(Color.Black.copy(alpha = 0.6f)).padding(horizontal = 10.dp, vertical = 4.dp),
        )
    }
}

/** Motion tagging: a box around each moving thing, drawn over the live
 *  picture. The camera finds the boxes (in fractions of its full 16:9 frame);
 *  this maps them onto the picture as it is shown, letterboxed (fit) or
 *  cropped (fill). */
@Composable
fun MotionTags(boxes: List<MotionBox>, fill: Boolean, modifier: Modifier = Modifier, aspect: Float = 16f / 9f) {
    val color by animateColorAsState(Tag, label = "tag")
    Canvas(modifier) {
        val video = videoRect(size, aspect, fill)
        val pad = 4.dp.toPx()
        clipRect(0f, 0f, size.width, size.height) {
            for (b in boxes.take(2)) {
                val r = Rect(
                    video.left + b.x.toFloat() * video.width - pad, video.top + b.y.toFloat() * video.height - pad,
                    video.left + (b.x + b.w).toFloat() * video.width + pad, video.top + (b.y + b.h).toFloat() * video.height + pad,
                )
                drawRoundRect(Color.Black.copy(alpha = 0.4f), r.topLeft, r.size, CornerRadius(4.dp.toPx()), style = Stroke(3.5.dp.toPx()))
                drawRoundRect(color, r.topLeft, r.size, CornerRadius(4.dp.toPx()), style = Stroke(2.dp.toPx()))
            }
        }
    }
}

/** Where a picture of `aspect` lands in `size`: centred, fitted or filling. */
fun videoRect(size: Size, aspect: Float, fill: Boolean): Rect {
    if (size.width <= 0 || size.height <= 0) return Rect.Zero
    val wider = size.width / size.height > aspect
    // Fit: the limiting side is the shorter one; fill: the other.
    val byHeight = wider != fill
    val w = if (byHeight) size.height * aspect else size.width
    val h = if (byHeight) size.height else size.width / aspect
    return Rect(Offset((size.width - w) / 2, (size.height - h) / 2), Size(w, h))
}
