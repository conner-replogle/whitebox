// One paired camera: a hub connection kept while the app is open (presence,
// motion, join requests) or while motion alerts are on, and, while its screen
// is showing, the WebRTC stream with its control channel. Everything to and
// from the camera is sealed or travels over DTLS: the hub only relays
// (docs/security.md). A port of the iOS app's CameraSession.swift.
package sh.whitebox.app.model

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.util.Log
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.webrtc.PeerConnection.PeerConnectionState
import sh.whitebox.app.store.PairedCamera
import sh.whitebox.app.webrtc.CameraError
import sh.whitebox.app.webrtc.FrameGrabber
import sh.whitebox.app.webrtc.Peer
import sh.whitebox.app.webrtc.PeerEvent
import sh.whitebox.app.webrtc.Rtc
import sh.whitebox.app.webrtc.StreamStats
import sh.whitebox.kit.CameraChannel
import sh.whitebox.kit.CameraEvent
import sh.whitebox.kit.CameraState
import sh.whitebox.kit.CloudClient
import sh.whitebox.kit.CloudSegmentMeta
import sh.whitebox.kit.CloudUsageResponse
import sh.whitebox.kit.ControlFrame
import sh.whitebox.kit.ControlMsg
import sh.whitebox.kit.DeviceKeys
import sh.whitebox.kit.DeviceRole
import sh.whitebox.kit.DeviceSummary
import sh.whitebox.kit.ErrorCode
import sh.whitebox.kit.HubClient
import sh.whitebox.kit.HubFrame
import sh.whitebox.kit.HubMsg
import sh.whitebox.kit.Ice
import sh.whitebox.kit.MotionBox
import sh.whitebox.kit.MotionSpan
import sh.whitebox.kit.NightMode
import sh.whitebox.kit.NotifySettings
import sh.whitebox.kit.PendingJoin
import sh.whitebox.kit.RecordingSpan
import sh.whitebox.kit.ReplayCache
import sh.whitebox.kit.SealedMsg
import sh.whitebox.kit.StorageConfig
import sh.whitebox.kit.StorageStats
import sh.whitebox.kit.ThumbReply
import sh.whitebox.kit.Wire
import sh.whitebox.kit.b64u
import sh.whitebox.kit.fromB64u
import sh.whitebox.kit.randomBytes
import java.util.UUID

private const val TAG = "whitebox"

