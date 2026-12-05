// One WebRTC connection to a camera, in the layout whiteboxd expects (the same
// as the iOS app's PeerConnection.swift): four m-lines in a fixed order (live
// video, live audio sendrecv for talk-back, recorded video, recorded audio)
// plus the "control" data channel, and a "thumbs" one the camera sends
// recording thumbnails on. The camera plays recordings on the second pair
// while live pauses for us.
//
// Signaling is the caller's job (sealed through the hub); this type only
// produces an offer whose candidates have settled and accepts the answer.
package sh.whitebox.app.webrtc

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Matrix
import android.media.AudioAttributes
import android.media.AudioDeviceInfo
import android.media.AudioManager
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.delay
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeoutOrNull
import org.webrtc.AudioSource
import org.webrtc.AudioTrack
import org.webrtc.DataChannel
import org.webrtc.DefaultVideoDecoderFactory
import org.webrtc.DefaultVideoEncoderFactory
import org.webrtc.EglBase
import org.webrtc.IceCandidate
import org.webrtc.MediaConstraints
import org.webrtc.MediaStream
import org.webrtc.MediaStreamTrack
import org.webrtc.PeerConnection
import org.webrtc.PeerConnectionFactory
import org.webrtc.RtpTransceiver
import org.webrtc.SdpObserver
import org.webrtc.SessionDescription
import org.webrtc.VideoFrame
import org.webrtc.VideoSink
import org.webrtc.VideoTrack
import org.webrtc.audio.JavaAudioDeviceModule
import sh.whitebox.kit.Ice
import sh.whitebox.kit.Wire
import java.nio.ByteBuffer
import java.util.concurrent.Executors
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException

/** The process's one WebRTC factory and EGL context (made on first use). */
object Rtc {
    private var app: Context? = null
    val egl: EglBase by lazy { EglBase.create() }

    val factory: PeerConnectionFactory by lazy {
        val context = app ?: error("Rtc.init first")
        PeerConnectionFactory.initialize(PeerConnectionFactory.InitializationOptions.builder(context).createInitializationOptions())
        // Camera audio plays as media (loudspeaker or headphones, media
        // volume), not as a call on the earpiece. The microphone opens only
        // while a talk track is attached (Peer.setTalking).
        val adm = JavaAudioDeviceModule.builder(context)
            .setUseHardwareAcousticEchoCanceler(true)
            .setUseHardwareNoiseSuppressor(true)
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                    .build(),
            )
            .createAudioDeviceModule()
        PeerConnectionFactory.builder()
            .setAudioDeviceModule(adm)
            .setVideoDecoderFactory(DefaultVideoDecoderFactory(egl.eglBaseContext))
            .setVideoEncoderFactory(DefaultVideoEncoderFactory(egl.eglBaseContext, true, true))
            .createPeerConnectionFactory()
    }

    /** Native teardown blocks; it never runs on the main thread. */
    val closer = Executors.newSingleThreadExecutor { Thread(it, "whitebox-rtc-close") }

    fun init(context: Context) {
        app = context.applicationContext
    }

    /** While talking: a call-style audio mode, so the phone's echo canceller
     *  runs, with the loudspeaker (or a headset) as the route. */
    fun talkAudio(context: Context, on: Boolean) {
        val am = context.getSystemService(AudioManager::class.java) ?: return
        if (on) {
            am.mode = AudioManager.MODE_IN_COMMUNICATION
            val devices = am.availableCommunicationDevices
            val headset = devices.firstOrNull {
                it.type in setOf(AudioDeviceInfo.TYPE_WIRED_HEADSET, AudioDeviceInfo.TYPE_BLUETOOTH_SCO, AudioDeviceInfo.TYPE_USB_HEADSET, AudioDeviceInfo.TYPE_BLE_HEADSET)
            }
            (headset ?: devices.firstOrNull { it.type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER })?.let { am.setCommunicationDevice(it) }
        } else {
            am.clearCommunicationDevice()
            am.mode = AudioManager.MODE_NORMAL
        }
    }
}

