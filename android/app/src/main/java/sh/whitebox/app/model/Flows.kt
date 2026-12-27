// Joining a camera with an owner's invite, and setting a new camera up.
// Ports of the iOS app's PairingFlow.swift and SetupFlow.swift.
package sh.whitebox.app.model

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import sh.whitebox.app.store.PairedCamera
import sh.whitebox.kit.CameraChannel
import sh.whitebox.kit.DeviceInfo
import sh.whitebox.kit.DeviceKeys
import sh.whitebox.kit.ErrorCode
import sh.whitebox.kit.HubClient
import sh.whitebox.kit.HubMsg
import sh.whitebox.kit.ReplayCache
import sh.whitebox.kit.SealedMsg
import sh.whitebox.kit.SetupCode
import sh.whitebox.kit.Trust
import sh.whitebox.kit.WhiteboxLink
import sh.whitebox.kit.b64u

/** Joining with an owner's invite, over a guest socket. The camera's keys
 *  come from the invite, so the hub can't stand in for it. */
class PairingFlow(val link: WhiteboxLink, private val keys: DeviceKeys, private val device: DeviceInfo) {
    sealed interface Phase {
        data object Connecting : Phase
        data object Waiting : Phase
        data class Approval(val safety: String) : Phase
        data class Paired(val camera: PairedCamera) : Phase
        data class Failed(val message: String) : Phase
    }

    var phase by mutableStateOf<Phase>(Phase.Connecting)
        private set
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private var hub: HubClient? = null
    private var job: Job? = null
    private val replay = ReplayCache()

    /** The code both phones show (computed locally too, as a check). */
    val localSafety: String get() = Trust.safetyCode(link.sigPub, keys.sigPub)

    fun start() {
        if (job != null) return
        val channel = try {
            CameraChannel(keys, link.camera)
        } catch (_: Exception) {
            phase = Phase.Failed("This code isn't valid.")
            return
        }
        val h = HubClient(link.server, link.hubId, HubClient.Credentials.Guest)
        hub = h
        val msg = SealedMsg.Join(link.secret, device)
        // The give-up, on a clock: the hub may send nothing at all.
        scope.launch {
            delay(11 * 60_000L)
            if (phase !is Phase.Paired) fail("Timed out. Ask for a new code.")
        }
        job = scope.launch {
            h.start()
            h.events.collect { e ->
                when (e) {
                    is HubClient.Event.Connected -> {
                        // Every (re)connect: send again. Guest sockets last 3 minutes, and
                        // the camera answers a repeat with the request's current state.
                        if (phase == Phase.Connecting) phase = Phase.Waiting
                        val frame = try {
                            withContext(Dispatchers.Default) { channel.seal(msg) }
                        } catch (ex: Exception) {
                            fail(ex.message ?: "Couldn't ask to join.")
                            return@collect
                        }
                        h.send(frame)
                    }
                    is HubClient.Event.Frame -> when (val m = e.frame.msg) {
                        is HubMsg.Sealed -> {
                            val body = runCatching { withContext(Dispatchers.Default) { channel.open(m.enc, m.ct) } }.getOrNull() ?: return@collect
                            if (replay.insert(body.n)) handle(body.msg)
                        }
                        is HubMsg.Error -> if (m.code == ErrorCode.CAMERA_OFFLINE) phase = Phase.Failed("${link.name} is offline. ${m.message}")
                        else -> {}
                    }
                    else -> {}
                }
            }
        }
    }

    private fun handle(msg: SealedMsg) {
        when (msg) {
            is SealedMsg.Paired -> {
                // The camera must be the one the code named.
                if (msg.camera.sigPub != link.sigPub.b64u() || msg.camera.kemPub != link.kemPub.b64u()) {
                    fail("The camera's keys don't match the code.")
                    return
                }
                phase = Phase.Paired(PairedCamera(link.server, msg.camera, msg.role))
                stop()
            }
            is SealedMsg.JoinPending -> phase = Phase.Approval(msg.safety)
            is SealedMsg.JoinDenied -> fail("The owner declined this phone.")
            is SealedMsg.Error -> fail(msg.message)
            else -> {}
        }
    }

