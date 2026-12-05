// The last 24 hours: a timeline of pictures under a playhead, playback
// controls, and the motion events (the iOS app's RecordingsPanel.swift).
package sh.whitebox.app.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.foundation.layout.Arrangement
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
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.DirectionsWalk
import androidx.compose.material.icons.filled.Forward10
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.PlayCircle
import androidx.compose.material.icons.filled.Replay10
import androidx.compose.material.icons.outlined.Movie
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableDoubleStateOf
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.RoundRect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import sh.whitebox.app.model.CameraSession
import sh.whitebox.app.model.CameraSession.Mode
import sh.whitebox.app.model.CameraSession.Status
import sh.whitebox.kit.MotionSpan
import sh.whitebox.kit.ThumbReply
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.floor
import kotlin.math.max
import kotlin.math.min

@Composable
fun RecordingsPanel(session: CameraSession) {
    val rec = session.recordings
    Column(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(14.dp)) {
        when {
            rec != null -> {
                TimelineBar(session, rec, Modifier.padding(top = 10.dp))
                PlaybackControls(session)
                MotionList(session, rec.motion, Modifier.weight(1f))
            }
            session.status == Status.LIVE -> Box(Modifier.fillMaxWidth().padding(top = 40.dp), contentAlignment = Alignment.Center) { CircularProgressIndicator() }
            else -> Column(Modifier.fillMaxWidth().padding(top = 40.dp), horizontalAlignment = Alignment.CenterHorizontally) {
                Icon(Icons.Outlined.Movie, null, tint = Secondary, modifier = Modifier.size(36.dp))
                Text("Recordings", fontWeight = FontWeight.Bold, fontSize = 20.sp, modifier = Modifier.padding(top = 8.dp))
                Text("Available once the camera is connected.", color = Secondary)
            }
        }
    }
}

/** Timeline constants (iOS points become dp). */
private object TL {
    val presets = listOf("24h" to 86_400_000.0, "6h" to 21_600_000.0, "1h" to 3_600_000.0, "10m" to 600_000.0)
    const val DAY = 86_400_000.0
    const val MIN_SPAN = 60_000.0

    /** Narrowest tile (a tile is between this and twice it). */
    val tileWidth = 52.dp
    val stripHeight = 54.dp
    val laneHeight = 5.dp

    /** Room above the strip for the playhead's handle. */
    val top = 8.dp

    /** A drag starting this close to the playhead moves it; elsewhere it moves the range. */
    val grab = 26.dp

    /** While the range follows now, this much of it lies ahead of now. */
    const val LEAD = 0.04

    /** The camera takes a picture every 10 s: no grid finer than that. */
    const val FINEST = 10_000.0

    /** Tile duration for a zoom: the finest 10 s × 2ⁿ grid whose tiles are at least `tileWidth` wide. */
    fun slot(span: Double, tilePx: Float, widthPx: Float): Double {
        val target = span * (tilePx / max(widthPx, 1f))
        var slot = FINEST
        while (slot < target) slot *= 2
        return slot
    }
}

private data class Window(val from: Double, val to: Double) {
    operator fun contains(t: Double) = t in from..to
    val mid get() = (from + to) / 2
}

private class TimelineState {
    var span by mutableDoubleStateOf(3_600_000.0)

    /** Where the range ends once swiped; null: it ends just after now. */
    var end by mutableStateOf<Double?>(null)

    /** The playhead while a finger holds it. */
    var scrubbing by mutableStateOf<Double?>(null)

    /** The playhead after lifting, until playback starts there. */
    var held by mutableStateOf<Double?>(null)

    /** The range shown: where it was swiped to, else ending just after now. */
    fun window(now: Double): Window {
        val latest = now + span * TL.LEAD
        val to = min(max(end ?: latest, now - TL.DAY + span), latest)
        return Window(to - span, to)
    }

    /** A range following now keeps following it; a swiped one keeps its anchor in place. */
    fun rescale(newSpan: Double, startSpan: Double, startEnd: Double?, win: Window, head: Double) {
        span = newSpan
        if (startEnd == null) return
        val anchor = if (head in win) head else win.mid
        end = anchor + (startEnd - anchor) * newSpan / startSpan
    }
}