/** Events from WebRTC's threads (the session moves them to the main thread). */
sealed interface PeerEvent {
    data class Connection(val state: PeerConnection.PeerConnectionState) : PeerEvent
    data object ControlOpen : PeerEvent
    data object ControlClosed : PeerEvent
    class Control(val data: ByteArray) : PeerEvent
    data object ThumbsOpen : PeerEvent

    /** A binary `ThumbReply` from the thumbs channel. */
    class Thumb(val data: ByteArray) : PeerEvent
    data class Candidate(val useful: Boolean) : PeerEvent
    data object GatheringComplete : PeerEvent
}

data class StreamStats(val width: Int?, val height: Int?, val fps: Double, val kbps: Double)

sealed class CameraError(message: String) : Exception(message) {
    class WebRtc(m: String) : CameraError("Video connection failed: $m.")
    class NotConnected : CameraError("Not connected to the camera.")
    class Camera(m: String) : CameraError(m)
    class Timeout(what: String) : CameraError("The camera didn't answer ($what).")
}

class Peer(iceServers: List<Ice.Server>, relayOnly: Boolean = false, private val onEvent: (PeerEvent) -> Unit) {
    private val pc: PeerConnection
    private val dc: DataChannel
    private val thumbsDc: DataChannel?
    private val transceivers: List<RtpTransceiver>
    private val liveVideo: VideoTrack?
    private val recVideo: VideoTrack?
    private val liveAudio: AudioTrack?
    private val recAudio: AudioTrack?
    private var micSource: AudioSource? = null
    private var micTrack: AudioTrack? = null
    private val sinks = HashMap<VideoSink, Boolean>()

    @Volatile
    private var closed = false

    @Volatile
    private var usefulCandidate = false

    @Volatile
    private var lastCandidate = 0L

    @Volatile
    private var gatheringDone = false
    private var lastBytes = 0.0
    private var lastTs = 0.0

    init {
        val config = PeerConnection.RTCConfiguration(
            iceServers.map { s ->
                PeerConnection.IceServer.builder(s.urls).apply {
                    s.username?.let { setUsername(it) }
                    s.credential?.let { setPassword(it) }
                }.createIceServer()
            },
        ).apply {
            sdpSemantics = PeerConnection.SdpSemantics.UNIFIED_PLAN
            bundlePolicy = PeerConnection.BundlePolicy.MAXBUNDLE
            rtcpMuxPolicy = PeerConnection.RtcpMuxPolicy.REQUIRE
            continualGatheringPolicy = PeerConnection.ContinualGatheringPolicy.GATHER_ONCE
            iceTransportsType = if (relayOnly) PeerConnection.IceTransportsType.RELAY else PeerConnection.IceTransportsType.ALL
        }
        pc = Rtc.factory.createPeerConnection(config, Observer()) ?: throw CameraError.WebRtc("could not create a peer connection")
        fun transceiver(kind: MediaStreamTrack.MediaType, dir: RtpTransceiver.RtpTransceiverDirection): RtpTransceiver =
            pc.addTransceiver(kind, RtpTransceiver.RtpTransceiverInit(dir)) ?: throw CameraError.WebRtc("could not add a transceiver")
        // Order matters: live pair first, recorded pair second.
        val liveV = transceiver(MediaStreamTrack.MediaType.MEDIA_TYPE_VIDEO, RtpTransceiver.RtpTransceiverDirection.RECV_ONLY)
        val liveA = transceiver(MediaStreamTrack.MediaType.MEDIA_TYPE_AUDIO, RtpTransceiver.RtpTransceiverDirection.SEND_RECV)
        val recV = transceiver(MediaStreamTrack.MediaType.MEDIA_TYPE_VIDEO, RtpTransceiver.RtpTransceiverDirection.RECV_ONLY)
        val recA = transceiver(MediaStreamTrack.MediaType.MEDIA_TYPE_AUDIO, RtpTransceiver.RtpTransceiverDirection.RECV_ONLY)
        transceivers = listOf(liveV, liveA, recV, recA)
        val init = DataChannel.Init().apply { ordered = true }
        dc = pc.createDataChannel(Wire.CONTROL_CHANNEL, init) ?: throw CameraError.WebRtc("could not open the control channel")
        dc.registerObserver(ChannelObserver(dc, thumbs = false))
        // Its own channel: a burst of pictures never queues ahead of control replies.
        thumbsDc = pc.createDataChannel(Wire.THUMBS_CHANNEL, DataChannel.Init().apply { ordered = true })
        thumbsDc?.registerObserver(ChannelObserver(thumbsDc, thumbs = true))
        liveVideo = liveV.receiver.track() as? VideoTrack
        recVideo = recV.receiver.track() as? VideoTrack
        liveAudio = liveA.receiver.track() as? AudioTrack
        recAudio = recA.receiver.track() as? AudioTrack
    }

