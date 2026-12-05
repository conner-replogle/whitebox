// One WebSocket to the hub (subprotocol whitebox.v2): as a paired device
// (signed token) or as a guest (pairing / asking to join). Reconnects with
// backoff, keeps the socket alive the way whiteboxd and the iOS app do
// (edge-answered pings every 20 s, a deep ping every 60 s that wakes the hub
// object so a redeployed hub drops us and we reconnect to the new one, and a
// socket with nothing received for 45 s counts as dead), and reports events
// on a Flow.
package sh.whitebox.kit

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import okhttp3.HttpUrl
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import java.io.IOException
import java.util.concurrent.TimeUnit

object Http {
    /** Plain requests (TURN credentials). */
    val client: OkHttpClient = OkHttpClient.Builder()
        .connectTimeout(10, TimeUnit.SECONDS)
        .readTimeout(10, TimeUnit.SECONDS)
        .build()

    /** WebSockets: liveness is ours (HubClient.tick), not a read timeout. */
    val sockets: OkHttpClient = client.newBuilder()
        .connectTimeout(15, TimeUnit.SECONDS)
        .readTimeout(0, TimeUnit.MILLISECONDS)
        .build()

    /** `server` (an https origin) with `path` appended. */
    fun url(server: String, path: String): HttpUrl.Builder = server.toHttpUrl().newBuilder().addPathSegments(path)
}