    private fun fail(m: String) {
        phase = Phase.Failed(m)
        stop()
    }

    fun stop() {
        hub?.stop()
        hub = null
        job = null
        scope.cancel()
    }
}

/** Setting up a camera. This phone shows a small code (a secret, plus Wi-Fi)
 *  to the camera's lens and waits on the hub at the rendezvous the secret
 *  names. The camera, having read it, says hello there: its keys, sealed with
 *  a key from the secret, so only this phone can read or trust them. The phone
 *  then claims the camera with a sealed box (the secret and this phone's keys)
 *  and the camera answers `paired`. */
class SetupFlow(private val keys: DeviceKeys, private val device: DeviceInfo, wifi: SetupCode.Wifi?, val server: String) {
    sealed interface Phase {
        data object Showing : Phase

        /** The camera read the code; claiming it. */
        data class Claiming(val name: String) : Phase
        data class Paired(val camera: PairedCamera) : Phase
        data class Failed(val message: String) : Phase
    }

    val code = SetupCode(wifi = wifi)
    val text: String get() = code.text
    var phase by mutableStateOf<Phase>(Phase.Showing)
        private set

    /** Extra guidance while still showing the code after a while (null: none yet). */
    var hint by mutableStateOf<String?>(null)
        private set
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private var hub: HubClient? = null
    private var job: Job? = null
    private val replay = ReplayCache()

    fun start() {
        if (job != null) return
        val h = HubClient(server, "", HubClient.Credentials.SetupGuest(code.rendezvous))
        hub = h
        // Hints, then the give-up, on a clock: the hub may send nothing at all.
        scope.launch {
            val steps = listOf(
                45_000L to "If the camera chimed when it read the code, keep this screen open. If something goes wrong, it will tell you out loud.",
                3 * 60_000L to "Still waiting. If the camera said it can't join the Wi-Fi, tap Cancel and check the Wi-Fi name and password.",
                20 * 60_000L to null,
            )
            var elapsed = 0L
            for ((at, text) in steps) {
                delay(at - elapsed)
                elapsed = at
                if (phase is Phase.Paired) return@launch
                if (text == null) {
                    fail("The camera didn't finish setting up. It says what went wrong out loud; fix that and try again.")
                    return@launch
                }
                if (phase == Phase.Showing) hint = text
            }
        }
        var channel: CameraChannel? = null
        job = scope.launch {
            h.start()
            h.events.collect { e ->
                val f = (e as? HubClient.Event.Frame)?.frame ?: return@collect
                when (val m = f.msg) {
                    is HubMsg.SetupHello -> {
                        // Repeats every 2 s until we claim; claim again each time
                        // (the guest socket may have been replaced).
                        val ch = runCatching { CameraChannel(keys, code.openHello(m.hello)) }.getOrNull() ?: return@collect
                        channel = ch
                        if (phase == Phase.Showing) phase = Phase.Claiming(ch.camera.name)
                        runCatching { withContext(Dispatchers.Default) { ch.seal(SealedMsg.Claim(code.secret, device)) } }.getOrNull()?.let { h.send(it) }
                    }
                    is HubMsg.Sealed -> {
                        val ch = channel ?: return@collect
                        val body = runCatching { withContext(Dispatchers.Default) { ch.open(m.enc, m.ct) } }.getOrNull() ?: return@collect
                        if (!replay.insert(body.n)) return@collect
                        when (val msg = body.msg) {
                            is SealedMsg.Paired -> if (msg.camera.id == ch.camera.id) {
                                phase = Phase.Paired(PairedCamera(server, msg.camera, msg.role))
                                stop()
                            }
                            is SealedMsg.Error -> fail(msg.message)
                            else -> {}
                        }
                    }
                    else -> {}
                }
            }
        }
    }

    private fun fail(m: String) {
        phase = Phase.Failed(m)
        stop()
    }

    fun stop() {
        hub?.stop()
        hub = null
        job = null
        scope.cancel()
    }

    companion object {
        const val DEFAULT_SERVER = "https://dash.whitebox.sh"
    }
}