    private fun emit(e: PeerEvent) {
        if (!closed) onEvent(e)
    }

    /** Create the offer and wait until it carries the candidates worth having
     *  (non-trickle). Once a server-reflexive or relay candidate is in, send
     *  after 150 ms without a new one; never wait more than 1.5 s. Gathering
     *  often never reports "complete" with Cloudflare's STUN/TURN list. */
    suspend fun makeOffer(): String {
        val offer = suspendCancellableCoroutine { c ->
            pc.createOffer(object : SdpAdapter() {
                override fun onCreateSuccess(sdp: SessionDescription) = c.resume(sdp)
                override fun onCreateFailure(error: String?) = c.resumeWithException(CameraError.WebRtc(error ?: "no offer"))
            }, MediaConstraints())
        }
        suspendCancellableCoroutine { c ->
            pc.setLocalDescription(object : SdpAdapter() {
                override fun onSetSuccess() = c.resume(Unit)
                override fun onSetFailure(error: String?) = c.resumeWithException(CameraError.WebRtc(error ?: "no local description"))
            }, offer)
        }
        val started = System.currentTimeMillis()
        while (System.currentTimeMillis() - started < 1_500) {
            if (gatheringDone) break
            if (usefulCandidate && System.currentTimeMillis() - lastCandidate > 150) break
            delay(25)
        }
        return pc.localDescription?.description ?: throw CameraError.WebRtc("no local description")
    }

    fun noteCandidate(useful: Boolean) {
        lastCandidate = System.currentTimeMillis()
        usefulCandidate = usefulCandidate || useful
    }

    fun noteGatheringComplete() {
        gatheringDone = true
    }

    suspend fun accept(answer: String) = suspendCancellableCoroutine { c ->
        pc.setRemoteDescription(object : SdpAdapter() {
            override fun onSetSuccess() = c.resume(Unit)
            override fun onSetFailure(error: String?) = c.resumeWithException(CameraError.WebRtc(error ?: "bad answer"))
        }, SessionDescription(SessionDescription.Type.ANSWER, answer))
    }

    val hasAnswer: Boolean get() = !closed && pc.remoteDescription != null

    fun send(data: ByteArray): Boolean = !closed && dc.state() == DataChannel.State.OPEN && dc.send(DataChannel.Buffer(ByteBuffer.wrap(data), false))

    /** Show the live (or recorded) picture in `sink`; moves it if it showed the other. */
    @Synchronized
    fun attach(sink: VideoSink, playback: Boolean) {
        if (closed || sinks[sink] == playback) return
        detach(sink)
        (if (playback) recVideo else liveVideo)?.addSink(sink)
        sinks[sink] = playback
    }

    @Synchronized
    fun detach(sink: VideoSink) {
        val was = sinks.remove(sink) ?: return
        if (!closed) (if (was) recVideo else liveVideo)?.removeSink(sink)
    }