class CameraSession(
    val paired: PairedCamera,
    private val keys: DeviceKeys,
    private val context: Context,
) {
    enum class Status { IDLE, CONNECTING, LIVE, OFFLINE, RECONNECTING, FAILED }

    enum class Mode { LIVE, PLAYBACK }

    data class Recordings(
        val spans: List<RecordingSpan>,
        val motion: List<MotionSpan>,
        /** Camera clock when listed. */
        val nowMs: Long,
        /** This phone's clock when listed. */
        val fetchedMs: Long = System.currentTimeMillis(),
    )

    /** Where playback was at `atMs`, as last reported; the playhead moves on
     *  from there at `speed` so it is smooth between the camera's reports. */
    data class Playback(val positionMs: Double, val speed: Double, val paused: Boolean, val atMs: Long) {
        fun position(nowMs: Long): Double = if (paused) positionMs else positionMs + (nowMs - atMs) * speed
    }

    data class Viewers(val live: Int, val playback: Int)

    data class Notice(val text: String, val isError: Boolean, val id: String = UUID.randomUUID().toString())

    /** While a finger scrubs the recordings filmstrip: the time under it (the
     *  video shows that moment's picture), and how close a picture must be. */
    data class Scrub(val timeMs: Double, val within: Double)

    val id: String get() = paired.id
    val name: String get() = paired.camera.name
    val isOwner: Boolean get() = paired.role == DeviceRole.OWNER

    var status by mutableStateOf(Status.IDLE)
        private set
    var message by mutableStateOf<String?>(null)
        private set

    /** From the hub's presence list; null until known. */
    var online by mutableStateOf<Boolean?>(null)
        private set
    var mode by mutableStateOf(Mode.LIVE)
        private set
    var state by mutableStateOf<CameraState?>(null)
        private set
    var motion by mutableStateOf(false)
        private set

    /** Where things are moving in the live picture (camera-computed), for
     *  motion tagging. Empty when nothing is. */
    var motionBoxes by mutableStateOf<List<MotionBox>>(emptyList())
        private set
    var recordings by mutableStateOf<Recordings?>(null)
        private set
    var playback by mutableStateOf<Playback?>(null)
        private set
    var storageStats by mutableStateOf<StorageStats?>(null)
        private set
    var cloudUsage by mutableStateOf<CloudUsageResponse?>(null)
        private set
    var cloudSegments by mutableStateOf<List<CloudSegmentMeta>>(emptyList())
        private set
    var talking by mutableStateOf(false)
        private set
    var soundOn by mutableStateOf(true)
        private set
    var stats by mutableStateOf<StreamStats?>(null)
        private set
    var viewers by mutableStateOf<Viewers?>(null)
        private set
    var pendingJoins by mutableStateOf<List<PendingJoin>>(emptyList())
        private set

    /** This device was removed from the camera. */
    var revoked by mutableStateOf(false)
        private set

    /** Changes when the stream's connection does (views re-bind their video). */
    var peer by mutableStateOf<Peer?>(null)
        private set
    var controlReady by mutableStateOf(false)
        private set
    private var thumbsOpen by mutableStateOf(false)

    /** A notice for the user (failed command, playback ended…). */
    var notice by mutableStateOf<Notice?>(null)
    var scrub by mutableStateOf<Scrub?>(null)

    /** Bumped when thumbnails arrive, so views showing them redraw. */
    var thumbsVersion by mutableIntStateOf(0)
        private set

    val grabber = FrameGrabber()

    /** Recording thumbnails (in memory only). */
    val thumbs = ThumbStore()

    /** The camera's recordings have thumbnails and their channel is open. */
    val thumbnailsReady: Boolean get() = controlReady && thumbsOpen && state?.thumbnails == true

    var onRevoked: (() -> Unit)? = null

    /** Alert settings to give the camera on every hub connect. */
    var notifySettings: (() -> NotifySettings?)? = null

    /** Sealed messages worth an alert (motion, join requests). */
    var onAlert: ((SealedMsg) -> Unit)? = null

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private val channel = CameraChannel(keys, paired.camera)
    private var hub: HubClient? = null
    private var hubJob: Job? = null
    private var hubConnected = false
    private var wantsStream = false

    /** The app is on screen; off (alerts keep the hub in the background), no stream. */
    private var foreground = true
    private var streamGeneration = 0
    private var session: String? = null
    private val replay = ReplayCache()
    private var nextId = 1L
    private val waiting = HashMap<Long, CompletableDeferred<ControlMsg>>()
    private var retryJob: Job? = null
    private var statsJob: Job? = null
    private var boxesExpiry: Job? = null
    private var thumbReq = 0L

    /** Times views want pictures for, not answered yet (oldest dropped after 10 s). */
    private data class Want(val t: Long, val tolerance: Long, val atMs: Long)

    private var thumbWants = listOf<Want>()
    private var thumbFlush: Job? = null

    /** Whether the Talk button is held. Asking for the microphone is async: a
     *  quick tap can let go before it answers, and the mic must then stay off. */
    private var wantsTalk = false

    // MARK: lifecycle

    /** Connect to the hub (app in the foreground, or alerts on). */
    fun activate() {
        if (hub != null || revoked) return
        val h = HubClient(paired.server, paired.camera.hubId, HubClient.Credentials.Device(keys))
        hub = h
        hubJob = scope.launch { h.events.collect { onHub(it) } }
        h.start()
        // Warm the TURN credentials so the first offer goes out at once.
        scope.launch { runCatching { IceCache.servers(paired.server, paired.camera.hubId, keys) } }
    }

    /** Drop everything (app in the background, alerts off). */
    fun deactivate() {
        stopStream()
        hubJob?.cancel()
        hubJob = null
        hub?.stop()
        hub = null
        hubConnected = false
        online = null
        status = Status.IDLE
    }

    /** Forget this session for good (camera removed). */
    fun close() {
        deactivate()
        scope.cancel()
    }

    /** The app came to the foreground or left it (alerts keep the hub; the stream stops). */
    fun setForeground(on: Boolean) {
        foreground = on
        if (on) {
            activate()
            if (wantsStream && peer == null) startStreamIfPossible()
        } else {
            stopStream()
            if (wantsStream) set(Status.IDLE, null)
        }
    }

    /** The camera screen appeared / disappeared. */
    fun setWantsStream(on: Boolean) {
        wantsStream = on
        if (on) {
            activate()
            if (peer == null) startStreamIfPossible()
        } else {
            stopStream()
            status = Status.IDLE
        }
    }

    fun retryNow() = startStreamIfPossible(force = true)

    fun setSound(on: Boolean) {
        soundOn = on
        peer?.setSoundOn(on)
    }

    // MARK: hub

    private suspend fun onHub(e: HubClient.Event) {
        when (e) {
            HubClient.Event.Connecting -> if (status != Status.LIVE && wantsStream && foreground) set(Status.CONNECTING, "Connecting…")
            is HubClient.Event.Connected -> {
                hubConnected = true
                sendNotify()
            }
            is HubClient.Event.Frame -> onHubFrame(e.frame)
            is HubClient.Event.Disconnected -> {
                hubConnected = false
                if (wantsStream && foreground && status != Status.LIVE) set(Status.RECONNECTING, "Reconnecting…")
            }
            HubClient.Event.Unauthorized -> {
                // The relay is not trusted: a refusal from it (a wrong clock, a
                // lost registry, a hostile hub) must never delete the pairing.
                // Only the camera's own sealed `revoked` does that. HubClient keeps
                // retrying; the user can still remove the camera by hand.
                hubConnected = false
                stopPeer()
                set(Status.FAILED, "The relay refused this phone. Check the phone's date and time; if $name removed it, remove the camera here.")
            }
        }
    }

    private suspend fun onHubFrame(f: HubFrame) {
        when (val m = f.msg) {
            is HubMsg.Cameras -> {
                val isOnline = m.cameras.any { it.id == paired.camera.hubId && it.online }
                online = isOnline
                if (!isOnline) {
                    // A live connection doesn't need the hub: the camera's own
                    // socket to it drops now and then, and if the camera really
                    // went away the peer connection fails by itself.
                    if (status != Status.LIVE) {
                        stopStream()
                        if (wantsStream && foreground) set(Status.OFFLINE, "The camera is offline.")
                    }
                } else if (wantsStream && peer == null) {
                    startStreamIfPossible()
                }
            }
            is HubMsg.Sealed -> {
                val body = try {
                    withContext(Dispatchers.Default) { channel.open(m.enc, m.ct) }
                } catch (e: Exception) {
                    Log.w(TAG, "dropped a sealed message: $e")
                    return
                }
                if (!replay.insert(body.n)) return
                onSealed(body.msg)
            }
            is HubMsg.Error -> {
                if (m.code == ErrorCode.CAMERA_OFFLINE) {
                    online = false
                    if (status != Status.LIVE) {
                        stopStream()
                        if (wantsStream && foreground) set(Status.OFFLINE, "The camera is offline.")
                    }
                } else if (wantsStream && foreground) {
                    set(Status.FAILED, m.message)
                }
            }
            else -> {}
        }
    }

    private fun onSealed(msg: SealedMsg) {
        when (msg) {
            is SealedMsg.Answer -> {
                if (msg.session != session) return
                val p = peer ?: return
                if (p.hasAnswer) return
                scope.launch {
                    try {
                        p.accept(msg.sdp)
                    } catch (e: Exception) {
                        set(Status.FAILED, "The camera's answer was not usable.")
                        scheduleRetry(3_000)
                    }
                }
            }
            is SealedMsg.Error -> {
                if (msg.session != null && msg.session != session) return
                set(if (msg.code == ErrorCode.BUSY) Status.RECONNECTING else Status.FAILED, msg.message)
                stopPeer()
                scheduleRetry(if (msg.code == ErrorCode.BUSY) 6_000 else 4_000)
            }
            is SealedMsg.Event -> when (msg.event) {
                is CameraEvent.MotionStarted -> {
                    motion = true
                    onAlert?.invoke(msg)
                }
                is CameraEvent.MotionEnded -> {
                    motion = false
                    setBoxes(emptyList())
                    if (controlReady) scope.launch { refreshRecordings() }
                }
                CameraEvent.Unknown -> {}
            }
            is SealedMsg.JoinRequest -> {
                if (addPending(msg.request)) onAlert?.invoke(msg)
            }
            SealedMsg.Revoked -> markRevoked()
            else -> {}
        }
    }

    /** Give the camera this phone's alert settings (sealed). Also re-sent on
     *  every connect, so a camera that lost them, or missed a change, catches up. */
    fun sendNotify() {
        val h = hub ?: return
        if (!hubConnected) return
        val s = notifySettings?.invoke() ?: return
        scope.launch {
            val frame = runCatching { withContext(Dispatchers.Default) { channel.seal(SealedMsg.Notify(s)) } }.getOrNull() ?: return@launch
            if (!h.send(frame)) Log.w(TAG, "alert settings to $name: not connected")
        }
    }

    private fun markRevoked() {
        if (revoked) return
        revoked = true
        deactivate()
        set(Status.FAILED, "This phone was removed from $name.")
        onRevoked?.invoke()
    }

    // MARK: stream

    private fun set(s: Status, m: String?) {
        status = s
        message = m
    }

    private fun startStreamIfPossible(force: Boolean = false) {
        if (!wantsStream || !foreground || !hubConnected || online == false || (!force && peer != null)) return
        startStream()
    }

    private fun startStream() {
        stopPeer()
        streamGeneration++
        val generation = streamGeneration
        val s = "s-${randomBytes(6).b64u()}"
        session = s
        if (status != Status.RECONNECTING) set(Status.CONNECTING, "Connecting…")
        scope.launch {
            try {
                val ice = IceCache.servers(paired.server, paired.camera.hubId, keys)
                if (generation != streamGeneration) return@launch
                val p = Peer(ice) { e -> scope.launch { onPeer(e, generation) } }
                p.setSoundOn(soundOn)
                p.attach(grabber, mode == Mode.PLAYBACK)
                peer = p
                val sdp = p.makeOffer()
                val h = hub
                if (generation != streamGeneration || h == null) return@launch
                val frame = withContext(Dispatchers.Default) { channel.seal(SealedMsg.Offer(s, sdp)) }
                if (!h.send(frame)) throw CameraError.NotConnected()
                delay(10_000)
                if (generation == streamGeneration && peer?.hasAnswer == false) {
                    set(Status.RECONNECTING, "No answer from the camera. Retrying…")
                    startStream()
                }
            } catch (e: kotlinx.coroutines.CancellationException) {
                throw e
            } catch (e: Exception) {
                if (generation != streamGeneration) return@launch
                set(Status.RECONNECTING, e.message ?: "Couldn't connect.")
                stopPeer()
                scheduleRetry(3_000)
            }
        }
    }

    private fun onPeer(e: PeerEvent, generation: Int) {
        if (generation != streamGeneration) return
        val p = peer ?: return
        when (e) {
            is PeerEvent.Candidate -> p.noteCandidate(e.useful)
            PeerEvent.GatheringComplete -> p.noteGatheringComplete()
            is PeerEvent.Connection -> when (e.state) {
                PeerConnectionState.CONNECTED -> {
                    set(Status.LIVE, null)
                    startStats()
                }
                PeerConnectionState.FAILED, PeerConnectionState.DISCONNECTED -> {
                    set(Status.RECONNECTING, "Connection lost. Reconnecting…")
                    stopPeer()
                    scheduleRetry(1_500)
                }
                else -> {}
            }
            PeerEvent.ControlOpen -> {
                controlReady = true
                scope.launch {
                    refreshState()
                    refreshRecordings()
                    if (isOwner) runCatching { listDevices() }
                }
            }
            PeerEvent.ControlClosed -> {
                controlReady = false
                failWaiting()
            }
            is PeerEvent.Control -> onControl(e.data)
            PeerEvent.ThumbsOpen -> thumbsOpen = true
            is PeerEvent.Thumb -> onThumb(e.data)
        }
    }

    private fun scheduleRetry(afterMs: Long) {
        retryJob?.cancel()
        retryJob = scope.launch {
            delay(afterMs)
            startStreamIfPossible(force = true)
        }
    }

    private fun stopPeer() {
        statsJob?.cancel()
        val s = session
        val h = hub
        if (s != null && h != null && peer != null) {
            scope.launch { runCatching { h.send(withContext(Dispatchers.Default) { channel.seal(SealedMsg.Hangup(s)) }) } }
        }
        if (talking || wantsTalk) Rtc.talkAudio(context, false)
        peer?.close()
        peer = null
        grabber.clear()
        session = null
        controlReady = false
        thumbsOpen = false
        thumbWants = emptyList()
        scrub = null
        failWaiting()
        talking = false
        wantsTalk = false
        mode = Mode.LIVE
        playback = null
        stats = null
        viewers = null
        setBoxes(emptyList())
    }

    private fun stopStream() {
        retryJob?.cancel()
        streamGeneration++
        stopPeer()
    }

    private fun startStats() {
        statsJob?.cancel()
        peer?.resetStats()
        statsJob = scope.launch {
            while (isActive) {
                delay(1_000)
                val p = peer ?: return@launch
                p.videoStats(mode == Mode.PLAYBACK)?.let { stats = it }
            }
        }
    }

    // MARK: control channel

    private fun onControl(data: ByteArray) {
        val f = runCatching { ControlFrame.decode(data.decodeToString()) }.getOrNull() ?: return
        if (f.v != Wire.VERSION) return
        val waiter = f.id?.let { waiting.remove(it) }
        if (waiter != null) {
            val m = f.msg
            if (m is ControlMsg.Ack && !m.ok) {
                waiter.completeExceptionally(CameraError.Camera(m.message?.replaceFirstChar { it.uppercase() } ?: "The camera refused."))
            } else {
                waiter.complete(m)
            }
            return
        }
        when (val m = f.msg) {
            is ControlMsg.Motion -> {
                motion = m.active
                if (!m.active) setBoxes(emptyList())
            }
            is ControlMsg.MotionBoxes -> setBoxes(m.boxes)
            is ControlMsg.Playback -> if (mode == Mode.PLAYBACK) {
                playback = Playback(m.positionMs.toDouble(), m.speed, m.paused, System.currentTimeMillis())
            }
            ControlMsg.PlaybackEnded -> {
                notice = Notice("Reached the end of the recording.", false)
                setMode(Mode.LIVE)
            }
            is ControlMsg.Viewers -> viewers = Viewers(m.live, m.playback)
            is ControlMsg.Privacy -> {
                state = state?.copy(privacy = m.on)
                if (m.on) {
                    motion = false
                    setBoxes(emptyList())
                }
            }
            is ControlMsg.JoinRequest -> addPending(m.request)
            is ControlMsg.StorageConfigMsg -> state = state?.copy(storage = m.config)
            is ControlMsg.StorageStatsMsg -> {
                storageStats = m.stats
                state = state?.copy(storageStats = m.stats)
            }
            else -> {}
        }
    }

    private fun failWaiting() {
        val w = waiting.values.toList()
        waiting.clear()
        w.forEach { it.completeExceptionally(CameraError.NotConnected()) }
    }

    suspend fun request(msg: ControlMsg, timeoutMs: Long = 6_000): ControlMsg {
        val p = peer
        if (p == null || !controlReady) throw CameraError.NotConnected()
        val id = nextId
        nextId = (nextId + 1) and 0xffff_ffffL
        val d = CompletableDeferred<ControlMsg>()
        waiting[id] = d
        if (!p.send(ControlFrame(msg, id).encoded().toByteArray())) {
            waiting.remove(id)
            throw CameraError.NotConnected()
        }
        return try {
            withTimeout(timeoutMs) { d.await() }
        } catch (_: TimeoutCancellationException) {
            throw CameraError.Timeout(msg.typeName)
        } finally {
            waiting.remove(id)
        }
    }

    /** Run a command; failures become a notice. Null when it failed. */
    private suspend fun run(msg: ControlMsg): ControlMsg? = try {
        request(msg)
    } catch (e: Exception) {
        if (e is kotlinx.coroutines.CancellationException && e !is TimeoutCancellationException) throw e
        notice = Notice(e.message ?: "Something went wrong.", true)
        null
    }

    suspend fun refreshState() {
        val s = (run(ControlMsg.GetState) as? ControlMsg.State)?.state ?: return
        state = s
        viewers = Viewers(s.viewers - s.playbackViewers, s.playbackViewers)
    }

    private val cloudClient: CloudClient? by lazy {
        val sig = paired.camera.sigPub.fromB64u() ?: return@lazy null
        CloudClient(paired.server, paired.camera.hubId, sig, keys)
    }

    suspend fun refreshRecordings() {
        val nowMs = System.currentTimeMillis()
        val sinceMs = (nowMs - 86_400_000L).coerceAtLeast(0L)
        val mergedSpans = ArrayList<RecordingSpan>()
        val mergedMotion = ArrayList<MotionSpan>()
        var effectiveNow = nowMs

        if (controlReady) {
            val r = runCatching { request(ControlMsg.ListRecordings(sinceMs, nowMs)) }.getOrNull() as? ControlMsg.Recordings
            if (r != null) {
                mergedSpans.addAll(r.spans)
                mergedMotion.addAll(r.motion)
                effectiveNow = r.nowMs
            }
        }
        val cloud = withContext(Dispatchers.IO) { runCatching { cloudClient?.loadTimeline(sinceMs) }.getOrNull() }
        if (cloud != null) {
            cloudSegments = cloud.first
            for (s in cloud.first) mergedSpans.add(RecordingSpan(s.startMs, s.endMs))
            for (m in cloud.second) {
                if (mergedMotion.none { kotlin.math.abs(it.startMs - m.startMs) < 2_000L }) {
                    mergedMotion.add(MotionSpan(m.startMs, m.endMs, m.peak))
                }
            }
        }
        if (mergedSpans.isNotEmpty() || mergedMotion.isNotEmpty()) {
            mergedSpans.sortBy { it.startMs }
            val coalesced = ArrayList<RecordingSpan>()
            for (s in mergedSpans) {
                val last = coalesced.lastOrNull()
                if (last != null && s.startMs <= last.endMs + 3_000L) {
                    coalesced[coalesced.lastIndex] = last.copy(endMs = maxOf(last.endMs, s.endMs))
                } else {
                    coalesced.add(s)
                }
            }
            mergedMotion.sortBy { it.startMs }
            recordings = Recordings(coalesced, mergedMotion, effectiveNow)
        }
    }

    suspend fun setStorageConfig(config: StorageConfig): Boolean {
        val before = state?.storage
        state = state?.copy(storage = config)
        if (run(ControlMsg.SetStorageConfig(config)) != null) {
            refreshStorageStats()
            refreshCloudUsage()
            return true
        }
        state = state?.copy(storage = before)
        return false
    }

    suspend fun refreshStorageStats() {
        val reply = runCatching { request(ControlMsg.GetStorageStats) }.getOrNull() as? ControlMsg.StorageStatsMsg ?: return
        storageStats = reply.stats
        state = state?.copy(storageStats = reply.stats)
    }

    suspend fun refreshCloudUsage() {
        val u = withContext(Dispatchers.IO) { runCatching { cloudClient?.fetchUsage() }.getOrNull() }
        if (u != null) cloudUsage = u
    }

    fun pinSegment(startMs: Long, pinned: Boolean) {
        scope.launch { run(ControlMsg.PinSegment(startMs, pinned)) }
    }

    // MARK: thumbnails

    /** Ask for pictures near these times (`urgent`: ahead of earlier wants,
     *  e.g. under a finger). Wants are batched into one request; a newer
     *  request replaces the camera's queue for us, so it repeats what is
     *  still unanswered. */
    fun wantThumbs(times: List<Long>, tolerance: Long, urgent: Boolean = false) {
        if (!thumbnailsReady) return
        val now = System.currentTimeMillis()
        thumbWants = thumbWants.filter { now - it.atMs <= 10_000 }
        val new = times.filter { t -> !thumbs.isAnswered(t) && thumbWants.none { it.t == t } }
        if (new.isEmpty()) return
        val items = new.map { Want(it, tolerance, now) }
        thumbWants = if (urgent) items + thumbWants else thumbWants + items
        if (thumbFlush != null) return
        thumbFlush = scope.launch {
            delay(60)
            thumbFlush = null
            flushThumbs()
        }
    }

    private fun flushThumbs() {
        val p = peer ?: return
        if (!thumbnailsReady || thumbWants.isEmpty()) return
        val batch = thumbWants.take(ThumbReply.MAX_TIMES)
        thumbReq = (thumbReq + 1) and 0xffff_ffffL
        val msg = ControlMsg.Thumbs(thumbReq, batch.map { it.t }, batch.maxOf { it.tolerance })
        // No id: the camera's ack isn't waited for; the pictures are the answer.
        p.send(ControlFrame(msg).encoded().toByteArray())
    }

    private fun onThumb(data: ByteArray) {
        val r = ThumbReply.parse(data) ?: return
        thumbWants = thumbWants.filter { it.t != r.askedMs }
        scope.launch {
            val small = r.jpeg?.let { withContext(Dispatchers.Default) { ThumbStore.decodeTile(it) } }
            thumbs.add(r, small, System.currentTimeMillis())
            thumbsVersion++
        }
    }

    // MARK: commands

    fun ptz(pan: Int, tilt: Int) {
        scope.launch { run(ControlMsg.Ptz(pan, tilt)) }
    }

    /** Privacy mode: the camera stops watching, listening, recording and
     *  alerting, and turns its lens away. Every viewer hears of it. */
    fun setPrivacy(on: Boolean) {
        val before = state?.privacy
        state = state?.copy(privacy = on) // feels instant; put back if the camera refuses
        if (on) {
            motion = false
            setBoxes(emptyList())
        }
        scope.launch {
            if (run(ControlMsg.SetPrivacy(on)) == null && before != null) state = state?.copy(privacy = before)
        }
    }

    /** Developer mode: SSH into the camera as root with `password` (owner
     *  only; the caller asks for biometrics first). Throws the camera's refusal. */
    suspend fun setDevMode(on: Boolean, password: String?) {
        request(ControlMsg.SetDevMode(on, if (on) password else null))
        refreshState()
    }

    /** Motion tracking: the camera turns to follow what moves. */
    fun setTracking(on: Boolean) {
        val before = state?.tracking
        state = state?.copy(tracking = on)
        scope.launch {
            if (run(ControlMsg.SetTracking(on)) == null) state = state?.copy(tracking = before)
        }
    }

    /** The camera sends an empty list when motion stops; if that is ever
     *  missed, boxes still fade after a few seconds without an update. */
    private fun setBoxes(b: List<MotionBox>) {
        boxesExpiry?.cancel()
        boxesExpiry = null
        if (b != motionBoxes) motionBoxes = b
        if (b.isEmpty()) return
        // The camera repeats unchanged boxes every second.
        boxesExpiry = scope.launch {
            delay(3_000)
            motionBoxes = emptyList()
        }
    }

    fun setNight(m: NightMode) {
        scope.launch { if (run(ControlMsg.Night(m)) != null) state = state?.copy(night = m) }
    }

    suspend fun play(atMs: Double) {
        val start = maxOf(0.0, atMs).toLong()
        val speed = playback?.speed ?: 1.0
        if (run(ControlMsg.Play(start, speed)) != null) {
            setMode(Mode.PLAYBACK, Playback(start.toDouble(), speed, false, System.currentTimeMillis()))
        }
    }

    fun playAt(atMs: Double) {
        scope.launch { play(atMs) }
    }

    fun togglePause() {
        val p = playback ?: return
        scope.launch {
            if (run(if (p.paused) ControlMsg.Resume else ControlMsg.Pause) != null) {
                val now = playback ?: return@launch
                val t = System.currentTimeMillis()
                playback = Playback(now.position(t), now.speed, !p.paused, t)
            }
        }
    }

    fun setSpeed(speed: Double) {
        scope.launch {
            if (run(ControlMsg.SetSpeed(speed)) != null) {
                val now = playback ?: return@launch
                val t = System.currentTimeMillis()
                playback = Playback(now.position(t), speed, now.paused, t)
            }
        }
    }

    fun goLive() {
        scope.launch {
            runCatching { request(ControlMsg.Live) }
            setMode(Mode.LIVE)
        }
    }

    private fun setMode(m: Mode, p: Playback? = null) {
        mode = m
        if (m == Mode.PLAYBACK) setBoxes(emptyList())
        playback = if (m == Mode.PLAYBACK) p else null
        peer?.attach(grabber, m == Mode.PLAYBACK)
        peer?.resetStats()
    }

    /** Hold to talk. The caller has asked for the microphone permission. */
    fun talk(on: Boolean) {
        wantsTalk = on
        val p = peer ?: return
        if (!on) {
            if (talking) {
                p.setTalking(false)
                Rtc.talkAudio(context, false)
            }
            talking = false
            return
        }
        if (talking) return
        if (ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            wantsTalk = false
            notice = Notice("Allow the microphone to talk through the camera.", true)
            return
        }
        Rtc.talkAudio(context, true)
        p.setTalking(true)
        talking = true
    }

    /** A still from the shown stream, decoded on this phone. */
    suspend fun snapshot(): Bitmap? = withContext(Dispatchers.Default) { grabber.snapshot() }

    // MARK: devices

    private fun addPending(r: PendingJoin): Boolean {
        if (!isOwner || pendingJoins.any { it.requestId == r.requestId }) return false
        pendingJoins = pendingJoins + r
        return true
    }

    suspend fun listDevices(): Pair<List<DeviceSummary>, String> {
        val d = request(ControlMsg.ListDevices) as? ControlMsg.Devices ?: throw CameraError.Camera("Unexpected reply.")
        if (isOwner) pendingJoins = d.pending
        return d.devices to d.you
    }

    suspend fun createInvite(): Pair<String, Long> {
        val i = request(ControlMsg.CreateInvite) as? ControlMsg.Invite ?: throw CameraError.Camera("Unexpected reply.")
        return i.secret to i.expiresMs
    }

    suspend fun approve(r: PendingJoin, asOwner: Boolean) {
        request(ControlMsg.ApproveJoin(r.requestId, asOwner))
        pendingJoins = pendingJoins.filter { it.requestId != r.requestId }
    }

    suspend fun deny(r: PendingJoin) {
        request(ControlMsg.DenyJoin(r.requestId))
        pendingJoins = pendingJoins.filter { it.requestId != r.requestId }
    }

    suspend fun revoke(deviceId: String) {
        request(ControlMsg.RevokeDevice(deviceId))
    }
}