/** The recordings timeline: pictures side by side along time, and a playhead
 *  at what the video shows. Drag the playhead to look through the recordings
 *  (the video shows the picture under it) and lift to play from there; tap a
 *  moment to play it; swipe anywhere else to move the range; pinch to zoom.
 *  Until it is swiped, the range ends at now and moves with it. Motion shows
 *  as thin marks, or as shading where there is a lot of it. Pictures come
 *  from a grid per zoom level (10 s × 2ⁿ per tile), so panning reuses them and
 *  zooming in asks only for the times between. */
@Composable
private fun TimelineBar(session: CameraSession, rec: CameraSession.Recordings, modifier: Modifier = Modifier) {
    val context = LocalContext.current
    val density = LocalDensity.current
    val scope = rememberCoroutineScope()
    val st = remember { TimelineState() }
    val playing = session.mode == Mode.PLAYBACK && session.playback?.paused != true && st.scrubbing == null && st.held == null
    var wall by remember { mutableLongStateOf(System.currentTimeMillis()) }
    LaunchedEffect(playing) {
        while (true) {
            wall = System.currentTimeMillis()
            delay(if (playing) 33 else 1_000)
        }
    }
    var widthPx by remember { mutableFloatStateOf(1f) }
    val tilePx = with(density) { TL.tileWidth.toPx() }
    fun nowAt(w: Long) = rec.nowMs + (w - rec.fetchedMs).toDouble()
    fun playhead(w: Long, now: Double): Double {
        val t = st.scrubbing ?: st.held ?: (if (session.mode == Mode.PLAYBACK) session.playback?.position(w) else null) ?: now
        return t.coerceIn(now - TL.DAY, now)
    }
    fun recorded(t: Double, slack: Double) = rec.spans.any { it.startMs - slack <= t && t <= it.endMs + slack }

    val now = nowAt(wall)
    val win = st.window(now)
    val head = playhead(wall, now)
    val slot = TL.slot(st.span, tilePx, widthPx)

    /** Play from `t`; past the end of the recordings (now) means live. */
    fun play(t: Double, nowMs: Double) {
        if (t >= nowMs - 2_000) {
            st.held = null
            if (session.mode == Mode.PLAYBACK) session.goLive()
            return
        }
        if (!recorded(t, 3_000.0)) {
            st.held = null
            session.notice = CameraSession.Notice("Nothing recorded then.", false)
            return
        }
        st.held = t
        scope.launch {
            session.play(t)
            st.held = null
        }
    }

    // Ask for the tiles on screen and a screen either side, nearest the
    // playhead (or the middle, if it is off screen) first.
    val latestWin by rememberUpdatedState(win)
    val latestHead by rememberUpdatedState(head)
    LaunchedEffect(slot.toLong(), floor(win.from / slot).toLong(), session.thumbnailsReady) {
        delay(150)
        val w = latestWin
        val c = if (latestHead in w) latestHead else w.mid
        val n = nowAt(System.currentTimeMillis())
        val first = floor((w.from - st.span) / slot).toLong()
        val last = ceil((w.to + st.span) / slot).toLong()
        val times = (first..max(first, last)).map { (it + 0.5) * slot }
            .filter { it <= n && recorded(it, slot / 2) }
            .sortedBy { abs(it - c) }
            .map { it.toLong() }
        session.wantThumbs(times.take(ThumbReply.MAX_TIMES), (slot / 2).toLong())
    }
    LaunchedEffect(session.mode) { st.held = null }
    DisposableEffect(Unit) { onDispose { session.scrub = null } }

    val grabPx = with(density) { TL.grab.toPx() }
    val slopPx = with(density) { 6.dp.toPx() }
    val markPx = with(density) { 12.dp.toPx() }
    Column(modifier.fillMaxWidth().padding(horizontal = 16.dp)) {
        Text(
            Fmt.clock(context, head), fontSize = 12.sp, fontWeight = FontWeight.SemiBold, textAlign = TextAlign.Center,
            color = if (st.scrubbing == null && session.mode == Mode.LIVE) Color(0xFFFF453A) else Color.White,
            modifier = Modifier.fillMaxWidth(),
        )
        Spacer(Modifier.height(4.dp))
        Canvas(
            Modifier.fillMaxWidth().height(TL.top + TL.stripHeight + 3.dp + TL.laneHeight)
                .onSizeChanged { widthPx = it.width.toFloat() }
                .semantics { contentDescription = "Recordings timeline. Drag the playhead to look through the recordings and lift to play. Swipe elsewhere to move the range. Pinch to zoom." }
                .pointerInput(rec) {
                    awaitEachGesture {
                        val down = awaitFirstDown(requireUnconsumed = false)
                        val startX = down.position.x
                        val w0 = st.window(nowAt(System.currentTimeMillis()))
                        val headX = ((latestHead - w0.from) / (w0.to - w0.from) * size.width).toFloat()
                        var kind = 0 // 0 undecided, 1 scrub, 2 pan, 3 pinch
                        var zoom = 1f
                        val startSpan = st.span
                        val startEnd = st.end
                        while (true) {
                            val event = awaitPointerEvent()
                            val pressed = event.changes.filter { it.pressed }
                            if (pressed.isEmpty()) break
                            val width = size.width.toFloat()
                            val n = nowAt(System.currentTimeMillis())
                            if (pressed.size >= 2) {
                                if (kind == 1) {
                                    st.scrubbing = null
                                    session.scrub = null
                                }
                                kind = 3
                                zoom *= event.calculateZoom()
                                val newSpan = (startSpan / zoom).coerceIn(TL.MIN_SPAN, TL.DAY)
                                st.rescale(newSpan, startSpan, startEnd, w0, latestHead)
                                event.changes.forEach { it.consume() }
                                continue
                            }
                            if (kind == 3) continue
                            val change = pressed[0]
                            val dx = change.position.x - startX
                            if (kind == 0 && abs(dx) > slopPx) kind = if (abs(startX - headX) <= grabPx) 1 else 2
                            when (kind) {
                                1 -> {
                                    val w = st.window(n)
                                    val x = change.position.x.coerceIn(0f, width)
                                    val t = (w.from + x / width * (w.to - w.from)).coerceIn(n - TL.DAY, n)
                                    val s = TL.slot(st.span, tilePx, width)
                                    st.scrubbing = t
                                    session.scrub = CameraSession.Scrub(t, s)
                                    // A finer picture under the playhead, ahead of the rest.
                                    val fine = max(TL.FINEST, s / 4)
                                    session.wantThumbs(listOf((floor(t / fine) * fine + fine / 2).toLong()), (fine / 2).toLong(), urgent = true)
                                    change.consume()
                                }
                                2 -> {
                                    val to = w0.to - dx / width * st.span
                                    // Back at now: follow it again.
                                    st.end = if (to >= n + st.span * TL.LEAD * 0.5) null else to
                                    change.consume()
                                }
                            }
                        }
                        val n = nowAt(System.currentTimeMillis())
                        when (kind) {
                            1 -> {
                                val t = st.scrubbing
                                session.scrub = null
                                st.scrubbing = null
                                if (t != null) play(t, n)
                            }
                            0 -> {
                                // A tap: play that moment; near a motion mark, just before it.
                                val w = st.window(n)
                                val width = size.width.toFloat()
                                fun x(ms: Double) = ((ms - w.from) / (w.to - w.from) * width).toFloat()
                                var t = w.from + startX / width * (w.to - w.from)
                                val m = rec.motion.minByOrNull { abs(x(it.startMs.toDouble()) - startX) }
                                if (m != null && abs(x(m.startMs.toDouble()) - startX) < markPx) t = m.startMs - 3_000.0
                                play(t, n)
                            }
                        }
                    }
                },
        ) {
            drawTimeline(session, rec, win, now, head, slot, st.scrubbing != null, ::recorded)
        }
        Spacer(Modifier.height(4.dp))
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
            for (i in 0..4) {
                Text(Fmt.time(context, (win.from + (win.to - win.from) * i / 4).toLong()), fontSize = 11.sp, color = Tertiary)
            }
        }
        Spacer(Modifier.height(8.dp))
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically) {
            for ((label, span) in TL.presets) {
                val on = st.span == span
                Text(
                    label, fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = if (on) Color.White else Secondary,
                    modifier = Modifier.clip(RoundedCornerShape(50)).background(if (on) Accent.copy(alpha = 0.3f) else Color.White.copy(alpha = 0.07f))
                        .clickable { st.rescale(span, st.span, st.end, win, head) }.padding(horizontal = 10.dp, vertical = 5.dp),
                )
            }
            Spacer(Modifier.weight(1f))
            // Swiped away: back to a range ending now (playback carries on).
            if (st.end != null) {
                Text("Now", fontSize = 12.sp, fontWeight = FontWeight.SemiBold, color = Accent, modifier = Modifier.clickable { st.end = null }.padding(6.dp))
            }
        }
    }
}