    /** Talk-back: the microphone track is attached only while talking, so the
     *  microphone (and its indicator) is off the rest of the time. */
    fun setTalking(on: Boolean) {
        if (closed) return
        val sender = transceivers[1].sender
        if (on) {
            if (micTrack == null) {
                micSource = Rtc.factory.createAudioSource(MediaConstraints())
                micTrack = Rtc.factory.createAudioTrack("talk", micSource)
            }
            micTrack?.setEnabled(true)
            sender.setTrack(micTrack, false)
        } else {
            micTrack?.setEnabled(false)
            sender.setTrack(null, false)
        }
    }

    fun setSoundOn(on: Boolean) {
        if (closed) return
        liveAudio?.setEnabled(on)
        recAudio?.setEnabled(on)
    }

    /** Video stats of the shown track (m-line 0 live, 2 recorded). */
    suspend fun videoStats(playback: Boolean): StreamStats? {
        if (closed) return null
        val mid = transceivers[if (playback) 2 else 0].mid
        val report = suspendCancellableCoroutine { c -> pc.getStats { c.resume(it) } }
        for (s in report.statsMap.values) {
            if (s.type != "inbound-rtp") continue
            val v = s.members
            if (v["kind"] != "video" || v["mid"] != mid) continue
            val bytes = (v["bytesReceived"] as? Number)?.toDouble() ?: continue
            if (bytes <= 0) continue
            val ts = s.timestampUs / 1000
            val prev = lastBytes to lastTs
            lastBytes = bytes
            lastTs = ts
            if (prev.second <= 0 || ts <= prev.second) return null
            return StreamStats(
                width = (v["frameWidth"] as? Number)?.toInt(),
                height = (v["frameHeight"] as? Number)?.toInt(),
                fps = (v["framesPerSecond"] as? Number)?.toDouble() ?: 0.0,
                kbps = (bytes - prev.first) * 8 / (ts - prev.second),
            )
        }
        return null
    }

    fun resetStats() {
        lastBytes = 0.0
        lastTs = 0.0
    }

    fun close() {
        synchronized(this) {
            if (closed) return
            for ((sink, playback) in sinks) (if (playback) recVideo else liveVideo)?.removeSink(sink)
            sinks.clear()
            closed = true
        }
        Rtc.closer.execute {
            runCatching { transceivers[1].sender.setTrack(null, false) }
            dc.unregisterObserver()
            thumbsDc?.unregisterObserver()
            dc.close()
            thumbsDc?.close()
            pc.close()
            dc.dispose()
            thumbsDc?.dispose()
            pc.dispose()
            micTrack?.dispose()
            micSource?.dispose()
        }
    }

    private inner class ChannelObserver(private val channel: DataChannel, private val thumbs: Boolean) : DataChannel.Observer {
        override fun onBufferedAmountChange(previousAmount: Long) {}

        override fun onStateChange() {
            val state = channel.state()
            if (thumbs) {
                if (state == DataChannel.State.OPEN) emit(PeerEvent.ThumbsOpen)
                return
            }
            when (state) {
                DataChannel.State.OPEN -> emit(PeerEvent.ControlOpen)
                DataChannel.State.CLOSED -> emit(PeerEvent.ControlClosed)
                else -> {}
            }
        }

        override fun onMessage(buffer: DataChannel.Buffer) {
            val bytes = ByteArray(buffer.data.remaining()).also { buffer.data.get(it) }
            emit(if (thumbs) PeerEvent.Thumb(bytes) else PeerEvent.Control(bytes))
        }
    }