/** TURN credentials last 24 h; reuse them for 12. */
object IceCache {
    private val mutex = Mutex()
    private val cache = HashMap<String, Pair<List<Ice.Server>, Long>>()

    suspend fun servers(server: String, camera: String, keys: DeviceKeys): List<Ice.Server> = mutex.withLock {
        val key = "$server|$camera"
        cache[key]?.let { (s, until) -> if (until > System.currentTimeMillis()) return@withLock s }
        val s = Ice.servers(server, camera, keys)
        cache[key] = s to System.currentTimeMillis() + 12 * 3_600_000L
        s
    }
}

/** Recording thumbnails from one camera, kept in memory only while its
 *  session lives (never written to disk). */
class ThumbStore {
    class Thumb(val wallMs: Long, val motion: Boolean, val jpeg: ByteArray, val small: Bitmap)

    private val sorted = ArrayList<Thumb>()

    /** Times the camera has answered (with a picture or none). */
    private val answered = HashSet<Long>()
    private val large = ArrayDeque<Pair<Long, Bitmap>>()

    fun isAnswered(t: Long) = t in answered

    /** A reply arrived (its picture, if any, decoded already). A "none" for a
     *  time in the last two minutes isn't remembered: a picture may still come. */
    fun add(reply: ThumbReply, small: Bitmap?, nowMs: Long) {
        if (reply.jpeg != null || reply.askedMs + 120_000 < nowMs) answered.add(reply.askedMs)
        val jpeg = reply.jpeg ?: return
        if (small == null) return
        val i = index(reply.wallMs)
        if (i < sorted.size && sorted[i].wallMs == reply.wallMs) return
        sorted.add(i, Thumb(reply.wallMs, reply.motion, jpeg, small))
        // Over capacity: drop what is farthest in time from what just came.
        while (sorted.size > CAPACITY) {
            val far = kotlin.math.abs(sorted.first().wallMs - reply.wallMs) > kotlin.math.abs(sorted.last().wallMs - reply.wallMs)
            sorted.removeAt(if (far) 0 else sorted.size - 1)
        }
    }