private fun DrawScope.drawTimeline(
    session: CameraSession,
    rec: CameraSession.Recordings,
    win: Window,
    now: Double,
    head: Double,
    slot: Double,
    scrubbing: Boolean,
    recorded: (Double, Double) -> Boolean,
) {
    @Suppress("UNUSED_VARIABLE") val version = session.thumbsVersion // redraw when pictures arrive
    val top = TL.top.toPx()
    val stripH = TL.stripHeight.toPx()
    val w = size.width
    fun x(ms: Double) = ((ms - win.from) / (win.to - win.from) * w).toFloat()
    val corner = CornerRadius(8.dp.toPx())
    drawRoundRect(Color.White.copy(alpha = 0.04f), Offset(0f, top), Size(w, stripH), corner)
    val strip = Path().apply { addRoundRect(RoundRect(0f, top, w, top + stripH, corner)) }
    val visible = rec.motion.filter { it.endMs >= win.from && it.startMs <= win.to }
    clipPath(strip) {
        // Recorded stretches, under the pictures (shows through gaps still loading).
        for (s in rec.spans) {
            val a = max(0f, x(s.startMs.toDouble()))
            val b = min(w, x(s.endMs.toDouble()))
            if (b > a) drawRect(Color.White.copy(alpha = 0.12f), Offset(a, top), Size(b - a, stripH))
        }
        // Pictures, side by side: this grid's picture, or a coarser one until it comes.
        val first = floor(win.from / slot).toLong()
        val last = ceil(win.to / slot).toLong()
        for (k in first..max(first, last)) {
            val a = k * slot
            val mid = a + slot / 2
            if (a > now || !recorded(mid, slot / 2)) continue
            val th = session.thumbs.nearest(mid.toLong(), (slot / 2).toLong()) ?: session.thumbs.nearest(mid.toLong(), (slot * 4).toLong()) ?: continue
            val x0 = x(a)
            val x1 = x(a + slot)
            val img = th.small
            val scale = max((x1 - x0) / img.width, stripH / img.height)
            val fw = img.width * scale
            val fh = img.height * scale
            clipRect(x0 + 0.5f, top, x1 - 0.5f, top + stripH) {
                drawImage(
                    img.asImageBitmap(), IntOffset.Zero, IntSize(img.width, img.height),
                    IntOffset(((x0 + x1) / 2 - fw / 2).toInt(), (top + stripH / 2 - fh / 2).toInt()), IntSize(fw.toInt(), fh.toInt()),
                )
            }
        }
        // The future: nothing recorded yet.
        val nowX = x(now)
        if (nowX < w) {
            drawRect(Color.Black.copy(alpha = 0.6f), Offset(max(0f, nowX), top), Size(w - max(0f, nowX), stripH))
            drawRect(Color.Red.copy(alpha = 0.8f), Offset(nowX - 1.dp.toPx(), top), Size(2.dp.toPx(), stripH))
        }
        // Thin marks only while they stay apart (else the lane says it).
        if (visible.size * 10.dp.toPx() <= w) {
            for (m in visible) drawRect(Motion.copy(alpha = 0.95f), Offset(x(m.startMs.toDouble()) - 0.75.dp.toPx(), top), Size(1.5.dp.toPx(), stripH))
        }
    }
    drawMotionLane(visible, win, top + stripH + 3.dp.toPx())
    drawPlayhead(x(head), top, stripH, scrubbing)
}