    private inner class Observer : PeerConnection.Observer {
        override fun onConnectionChange(newState: PeerConnection.PeerConnectionState) = emit(PeerEvent.Connection(newState))

        override fun onIceCandidate(candidate: IceCandidate) =
            emit(PeerEvent.Candidate(candidate.sdp.contains(" typ srflx") || candidate.sdp.contains(" typ relay")))

        override fun onIceGatheringChange(state: PeerConnection.IceGatheringState) {
            if (state == PeerConnection.IceGatheringState.COMPLETE) emit(PeerEvent.GatheringComplete)
        }

        override fun onSignalingChange(state: PeerConnection.SignalingState) {}
        override fun onIceConnectionChange(state: PeerConnection.IceConnectionState) {}
        override fun onIceConnectionReceivingChange(receiving: Boolean) {}
        override fun onIceCandidatesRemoved(candidates: Array<out IceCandidate>) {}
        override fun onAddStream(stream: MediaStream) {}
        override fun onRemoveStream(stream: MediaStream) {}
        override fun onDataChannel(channel: DataChannel) {}
        override fun onRenegotiationNeeded() {}
    }

    private open class SdpAdapter : SdpObserver {
        override fun onCreateSuccess(sdp: SessionDescription) {}
        override fun onSetSuccess() {}
        override fun onCreateFailure(error: String?) {}
        override fun onSetFailure(error: String?) {}
    }
}

/** Takes a photo from a track: the next frame decoded on the phone, copied
 *  out. It never keeps a frame. A hardware decoder hands out one picture at a
 *  time and decodes nothing more until it gets it back, so holding the latest
 *  frame (as the iOS app does) froze the video after its first picture. */
class FrameGrabber : VideoSink {
    private class Grab(val i420: VideoFrame.I420Buffer, val rotation: Int)

    private var waiting: CompletableDeferred<Grab?>? = null

    override fun onFrame(f: VideoFrame) {
        val want = synchronized(this) { waiting.also { waiting = null } } ?: return
        val i420 = f.buffer.toI420()
        if (i420 == null || !want.complete(Grab(i420, f.rotation))) i420?.release()
    }

    @Synchronized
    fun clear() {
        waiting?.complete(null)
        waiting = null
    }

    /** The next frame as an upright bitmap (BT.709, limited range), or null
     *  if none arrives within 2 s (no video, or a paused recording). */
    suspend fun snapshot(): Bitmap? {
        val want = CompletableDeferred<Grab?>()
        synchronized(this) {
            waiting?.complete(null)
            waiting = want
        }
        val grab = withTimeoutOrNull(2_000) { want.await() }
        if (grab == null) {
            synchronized(this) { if (waiting === want) waiting = null }
            // A frame may have come in just as the wait ran out.
            if (!want.complete(null)) want.getCompleted()?.i420?.release()
            return null
        }
        val i420 = grab.i420
        try {
            val w = i420.width
            val h = i420.height
            val y = i420.dataY
            val u = i420.dataU
            val v = i420.dataV
            val px = IntArray(w * h)
            for (row in 0 until h) {
                val yRow = row * i420.strideY
                val cRow = (row / 2)
                for (col in 0 until w) {
                    val yy = ((y.get(yRow + col).toInt() and 0xff) - 16) * 1.164f
                    val cu = (u.get(cRow * i420.strideU + col / 2).toInt() and 0xff) - 128
                    val cv = (v.get(cRow * i420.strideV + col / 2).toInt() and 0xff) - 128
                    val r = (yy + 1.793f * cv).toInt().coerceIn(0, 255)
                    val g = (yy - 0.213f * cu - 0.533f * cv).toInt().coerceIn(0, 255)
                    val b = (yy + 2.112f * cu).toInt().coerceIn(0, 255)
                    px[row * w + col] = (0xff shl 24) or (r shl 16) or (g shl 8) or b
                }
            }
            val bmp = Bitmap.createBitmap(px, w, h, Bitmap.Config.ARGB_8888)
            if (grab.rotation == 0) return bmp
            return Bitmap.createBitmap(bmp, 0, 0, w, h, Matrix().apply { postRotate(grab.rotation.toFloat()) }, true)
        } finally {
            i420.release()
        }
    }
}