    /** First index whose time is ≥ `t`. */
    private fun index(t: Long): Int {
        var lo = 0
        var hi = sorted.size
        while (lo < hi) {
            val mid = (lo + hi) / 2
            if (sorted[mid].wallMs < t) lo = mid + 1 else hi = mid
        }
        return lo
    }

    fun nearest(t: Long, within: Long): Thumb? {
        val i = index(t)
        val best = listOf(i - 1, i).filter { it in sorted.indices }.map { sorted[it] }.minByOrNull { kotlin.math.abs(it.wallMs - t) } ?: return null
        return if (kotlin.math.abs(best.wallMs - t) <= within) best else null
    }

    /** The full picture (640x360), decoded on demand; a few are kept. */
    fun full(th: Thumb): Bitmap? {
        large.firstOrNull { it.first == th.wallMs }?.let { return it.second }
        val img = BitmapFactory.decodeByteArray(th.jpeg, 0, th.jpeg.size) ?: return null
        large.addLast(th.wallMs to img)
        if (large.size > 4) large.removeFirst()
        return img
    }

    companion object {
        /** At most this many (~25 KB of JPEG plus a small tile each). */
        const val CAPACITY = 300

        /** A picture as a filmstrip tile (call off the main thread). */
        fun decodeTile(jpeg: ByteArray): Bitmap? {
            val opts = BitmapFactory.Options().apply { inSampleSize = 2 }
            val b = BitmapFactory.decodeByteArray(jpeg, 0, jpeg.size, opts) ?: return null
            return if (b.width <= 240) b else Bitmap.createScaledBitmap(b, 240, 240 * b.height / b.width, true)
        }
    }
}