/** A lane under the pictures, shaded by how much of each few dp's time had motion. */
private fun DrawScope.drawMotionLane(visible: List<MotionSpan>, win: Window, laneY: Float) {
    if (visible.isEmpty()) return
    val bucket = 3.dp.toPx()
    val n = ceil(size.width / bucket).toInt().coerceAtLeast(1)
    val msPerBucket = (win.to - win.from) / n
    val covered = DoubleArray(n)
    for (m in visible) {
        val s = max(m.startMs.toDouble(), win.from)
        val e = min(max(m.endMs.toDouble(), m.startMs + 1.0), win.to)
        if (e <= s) continue
        val i0 = max(0, ((s - win.from) / msPerBucket).toInt())
        val i1 = min(n - 1, ((e - win.from) / msPerBucket).toInt())
        for (i in i0..max(i0, i1)) {
            val bs = win.from + i * msPerBucket
            covered[i] += max(0.0, min(e, bs + msPerBucket) - max(s, bs))
        }
    }
    val laneH = TL.laneHeight.toPx()
    for (i in 0 until n) {
        if (covered[i] <= 0) continue
        // Any motion shows; more of it, darker.
        val frac = min(1.0, covered[i] / msPerBucket)
        drawRoundRect(Motion.copy(alpha = (0.35 + 0.65 * frac).toFloat()), Offset(i * bucket, laneY), Size(bucket, laneH), CornerRadius(1.dp.toPx()))
    }
}