class HubClient(
    private val server: String,
    /** Empty for a phone that just set a camera up and doesn't know its id yet. */
    private val camera: String,
    private val credentials: Credentials,
    private val client: String = "whitebox-android/1.0",
    /** How soon to retry a refused token (a phone mid-setup waits for the camera to publish it). */
    private val unauthorizedRetryMs: Long = 10_000,
) {
    sealed interface Credentials {
        class Device(val keys: DeviceKeys) : Credentials
        data object Guest : Credentials

        /** Setting a camera up: wait at this rendezvous for its hello. */
        class SetupGuest(val rendezvous: String) : Credentials
    }

    sealed interface Event {
        data object Connecting : Event
        data class Connected(val peerId: String) : Event
        data class Frame(val frame: HubFrame) : Event
        data class Disconnected(val reason: String) : Event

        /** The hub refused the device token: not (or no longer) paired. */
        data object Unauthorized : Event
    }

    private val channel = Channel<Event>(Channel.UNLIMITED)

    /** One collector only. */
    val events: Flow<Event> = channel.receiveAsFlow()

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var loop: Job? = null

    @Volatile
    private var socket: WebSocket? = null

    @Volatile
    private var welcomed = false

    @Synchronized
    fun start() {
        if (loop != null) return
        loop = scope.launch { run() }
    }

    fun stop() {
        synchronized(this) {
            loop?.cancel()
            loop = null
        }
        socket?.close(1001, null)
        socket = null
        channel.close()
        scope.cancel()
    }

    val isConnected: Boolean get() = socket != null && welcomed

    /** False when there is no socket (the frame is dropped). */
    fun send(frame: HubFrame): Boolean = socket?.send(frame.encoded()) ?: false

    private fun emit(e: Event) {
        channel.trySend(e)
    }

    private suspend fun run() {
        var backoff = 1_000L
        while (scope.isActive) {
            emit(Event.Connecting)
            val started = System.currentTimeMillis()
            when (val outcome = session()) {
                Outcome.Unauthorized -> {
                    emit(Event.Unauthorized)
                    backoff = unauthorizedRetryMs
                    delay(backoff)
                    continue
                }
                is Outcome.Closed -> emit(Event.Disconnected(outcome.reason))
            }
            // Reset only after a connection that lasted, or a flapping link becomes a hot loop.
            if (System.currentTimeMillis() - started > 60_000) backoff = 1_000
            delay(backoff)
            backoff = minOf(backoff * 2, 30_000)
        }
    }

    private sealed interface Outcome {
        data class Closed(val reason: String) : Outcome
        data object Unauthorized : Outcome
    }

    private fun request(): Request {
        val url = Http.url(server, "api/ws")
        if (camera.isNotEmpty()) url.addQueryParameter("camera", camera)
        val r = Request.Builder().header("Sec-WebSocket-Protocol", Wire.SUBPROTOCOL)
        when (val c = credentials) {
            is Credentials.Device -> r.header("Authorization", HubAuth.header(c.keys, camera, HubAuth.Purpose.WS))
            Credentials.Guest -> url.addQueryParameter("guest", "1")
            is Credentials.SetupGuest -> {
                url.addQueryParameter("guest", "1")
                url.addQueryParameter("rendezvous", c.rendezvous)
            }
        }
        return r.url(url.build()).build()
    }

    /** Liveness of one socket. */
    private class Live {
        @Volatile var lastRx = System.currentTimeMillis()
        @Volatile var lastPing = System.currentTimeMillis()
        @Volatile var lastDeep = System.currentTimeMillis()
        @Volatile var deepId: Long? = null
        @Volatile var deepSent = 0L
    }

    private var nextId = 1L

    private suspend fun session(): Outcome {
        val request = try {
            request()
        } catch (e: Exception) {
            return Outcome.Closed(e.message ?: "could not sign in")
        }
        val done = CompletableDeferred<Outcome>()
        val live = Live()
        val role = if (credentials is Credentials.Device) "device" else "guest"
        val hello = HubFrame(HubMsg.Hello(role, client)).encoded()
        welcomed = false
        val ws = Http.sockets.newWebSocket(request, object : WebSocketListener() {
            override fun onOpen(webSocket: WebSocket, response: Response) {
                webSocket.send(hello)
            }

            override fun onMessage(webSocket: WebSocket, text: String) {
                live.lastRx = System.currentTimeMillis()
                val frame = try {
                    HubFrame.decode(text)
                } catch (_: Exception) {
                    return
                }
                val msg = frame.msg
                if (msg is HubMsg.Pong && frame.id != null && frame.id == live.deepId) {
                    live.deepId = null
                    return
                }
                if (msg is HubMsg.Welcome) {
                    welcomed = true
                    emit(Event.Connected(msg.peerId))
                    return
                }
                emit(Event.Frame(frame))
            }

            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                webSocket.close(1000, null)
                // 4003: this device was removed from the camera.
                done.complete(if (code == 4003) Outcome.Unauthorized else Outcome.Closed(reason.ifEmpty { "closed ($code)" }))
            }

            override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
                done.complete(if (code == 4003) Outcome.Unauthorized else Outcome.Closed(reason.ifEmpty { "closed ($code)" }))
            }

            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                done.complete(if (response?.code == 401) Outcome.Unauthorized else Outcome.Closed(t.message ?: "connection failed"))
            }
        })
        socket = ws
        val keepalive = scope.launch {
            while (isActive) {
                delay(5_000)
                tick(ws, live)
            }
        }
        try {
            return done.await()
        } finally {
            keepalive.cancel()
            if (socket === ws) socket = null
            welcomed = false
            ws.cancel()
        }
    }

    /** A socket bound to a vanished address never errors on its own, so
     *  silence and unanswered deep pings are what end it. */
    private fun tick(ws: WebSocket, live: Live) {
        val now = System.currentTimeMillis()
        if (now - live.lastRx > 45_000) {
            ws.cancel()
            return
        }
        if (live.deepId != null) {
            if (now - live.deepSent > 15_000) ws.cancel()
        } else if (now - live.lastDeep > 60_000) {
            val id = nextId++
            live.deepId = id
            live.deepSent = now
            live.lastDeep = now
            ws.send(HubFrame(HubMsg.Ping, id = id).encoded())
        }
        if (now - live.lastPing > 20_000) {
            live.lastPing = now
            ws.send(Wire.PING_TEXT)
        }
    }
}

/** `GET /api/ice` for a paired device: STUN/TURN servers with short-lived credentials. */
object Ice {
    data class Server(val urls: List<String>, val username: String?, val credential: String?)

    suspend fun servers(server: String, camera: String, keys: DeviceKeys): List<Server> = withContext(Dispatchers.IO) {
        val url = Http.url(server, "api/ice").addQueryParameter("camera", camera).build()
        val req = Request.Builder().url(url).header("Authorization", HubAuth.header(keys, camera, HubAuth.Purpose.ICE)).build()
        Http.client.newCall(req).execute().use { resp ->
            if (resp.code != 200) throw IOException("The relay refused TURN credentials (${resp.code}).")
            parse(resp.body?.string() ?: "")
        }
    }

    fun parse(text: String): List<Server> = Wire.parse(text)["iceServers"]!!.jsonArray.map { e ->
        val o = e.jsonObject
        val urls = when (val u = o["urls"]) {
            is JsonPrimitive -> listOf(u.content)
            is JsonArray -> u.map { it.jsonPrimitive.content }
            else -> emptyList()
        }
        Server(urls, o["username"]?.jsonPrimitive?.content, o["credential"]?.jsonPrimitive?.content)
    }
}