/** A bar with a handle on top; off screen, an arrow at that edge. */
private fun DrawScope.drawPlayhead(px: Float, top: Float, stripH: Float, scrubbing: Boolean) {
    val outline = Color.Black.copy(alpha = 0.45f)
    val w = size.width
    if (px < -1 || px > w + 1) {
        val left = px < 0
        val ex = if (left) 0f else w
        val dir = if (left) 1f else -1f
        val my = top + stripH / 2
        val arrow = Path().apply {
            moveTo(ex, my)
            lineTo(ex + dir * 11.dp.toPx(), my - 9.dp.toPx())
            lineTo(ex + dir * 11.dp.toPx(), my + 9.dp.toPx())
            close()
        }
        drawPath(arrow, Color.White)
        drawPath(arrow, outline, style = Stroke(0.5.dp.toPx()))
        return
    }
    val barW = 3.dp.toPx()
    drawRoundRect(Color.White, Offset(px - barW / 2, top - 2.dp.toPx()), Size(barW, stripH + 4.dp.toPx()), CornerRadius(barW / 2))
    val r = (if (scrubbing) 8 else 6).dp.toPx()
    drawCircle(Color.White, r, Offset(px, top + 1.dp.toPx()))
    drawCircle(outline, r, Offset(px, top + 1.dp.toPx()), style = Stroke(0.5.dp.toPx()))
}

@Composable
private fun PlaybackControls(session: CameraSession) {
    val p = session.playback
    var speeds by remember { mutableStateOf(false) }
    Row(Modifier.fillMaxWidth().height(44.dp).padding(horizontal = 12.dp), verticalAlignment = Alignment.CenterVertically) {
        if (p != null && session.mode == Mode.PLAYBACK) {
            IconButton(onClick = { session.playAt(p.position(System.currentTimeMillis()) - 10_000) }) { Icon(Icons.Filled.Replay10, "Back 10 seconds") }
            IconButton(onClick = { session.togglePause() }) {
                Icon(if (p.paused) Icons.Filled.PlayArrow else Icons.Filled.Pause, if (p.paused) "Play" else "Pause", modifier = Modifier.size(30.dp))
            }
            IconButton(onClick = { session.playAt(p.position(System.currentTimeMillis()) + 10_000) }) { Icon(Icons.Filled.Forward10, "Forward 10 seconds") }
            Box {
                Text(
                    "${p.speed.toInt()}×", fontSize = 15.sp, fontWeight = FontWeight.SemiBold, textAlign = TextAlign.Center,
                    modifier = Modifier.widthIn(min = 44.dp).clip(RoundedCornerShape(50)).background(Color.White.copy(alpha = 0.1f))
                        .clickable { speeds = true }.padding(horizontal = 8.dp, vertical = 4.dp)
                        .semantics { contentDescription = "Speed ${p.speed.toInt()} times" },
                )
                DropdownMenu(speeds, { speeds = false }) {
                    for (s in listOf(1.0, 2.0, 4.0, 8.0)) DropdownMenuItem({ Text("${s.toInt()}×") }, { speeds = false; session.setSpeed(s) })
                }
            }
            Spacer(Modifier.weight(1f))
            Row(
                Modifier.clip(RoundedCornerShape(50)).background(Color.White.copy(alpha = 0.1f)).clickable { session.goLive() }
                    .padding(horizontal = 12.dp, vertical = 6.dp).semantics { contentDescription = "Back to live" },
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Box(Modifier.size(7.dp).clip(CircleShape).background(Color.Red))
                Spacer(Modifier.width(5.dp))
                Text("Live", fontSize = 15.sp, fontWeight = FontWeight.SemiBold)
            }
        } else {
            Text("Drag the playhead or tap a moment to play it.", fontSize = 13.sp, color = Secondary, modifier = Modifier.padding(horizontal = 8.dp))
        }
    }
}

/** The camera takes an event's picture a moment after motion starts. */
private fun pictureTime(m: MotionSpan) = m.startMs + 1_000
private const val PICTURE_TOLERANCE = 5_000L

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun MotionList(session: CameraSession, motion: List<MotionSpan>, modifier: Modifier) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var refreshing by remember { mutableStateOf(false) }
    LaunchedEffect(motion.size, session.thumbnailsReady) {
        session.wantThumbs(motion.takeLast(ThumbReply.MAX_TIMES).map(::pictureTime), PICTURE_TOLERANCE)
    }
    PullToRefreshBox(refreshing, onRefresh = {
        refreshing = true
        scope.launch {
            session.refreshRecordings()
            refreshing = false
        }
    }, modifier = modifier) {
        LazyColumn(Modifier.fillMaxSize()) {
            item {
                Text("MOTION", fontSize = 12.sp, color = Secondary, modifier = Modifier.padding(start = 20.dp, top = 4.dp, bottom = 6.dp))
            }
            if (motion.isEmpty()) {
                item { Text("No motion in the last 24 hours.", color = Secondary, modifier = Modifier.padding(horizontal = 20.dp, vertical = 8.dp)) }
            }
            items(motion.reversed(), key = { it.startMs }) { m ->
                @Suppress("UNUSED_VARIABLE") val version = session.thumbsVersion
                val th = session.thumbs.nearest(pictureTime(m), PICTURE_TOLERANCE)
                Row(
                    Modifier.fillMaxWidth().clickable { session.playAt(m.startMs - 3_000.0) }.padding(horizontal = 20.dp, vertical = 8.dp)
                        .semantics { contentDescription = "Motion at ${Fmt.time(context, m.startMs)}, ${Fmt.duration(m.endMs - m.startMs)}. Play." },
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Box(Modifier.size(64.dp, 36.dp).clip(RoundedCornerShape(4.dp)), contentAlignment = Alignment.Center) {
                        if (th != null) {
                            Image(th.small.asImageBitmap(), null, contentScale = ContentScale.Crop, modifier = Modifier.fillMaxSize())
                        } else {
                            Icon(Icons.AutoMirrored.Filled.DirectionsWalk, null, tint = Motion)
                        }
                    }
                    Spacer(Modifier.width(12.dp))
                    Column(Modifier.weight(1f)) {
                        Text(Fmt.time(context, m.startMs), fontSize = 16.sp)
                        Text(Fmt.relative(m.startMs), fontSize = 12.sp, color = Secondary)
                    }
                    Text(Fmt.duration(m.endMs - m.startMs), fontSize = 15.sp, color = Secondary)
                    Spacer(Modifier.width(10.dp))
                    Icon(Icons.Filled.PlayCircle, null, tint = Accent)
                }
            }
        }
    }
}
