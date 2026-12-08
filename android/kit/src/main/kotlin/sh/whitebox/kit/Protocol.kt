// The whitebox wire protocol, v2: Kotlin mirror of crates/wb-proto (the source
// of truth) and of the iOS WhiteboxKit. Same rules: receivers ignore unknown
// fields and map unknown message types to `Unknown`; the golden fixtures in
// proto/fixtures are checked by the tests.
package sh.whitebox.kit

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonObjectBuilder
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.double
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long

object Wire {
    const val VERSION = 2
    const val SUBPROTOCOL = "whitebox.v2"
    const val CONTROL_CHANNEL = "control"

    /** Recording thumbnails, binary, camera → phone (see `ThumbReply`). */
    const val THUMBS_CHANNEL = "thumbs"

    /** Exact keepalive text the hub answers at the edge. */
    const val PING_TEXT = """{"v":2,"type":"ping"}"""

    internal fun parse(text: String): JsonObject = Json.parseToJsonElement(text).jsonObject
}

class WireError(message: String) : Exception(message)

// MARK: - JSON helpers

private fun JsonObject.field(k: String): JsonElement = this[k]?.takeUnless { it is JsonNull } ?: throw WireError("missing $k")
private fun JsonObject.has(k: String) = this[k] != null && this[k] !is JsonNull
private fun JsonObject.str(k: String): String = field(k).jsonPrimitive.let { if (it.isString) it.content else throw WireError("$k: not a string") }
private fun JsonObject.optStr(k: String): String? = if (has(k)) str(k) else null
private fun JsonObject.long(k: String): Long = field(k).jsonPrimitive.long
private fun JsonObject.optLong(k: String): Long? = if (has(k)) long(k) else null
private fun JsonObject.int(k: String): Int = field(k).jsonPrimitive.int
private fun JsonObject.dbl(k: String): Double = field(k).jsonPrimitive.double
private fun JsonObject.bool(k: String): Boolean = field(k).jsonPrimitive.booleanOrNull ?: throw WireError("$k: not a bool")
private fun JsonObject.obj(k: String): JsonObject = field(k).jsonObject
private fun JsonObject.arr(k: String): JsonArray = field(k).jsonArray
private fun <T> JsonObject.list(k: String, f: (JsonObject) -> T): List<T> = arr(k).map { f(it.jsonObject) }

private fun JsonObjectBuilder.put(k: String, v: String?) { if (v != null) put(k, JsonPrimitive(v)) }
private fun JsonObjectBuilder.put(k: String, v: Number?) { if (v != null) put(k, JsonPrimitive(v)) }
private fun JsonObjectBuilder.put(k: String, v: Boolean?) { if (v != null) put(k, JsonPrimitive(v)) }
private fun JsonObjectBuilder.put(k: String, v: JsonElement?) { if (v != null) put(k, v) }
private fun <T> JsonObjectBuilder.putList(k: String, items: List<T>, f: (T) -> JsonElement) =
    put(k, buildJsonArray { items.forEach { add(f(it)) } })

// MARK: - Shared types

enum class ErrorCode(val wire: String) {
    BAD_REQUEST("bad_request"), UNAUTHORIZED("unauthorized"), UNSUPPORTED_VERSION("unsupported_version"),
    CAMERA_OFFLINE("camera_offline"), BUSY("busy"), NOT_FOUND("not_found"), UNAVAILABLE("unavailable"),
    INTERNAL("internal"), UNKNOWN("unknown");

    companion object {
        fun of(s: String) = entries.firstOrNull { it.wire == s } ?: UNKNOWN
    }
}

enum class NightMode(val wire: String) {
    DAY("day"), NIGHT("night"), AUTO("auto");

    companion object {
        fun of(s: String) = entries.firstOrNull { it.wire == s } ?: throw WireError("night mode $s")
    }
}

enum class DeviceRole(val wire: String) {
    OWNER("owner"), MEMBER("member");

    companion object {
        fun of(s: String) = entries.firstOrNull { it.wire == s } ?: throw WireError("role $s")
    }
}

data class PtzState(val pan: Int, val tilt: Int, val panMax: Long, val tiltMax: Long) {
    fun json() = buildJsonObject { put("pan", pan); put("tilt", tilt); put("pan_max", panMax); put("tilt_max", tiltMax) }

    companion object {
        fun from(o: JsonObject) = PtzState(o.int("pan"), o.int("tilt"), o.long("pan_max"), o.long("tilt_max"))
    }
}

data class CameraState(
    val version: String,
    val night: NightMode? = null,
    val ptz: PtzState? = null,
    val recording: Boolean = false,
    val talkback: Boolean = false,
    val viewers: Int = 0,
    val playbackViewers: Int = 0,
    /** Motion tracking on or off; null if the camera can't track. */
    val tracking: Boolean? = null,
    /** Recordings have thumbnails (`ControlMsg.Thumbs`). */
    val thumbnails: Boolean = false,
    /** Privacy mode: no live video, recording, motion or alerts. */
    val privacy: Boolean = false,
    /** Developer mode: SSH as root with the owner's password. */
    val devMode: Boolean = false,
    /** While developer mode is on: where to `ssh root@`. */
    val sshAddress: String? = null,
    /** The camera's name (`ControlMsg.SetName`); null from older cameras. */
    val name: String? = null,
    /** The installed firmware's version or tag. */
    val firmware: String? = null,
    /** GitHub `owner/repo` its signed updates come from; null if it has none. */
    val otaRepo: String? = null,
    /** A firmware update that is running or failed. */
    val ota: OtaStatus? = null,
    /** Configurable smart local retention & E2E cloud storage settings. */
    val storage: StorageConfig? = null,
    /** Live local SD + cloud R2 usage snapshot. */
    val storageStats: StorageStats? = null,
) {
    fun json() = buildJsonObject {
        put("version", version)
        put("night", night?.wire)
        put("ptz", ptz?.json())
        put("recording", recording)
        put("talkback", talkback)
        put("viewers", viewers)
        put("playback_viewers", playbackViewers)
        put("tracking", tracking)
        put("thumbnails", thumbnails)
        put("privacy", privacy)
        put("dev_mode", devMode)
        put("ssh_address", sshAddress)
        put("name", name)
        put("firmware", firmware)
        put("ota_repo", otaRepo)
        put("ota", ota?.json())
        put("storage", storage?.json())
        put("storage_stats", storageStats?.json())
    }

    companion object {
        fun from(o: JsonObject) = CameraState(
            version = o.str("version"),
            night = o.optStr("night")?.let(NightMode::of),
            ptz = if (o.has("ptz")) PtzState.from(o.obj("ptz")) else null,
            recording = if (o.has("recording")) o.bool("recording") else false,
            talkback = if (o.has("talkback")) o.bool("talkback") else false,
            viewers = if (o.has("viewers")) o.int("viewers") else 0,
            playbackViewers = if (o.has("playback_viewers")) o.int("playback_viewers") else 0,
            tracking = if (o.has("tracking")) o.bool("tracking") else null,
            thumbnails = if (o.has("thumbnails")) o.bool("thumbnails") else false,
            privacy = if (o.has("privacy")) o.bool("privacy") else false,
            devMode = if (o.has("dev_mode")) o.bool("dev_mode") else false,
            sshAddress = o.optStr("ssh_address"),
            name = o.optStr("name"),
            firmware = o.optStr("firmware"),
            otaRepo = o.optStr("ota_repo"),
            ota = if (o.has("ota")) OtaStatus.from(o.obj("ota")) else null,
            storage = if (o.has("storage")) StorageConfig.from(o.obj("storage")) else null,
            storageStats = if (o.has("storage_stats")) StorageStats.from(o.obj("storage_stats")) else null,
        )
    }
}

enum class CloudMode(val wire: String, val label: String) {
    OFF("off", "Off"),
    EVENTS("events", "Events Only"),
    CONTINUOUS("continuous", "24/7 Continuous"),
    UNKNOWN("unknown", "Unknown");

    companion object {
        val choices = listOf(CONTINUOUS, EVENTS, OFF)
        fun of(s: String) = entries.firstOrNull { it.wire == s } ?: UNKNOWN
    }
}

data class StorageConfig(
    val smartRetention: Boolean = true,
    val hotWindowHours: Int = 12,
    val hotReservePct: Int = 15,
    val contextPadSecs: Int = 15,
    val cloudEnabled: Boolean = false,
    val cloudMode: CloudMode = CloudMode.CONTINUOUS,
    val cloudMaxMb: Long = 10_240,
    val cloudRetentionDays: Int = 30,
    val cloudSmartRetention: Boolean = true,
    val cloudPauseOnLive: Boolean = true,
) {
    fun json() = buildJsonObject {
        put("smart_retention", smartRetention)
        put("hot_window_hours", hotWindowHours)
        put("hot_reserve_pct", hotReservePct)
        put("context_pad_secs", contextPadSecs)
        put("cloud_enabled", cloudEnabled)
        put("cloud_mode", cloudMode.wire)
        put("cloud_max_mb", cloudMaxMb)
        put("cloud_retention_days", cloudRetentionDays)
        put("cloud_smart_retention", cloudSmartRetention)
        put("cloud_pause_on_live", cloudPauseOnLive)
    }

    companion object {
        fun from(o: JsonObject) = StorageConfig(
            smartRetention = if (o.has("smart_retention")) o.bool("smart_retention") else true,
            hotWindowHours = if (o.has("hot_window_hours")) o.int("hot_window_hours") else 12,
            hotReservePct = if (o.has("hot_reserve_pct")) o.int("hot_reserve_pct") else 15,
            contextPadSecs = if (o.has("context_pad_secs")) o.int("context_pad_secs") else 15,
            cloudEnabled = if (o.has("cloud_enabled")) o.bool("cloud_enabled") else false,
            cloudMode = o.optStr("cloud_mode")?.let(CloudMode::of) ?: CloudMode.CONTINUOUS,
            cloudMaxMb = if (o.has("cloud_max_mb")) o.long("cloud_max_mb") else 10_240L,
            cloudRetentionDays = if (o.has("cloud_retention_days")) o.int("cloud_retention_days") else 30,
            cloudSmartRetention = if (o.has("cloud_smart_retention")) o.bool("cloud_smart_retention") else true,
            cloudPauseOnLive = if (o.has("cloud_pause_on_live")) o.bool("cloud_pause_on_live") else true,
        )
    }
}

data class StorageStats(
    val localUsedBytes: Long = 0,
    val localBudgetBytes: Long = 0,
    val localFreeBytes: Long? = null,
    val localSegments: Int = 0,
    val localOldestMs: Long? = null,
    val localNewestMs: Long? = null,
    val localIdleBytes: Long = 0,
    val localMotionBytes: Long = 0,
    val localObjectBytes: Long = 0,
    val cloudUsedBytes: Long = 0,
    val cloudQuotaBytes: Long = 0,
    val cloudSegments: Int = 0,
    val cloudPendingUploads: Int = 0,
    val cloudOldestMs: Long? = null,
    val cloudNewestMs: Long? = null,
    val cloudUploading: Boolean = false,
    val cloudLastError: String? = null,
) {
    fun json() = buildJsonObject {
        put("local_used_bytes", localUsedBytes)
        put("local_budget_bytes", localBudgetBytes)
        put("local_free_bytes", localFreeBytes)
        put("local_segments", localSegments)
        put("local_oldest_ms", localOldestMs)
        put("local_newest_ms", localNewestMs)
        put("local_idle_bytes", localIdleBytes)
        put("local_motion_bytes", localMotionBytes)
        put("local_object_bytes", localObjectBytes)
        put("cloud_used_bytes", cloudUsedBytes)
        put("cloud_quota_bytes", cloudQuotaBytes)
        put("cloud_segments", cloudSegments)
        put("cloud_pending_uploads", cloudPendingUploads)
        put("cloud_oldest_ms", cloudOldestMs)
        put("cloud_newest_ms", cloudNewestMs)
        if (cloudUploading) put("cloud_uploading", true)
        put("cloud_last_error", cloudLastError)
    }

    companion object {
        fun from(o: JsonObject) = StorageStats(
            localUsedBytes = if (o.has("local_used_bytes")) o.long("local_used_bytes") else 0L,
            localBudgetBytes = if (o.has("local_budget_bytes")) o.long("local_budget_bytes") else 0L,
            localFreeBytes = o.optLong("local_free_bytes"),
            localSegments = if (o.has("local_segments")) o.int("local_segments") else 0,
            localOldestMs = o.optLong("local_oldest_ms"),
            localNewestMs = o.optLong("local_newest_ms"),
            localIdleBytes = if (o.has("local_idle_bytes")) o.long("local_idle_bytes") else 0L,
            localMotionBytes = if (o.has("local_motion_bytes")) o.long("local_motion_bytes") else 0L,
            localObjectBytes = if (o.has("local_object_bytes")) o.long("local_object_bytes") else 0L,
            cloudUsedBytes = if (o.has("cloud_used_bytes")) o.long("cloud_used_bytes") else 0L,
            cloudQuotaBytes = if (o.has("cloud_quota_bytes")) o.long("cloud_quota_bytes") else 0L,
            cloudSegments = if (o.has("cloud_segments")) o.int("cloud_segments") else 0,
            cloudPendingUploads = if (o.has("cloud_pending_uploads")) o.int("cloud_pending_uploads") else 0,
            cloudOldestMs = o.optLong("cloud_oldest_ms"),
            cloudNewestMs = o.optLong("cloud_newest_ms"),
            cloudUploading = if (o.has("cloud_uploading")) o.bool("cloud_uploading") else false,
            cloudLastError = o.optStr("cloud_last_error"),
        )
    }
}

/** A verified GitHub Release the camera can install. `layoutMigration`: the
 *  release needs a full flash that keeps the camera's settings. */
data class OtaRelease(
    val tag: String,
    val version: String,
    val publishedAt: String? = null,
    val notes: String? = null,
    val size: Long,
    val layoutMigration: Boolean = false,
) {
    fun json() = buildJsonObject {
        put("tag", tag); put("version", version); put("published_at", publishedAt); put("notes", notes)
        put("size", size); put("layout_migration", layoutMigration)
    }

    companion object {
        fun from(o: JsonObject) = OtaRelease(
            o.str("tag"), o.str("version"), o.optStr("published_at"), o.optStr("notes"), o.long("size"),
            if (o.has("layout_migration")) o.bool("layout_migration") else false,
        )
    }
}

/** How a firmware update on the camera is going. */
sealed interface OtaStatus {
    data object Idle : OtaStatus
    data object Checking : OtaStatus
    data class Downloading(val tag: String, val percent: Int) : OtaStatus
    data class Verifying(val tag: String) : OtaStatus
    data class Flashing(val tag: String) : OtaStatus
    data class Rebooting(val tag: String) : OtaStatus
    data class Failed(val message: String) : OtaStatus
    data object Unknown : OtaStatus

    fun json() = buildJsonObject {
        when (val m = this@OtaStatus) {
            Idle -> put("stage", "idle")
            Checking -> put("stage", "checking")
            is Downloading -> { put("stage", "downloading"); put("tag", m.tag); put("percent", m.percent) }
            is Verifying -> { put("stage", "verifying"); put("tag", m.tag) }
            is Flashing -> { put("stage", "flashing"); put("tag", m.tag) }
            is Rebooting -> { put("stage", "rebooting"); put("tag", m.tag) }
            is Failed -> { put("stage", "failed"); put("message", m.message) }
            Unknown -> put("stage", "unknown")
        }
    }

    companion object {
        fun from(o: JsonObject): OtaStatus = when (o.str("stage")) {
            "idle" -> Idle
            "checking" -> Checking
            "downloading" -> Downloading(o.str("tag"), o.int("percent"))
            "verifying" -> Verifying(o.str("tag"))
            "flashing" -> Flashing(o.str("tag"))
            "rebooting" -> Rebooting(o.str("tag"))
            "failed" -> Failed(o.str("message"))
            else -> Unknown
        }
    }
}

/** Camera names (wb-proto `check_camera_name`). */
object CameraName {
    /** Longest name, in characters. */
    const val MAX = 32

    /** The name as it is kept (trimmed), or why it can't be one. */
    fun check(name: String): Result<String> {
        val n = name.trim()
        return when {
            n.isEmpty() -> Result.failure(IllegalArgumentException("The name can't be empty."))
            n.codePointCount(0, n.length) > MAX -> Result.failure(IllegalArgumentException("The name can be at most $MAX characters."))
            n.codePoints().anyMatch { Character.isISOControl(it) } -> Result.failure(IllegalArgumentException("The name can't contain control characters."))
            else -> Result.success(n)
        }
    }
}

data class RecordingSpan(val startMs: Long, val endMs: Long) {
    fun json() = buildJsonObject { put("start_ms", startMs); put("end_ms", endMs) }

    companion object {
        fun from(o: JsonObject) = RecordingSpan(o.long("start_ms"), o.long("end_ms"))
    }
}

data class MotionSpan(val startMs: Long, val endMs: Long, val peakPermille: Long) {
    fun json() = buildJsonObject { put("start_ms", startMs); put("end_ms", endMs); put("peak_permille", peakPermille) }

    companion object {
        fun from(o: JsonObject) = MotionSpan(o.long("start_ms"), o.long("end_ms"), o.long("peak_permille"))
    }
}

/** A box around something moving, in fractions of the whole picture
 *  (0..1 from the left and top edges). */
data class MotionBox(val x: Double, val y: Double, val w: Double, val h: Double) {
    fun json() = buildJsonObject { put("x", x); put("y", y); put("w", w); put("h", h) }

    companion object {
        fun from(o: JsonObject) = MotionBox(o.dbl("x"), o.dbl("y"), o.dbl("w"), o.dbl("h"))
    }
}

data class CameraPresence(val id: String, val online: Boolean, val client: String? = null) {
    fun json() = buildJsonObject { put("id", id); put("online", online); put("client", client) }

    companion object {
        fun from(o: JsonObject) = CameraPresence(o.str("id"), o.bool("online"), o.optStr("client"))
    }
}

data class HubDevice(val id: String, val sigPub: String) {
    fun json() = buildJsonObject { put("id", id); put("sig_pub", sigPub) }

    companion object {
        fun from(o: JsonObject) = HubDevice(o.str("id"), o.str("sig_pub"))
    }
}

data class DeviceInfo(val id: String, val name: String, val model: String, val sigPub: String, val kemPub: String) {
    fun json() = buildJsonObject { put("id", id); put("name", name); put("model", model); put("sig_pub", sigPub); put("kem_pub", kemPub) }

    companion object {
        fun from(o: JsonObject) = DeviceInfo(o.str("id"), o.str("name"), o.optStr("model") ?: "", o.str("sig_pub"), o.str("kem_pub"))
    }
}

data class CameraInfo(
    /** Key id of `sigPub`. */
    val id: String,
    val hubId: String,
    val name: String,
    val sigPub: String,
    val kemPub: String,
) {
    fun json() = buildJsonObject { put("id", id); put("hub_id", hubId); put("name", name); put("sig_pub", sigPub); put("kem_pub", kemPub) }

    companion object {
        fun from(o: JsonObject) = CameraInfo(o.str("id"), o.str("hub_id"), o.str("name"), o.str("sig_pub"), o.str("kem_pub"))
    }
}

data class PendingJoin(val requestId: String, val device: DeviceInfo, val safety: String, val requestedMs: Long) {
    fun json() = buildJsonObject { put("request_id", requestId); put("device", device.json()); put("safety", safety); put("requested_ms", requestedMs) }

    companion object {
        fun from(o: JsonObject) = PendingJoin(o.str("request_id"), DeviceInfo.from(o.obj("device")), o.str("safety"), o.long("requested_ms"))
    }
}

data class DeviceSummary(
    val id: String,
    val name: String,
    val model: String,
    val role: DeviceRole,
    val addedMs: Long,
    val addedBy: String? = null,
) {
    fun json() = buildJsonObject {
        put("id", id); put("name", name); put("model", model); put("role", role.wire); put("added_ms", addedMs); put("added_by", addedBy)
    }

    companion object {
        fun from(o: JsonObject) = DeviceSummary(
            o.str("id"), o.str("name"), o.optStr("model") ?: "", DeviceRole.of(o.str("role")), o.long("added_ms"), o.optStr("added_by"),
        )
    }
}

sealed interface CameraEvent {
    data class MotionStarted(val atMs: Long) : CameraEvent
    data class MotionEnded(val startMs: Long, val endMs: Long, val peakPermille: Long) : CameraEvent
    data object Unknown : CameraEvent

    fun json() = buildJsonObject {
        when (val e = this@CameraEvent) {
            is MotionStarted -> { put("kind", "motion_started"); put("at_ms", e.atMs) }
            is MotionEnded -> { put("kind", "motion_ended"); put("start_ms", e.startMs); put("end_ms", e.endMs); put("peak_permille", e.peakPermille) }
            Unknown -> put("kind", "unknown")
        }
    }

    companion object {
        fun from(o: JsonObject): CameraEvent = when (o.str("kind")) {
            "motion_started" -> MotionStarted(o.long("at_ms"))
            "motion_ended" -> MotionEnded(o.long("start_ms"), o.long("end_ms"), o.long("peak_permille"))
            else -> Unknown
        }
    }
}

// MARK: - Push alerts

/** Which APNs gateway a token belongs to. Android has no APNs token, so it
 *  always sends an empty one (and the camera then sends it no pushes). */
enum class PushEnv(val wire: String) {
    SANDBOX("sandbox"), PRODUCTION("production");

    companion object {
        fun of(s: String) = entries.firstOrNull { it.wire == s } ?: throw WireError("push env $s")
    }
}

/** When this phone wants motion alerts from a camera. */
enum class NotifyMode(val wire: String) {
    OFF("off"), ALWAYS("always"), AWAY("away"), EVERYONE_AWAY("everyone_away"), UNKNOWN("unknown");

    companion object {
        fun of(s: String) = entries.firstOrNull { it.wire == s } ?: UNKNOWN
    }
}

data class NotifySettings(
    /** APNs device token (hex); empty for none. */
    val token: String,
    val env: PushEnv,
    /** This phone's push key for the camera (32 bytes, b64u). */
    val key: String,
    val mode: NotifyMode,
    /** Include a picture in alerts. */
    val images: Boolean = true,
) {
    fun json() = buildJsonObject { put("token", token); put("env", env.wire); put("key", key); put("mode", mode.wire); put("images", images) }

    companion object {
        fun from(o: JsonObject) = NotifySettings(
            o.str("token"), PushEnv.of(o.str("env")), o.str("key"), NotifyMode.of(o.str("mode")), if (o.has("images")) o.bool("images") else true,
        )
    }
}

/** Where an alert's picture is and the key that opens it (only inside a sealed note). */
data class AlertImageRef(val id: String, val key: String)

/** What an alert says, sealed by the camera with this phone's push key. */
data class PushNote(val camera: String, val name: String, val kind: String, val atMs: Long, val img: AlertImageRef? = null) {
    companion object {
        fun from(o: JsonObject) = PushNote(
            o.str("camera"), o.str("name"), o.str("kind"), o.long("at_ms"),
            if (o.has("img")) o.obj("img").let { AlertImageRef(it.str("id"), it.str("key")) } else null,
        )
    }
}

// MARK: - Hub

data class HubFrame(
    val msg: HubMsg,
    val to: String? = null,
    val id: Long? = null,
    val from: String? = null,
    val v: Int = Wire.VERSION,
) {
    fun json(): JsonObject = buildJsonObject {
        put("v", v)
        put("id", id)
        put("to", to)
        put("from", from)
        msg.fields(this)
    }

    fun encoded(): String = json().toString()

    companion object {
        fun from(o: JsonObject) = HubFrame(HubMsg.from(o), o.optStr("to"), o.optLong("id"), o.optStr("from"), o.int("v"))
        fun decode(text: String) = from(Wire.parse(text))
    }
}

sealed interface HubMsg {
    data class Hello(val role: String, val client: String, val capabilities: List<String> = emptyList()) : HubMsg
    data class Welcome(val peerId: String, val server: String, val build: String? = null) : HubMsg
    data object Ping : HubMsg
    data object Pong : HubMsg
    data class Cameras(val cameras: List<CameraPresence>) : HubMsg
    data class Error(val session: String?, val code: ErrorCode, val message: String) : HubMsg
    data class Sealed(val enc: String, val ct: String) : HubMsg
    data class Devices(val devices: List<HubDevice>) : HubMsg

    /** Setup: the camera's hello, sealed with the setup code's key. */
    data class SetupHello(val hello: String) : HubMsg

    /** Camera → hub: an alert for a device (the phone never sees this frame). */
    data class Push(val token: String, val env: PushEnv, val camera: String, val payload: String) : HubMsg

    /** Hub → camera. */
    data class PushFailed(val device: String, val status: Int, val reason: String, val gone: Boolean) : HubMsg

    /** Hub → camera: a device's presence report (`POST /api/presence`). */
    data class Presence(val device: String, val blob: String) : HubMsg

    /** Camera → hub: a sealed alert picture. */
    data class AlertImage(val image: String, val blob: String) : HubMsg
    data object Unknown : HubMsg

    fun fields(b: JsonObjectBuilder) = with(b) {
        when (val m = this@HubMsg) {
            is Hello -> { put("type", "hello"); put("role", m.role); put("client", m.client); putList("capabilities", m.capabilities) { JsonPrimitive(it) } }
            is Welcome -> { put("type", "welcome"); put("peer_id", m.peerId); put("server", m.server); put("build", m.build) }
            Ping -> put("type", "ping")
            Pong -> put("type", "pong")
            is Cameras -> { put("type", "cameras"); putList("cameras", m.cameras) { it.json() } }
            is Error -> { put("type", "error"); put("session", m.session); put("code", m.code.wire); put("message", m.message) }
            is Sealed -> { put("type", "sealed"); put("enc", m.enc); put("ct", m.ct) }
            is Devices -> { put("type", "devices"); putList("devices", m.devices) { it.json() } }
            is SetupHello -> { put("type", "setup_hello"); put("hello", m.hello) }
            is Push -> { put("type", "push"); put("token", m.token); put("env", m.env.wire); put("camera", m.camera); put("payload", m.payload) }
            is PushFailed -> {
                put("type", "push_failed"); put("device", m.device); put("status", m.status); put("reason", m.reason); put("gone", m.gone)
            }
            is Presence -> { put("type", "presence"); put("device", m.device); put("blob", m.blob) }
            is AlertImage -> { put("type", "alert_image"); put("image", m.image); put("blob", m.blob) }
            Unknown -> put("type", "unknown")
        }
    }

    companion object {
        fun from(o: JsonObject): HubMsg = when (o.str("type")) {
            "setup_hello" -> SetupHello(o.str("hello"))
            "hello" -> Hello(o.str("role"), o.str("client"), if (o.has("capabilities")) o.arr("capabilities").map { it.jsonPrimitive.content } else emptyList())
            "welcome" -> Welcome(o.str("peer_id"), o.str("server"), o.optStr("build"))
            "ping" -> Ping
            "pong" -> Pong
            "cameras" -> Cameras(o.list("cameras", CameraPresence::from))
            "error" -> Error(o.optStr("session"), ErrorCode.of(o.str("code")), o.str("message"))
            "sealed" -> Sealed(o.str("enc"), o.str("ct"))
            "devices" -> Devices(o.list("devices", HubDevice::from))
            "push" -> Push(o.str("token"), PushEnv.of(o.str("env")), o.str("camera"), o.str("payload"))
            "presence" -> Presence(o.str("device"), o.str("blob"))
            "alert_image" -> AlertImage(o.str("image"), o.str("blob"))
            "push_failed" -> PushFailed(o.str("device"), o.int("status"), o.str("reason"), if (o.has("gone")) o.bool("gone") else false)
            else -> Unknown
        }
    }
}

// MARK: - Sealed

data class SealedBody(val from: String, val to: String, val ts: Long, val n: String, val msg: SealedMsg) {
    fun json() = buildJsonObject { put("from", from); put("to", to); put("ts", ts); put("n", n); put("msg", msg.json()) }

    fun encoded(): ByteArray = json().toString().utf8()

    companion object {
        fun from(o: JsonObject) = SealedBody(o.str("from"), o.str("to"), o.long("ts"), o.str("n"), SealedMsg.from(o.obj("msg")))
        fun decode(bytes: ByteArray) = from(Wire.parse(bytes.toString(Charsets.UTF_8)))
    }
}

sealed interface SealedMsg {
    data class Offer(val session: String, val sdp: String) : SealedMsg
    data class Hangup(val session: String) : SealedMsg

    /** Setup: claim the camera that read our code. */
    data class Claim(val secret: String, val device: DeviceInfo) : SealedMsg
    data class Join(val secret: String, val device: DeviceInfo) : SealedMsg
    data class Answer(val session: String, val sdp: String) : SealedMsg
    data class Error(val session: String?, val code: ErrorCode, val message: String) : SealedMsg
    data class Paired(val camera: CameraInfo, val role: DeviceRole) : SealedMsg
    data class JoinPending(val requestId: String, val safety: String) : SealedMsg
    data class JoinDenied(val requestId: String) : SealedMsg
    data class JoinRequest(val request: PendingJoin) : SealedMsg
    data class Event(val event: CameraEvent) : SealedMsg
    data object Revoked : SealedMsg

    /** Device → camera: where and when to send this phone push alerts. */
    data class Notify(val settings: NotifySettings) : SealedMsg
    data object Unknown : SealedMsg

    fun json() = buildJsonObject {
        when (val m = this@SealedMsg) {
            is Offer -> { put("type", "offer"); put("session", m.session); put("sdp", m.sdp) }
            is Hangup -> { put("type", "hangup"); put("session", m.session) }
            is Claim -> { put("type", "claim"); put("secret", m.secret); put("device", m.device.json()) }
            is Join -> { put("type", "join"); put("secret", m.secret); put("device", m.device.json()) }
            is Answer -> { put("type", "answer"); put("session", m.session); put("sdp", m.sdp) }
            is Error -> { put("type", "error"); put("session", m.session); put("code", m.code.wire); put("message", m.message) }
            is Paired -> { put("type", "paired"); put("camera", m.camera.json()); put("role", m.role.wire) }
            is JoinPending -> { put("type", "join_pending"); put("request_id", m.requestId); put("safety", m.safety) }
            is JoinDenied -> { put("type", "join_denied"); put("request_id", m.requestId) }
            is JoinRequest -> { put("type", "join_request"); put("request", m.request.json()) }
            is Event -> { put("type", "event"); put("event", m.event.json()) }
            Revoked -> put("type", "revoked")
            is Notify -> { put("type", "notify"); put("settings", m.settings.json()) }
            Unknown -> put("type", "unknown")
        }
    }

    companion object {
        fun from(o: JsonObject): SealedMsg = when (o.str("type")) {
            "offer" -> Offer(o.str("session"), o.str("sdp"))
            "hangup" -> Hangup(o.str("session"))
            "claim" -> Claim(o.str("secret"), DeviceInfo.from(o.obj("device")))
            "join" -> Join(o.str("secret"), DeviceInfo.from(o.obj("device")))
            "answer" -> Answer(o.str("session"), o.str("sdp"))
            "error" -> Error(o.optStr("session"), ErrorCode.of(o.str("code")), o.str("message"))
            "paired" -> Paired(CameraInfo.from(o.obj("camera")), DeviceRole.of(o.str("role")))
            "join_pending" -> JoinPending(o.str("request_id"), o.str("safety"))
            "join_denied" -> JoinDenied(o.str("request_id"))
            "join_request" -> JoinRequest(PendingJoin.from(o.obj("request")))
            "event" -> Event(CameraEvent.from(o.obj("event")))
            "revoked" -> Revoked
            "notify" -> Notify(NotifySettings.from(o.obj("settings")))
            else -> Unknown
        }
    }
}

// MARK: - Control channel

data class ControlFrame(val msg: ControlMsg, val id: Long? = null, val v: Int = Wire.VERSION) {
    fun json(): JsonObject = buildJsonObject {
        put("v", v)
        put("id", id)
        msg.fields(this)
    }

    fun encoded(): String = json().toString()

    companion object {
        fun from(o: JsonObject) = ControlFrame(ControlMsg.from(o), o.optLong("id"), o.int("v"))
        fun decode(text: String) = from(Wire.parse(text))
    }
}

sealed interface ControlMsg {
    // device → camera
    data class Ptz(val pan: Int, val tilt: Int) : ControlMsg
    data object PtzStop : ControlMsg
    data class Night(val mode: NightMode) : ControlMsg
    data object GetState : ControlMsg
    data class ListRecordings(val fromMs: Long?, val toMs: Long?) : ControlMsg
    data class Play(val startMs: Long, val speed: Double) : ControlMsg
    data object Pause : ControlMsg
    data object Resume : ControlMsg
    data class SetSpeed(val speed: Double) : ControlMsg
    data object Live : ControlMsg
    data object ListDevices : ControlMsg
    data object CreateInvite : ControlMsg
    data class ApproveJoin(val requestId: String, val owner: Boolean) : ControlMsg
    data class DenyJoin(val requestId: String) : ControlMsg
    data class RevokeDevice(val deviceId: String) : ControlMsg
    data class SetTracking(val on: Boolean) : ControlMsg

    /** Privacy mode on or off; every viewer then gets `Privacy`. */
    data class SetPrivacy(val on: Boolean) : ControlMsg

    /** Owner only: developer mode (SSH as root). On needs a password
     *  (`DevMode.PASSWORD_LENGTH` characters, no `:`). Never log it. */
    data class SetDevMode(val on: Boolean, val password: String?) : ControlMsg {
        override fun toString() = "SetDevMode(on=$on)"
    }

    /** Owner only: rename the camera; every viewer then gets `Name`. */
    data class SetName(val name: String) : ControlMsg

    /** Owner only: look for a signed firmware update (answered with `UpdateInfo`). */
    data object CheckUpdate : ControlMsg

    /** Owner only: install a signed release (`tag`, or the latest). Progress
     *  follows as `OtaProgress` to every viewer. */
    data class StartUpdate(val tag: String? = null) : ControlMsg

    /** Thumbnails near these times; one `ThumbReply` each follows on the thumbs channel. */
    data class Thumbs(val req: Long, val timesMs: List<Long>, val toleranceMs: Long) : ControlMsg
    data class SetStorageConfig(val config: StorageConfig) : ControlMsg
    data object GetStorageStats : ControlMsg
    data class PinSegment(val startMs: Long, val pinned: Boolean) : ControlMsg

    // camera → device
    data class Ack(val ok: Boolean, val code: ErrorCode?, val message: String?) : ControlMsg
    data class State(val state: CameraState) : ControlMsg
    data class Recordings(val spans: List<RecordingSpan>, val motion: List<MotionSpan>, val nowMs: Long) : ControlMsg
    data class Playback(val positionMs: Long, val speed: Double, val paused: Boolean) : ControlMsg
    data object PlaybackEnded : ControlMsg
    data class Motion(val active: Boolean) : ControlMsg
    data class Privacy(val on: Boolean) : ControlMsg
    data class MotionBoxes(val boxes: List<MotionBox>) : ControlMsg
    data class Viewers(val live: Int, val playback: Int) : ControlMsg
    data class Devices(val devices: List<DeviceSummary>, val pending: List<PendingJoin>, val you: String) : ControlMsg
    data class Invite(val secret: String, val expiresMs: Long) : ControlMsg {
        override fun toString() = "Invite(expiresMs=$expiresMs)"
    }
    data class JoinRequest(val request: PendingJoin) : ControlMsg
    data class Name(val name: String) : ControlMsg
    data class UpdateInfo(val current: String, val available: OtaRelease?, val upToDate: Boolean) : ControlMsg
    data class OtaProgress(val status: OtaStatus) : ControlMsg
    data class StorageConfigMsg(val config: StorageConfig) : ControlMsg
    data class StorageStatsMsg(val stats: StorageStats) : ControlMsg
    data object Unknown : ControlMsg

    /** The `type` this message travels as (for messages about it). */
    val typeName: String get() = (buildJsonObject { fields(this) }["type"] as JsonPrimitive).content

    fun fields(b: JsonObjectBuilder) = with(b) {
        when (val m = this@ControlMsg) {
            is Ptz -> { put("type", "ptz"); put("pan", m.pan); put("tilt", m.tilt) }
            PtzStop -> put("type", "ptz_stop")
            is Night -> { put("type", "night"); put("mode", m.mode.wire) }
            GetState -> put("type", "get_state")
            is ListRecordings -> { put("type", "list_recordings"); put("from_ms", m.fromMs); put("to_ms", m.toMs) }
            is Play -> { put("type", "play"); put("start_ms", m.startMs); put("speed", m.speed) }
            Pause -> put("type", "pause")
            Resume -> put("type", "resume")
            is SetSpeed -> { put("type", "set_speed"); put("speed", m.speed) }
            Live -> put("type", "live")
            ListDevices -> put("type", "list_devices")
            CreateInvite -> put("type", "create_invite")
            is ApproveJoin -> { put("type", "approve_join"); put("request_id", m.requestId); put("owner", m.owner) }
            is DenyJoin -> { put("type", "deny_join"); put("request_id", m.requestId) }
            is RevokeDevice -> { put("type", "revoke_device"); put("device_id", m.deviceId) }
            is SetTracking -> { put("type", "set_tracking"); put("on", m.on) }
            is SetPrivacy -> { put("type", "set_privacy"); put("on", m.on) }
            is SetDevMode -> { put("type", "set_dev_mode"); put("on", m.on); put("password", m.password) }
            is SetName -> { put("type", "set_name"); put("name", m.name) }
            CheckUpdate -> put("type", "check_update")
            is StartUpdate -> { put("type", "start_update"); put("tag", m.tag) }
            is Privacy -> { put("type", "privacy"); put("on", m.on) }
            is Name -> { put("type", "name"); put("name", m.name) }
            is Thumbs -> {
                put("type", "thumbs"); put("req", m.req); putList("times_ms", m.timesMs) { JsonPrimitive(it) }; put("tolerance_ms", m.toleranceMs)
            }
            is SetStorageConfig -> { put("type", "set_storage_config"); put("config", m.config.json()) }
            GetStorageStats -> put("type", "get_storage_stats")
            is PinSegment -> { put("type", "pin_segment"); put("start_ms", m.startMs); put("pinned", m.pinned) }
            is Ack -> { put("type", "ack"); put("ok", m.ok); put("code", m.code?.wire); put("message", m.message) }
            is State -> { put("type", "state"); put("state", m.state.json()) }
            is Recordings -> {
                put("type", "recordings"); putList("spans", m.spans) { it.json() }; putList("motion", m.motion) { it.json() }; put("now_ms", m.nowMs)
            }
            is Playback -> { put("type", "playback"); put("position_ms", m.positionMs); put("speed", m.speed); put("paused", m.paused) }
            PlaybackEnded -> put("type", "playback_ended")
            is Motion -> { put("type", "motion"); put("active", m.active) }
            is MotionBoxes -> { put("type", "motion_boxes"); putList("boxes", m.boxes) { it.json() } }
            is Viewers -> { put("type", "viewers"); put("live", m.live); put("playback", m.playback) }
            is Devices -> {
                put("type", "devices"); putList("devices", m.devices) { it.json() }; putList("pending", m.pending) { it.json() }; put("you", m.you)
            }
            is Invite -> { put("type", "invite"); put("secret", m.secret); put("expires_ms", m.expiresMs) }
            is JoinRequest -> { put("type", "join_request"); put("request", m.request.json()) }
            is UpdateInfo -> { put("type", "update_info"); put("current", m.current); put("available", m.available?.json()); put("up_to_date", m.upToDate) }
            is OtaProgress -> { put("type", "ota_progress"); put("status", m.status.json()) }
            is StorageConfigMsg -> { put("type", "storage_config"); put("config", m.config.json()) }
            is StorageStatsMsg -> { put("type", "storage_stats"); put("stats", m.stats.json()) }
            Unknown -> put("type", "unknown")
        }
    }

    companion object {
        fun from(o: JsonObject): ControlMsg = when (o.str("type")) {
            "ptz" -> Ptz(o.int("pan"), o.int("tilt"))
            "ptz_stop" -> PtzStop
            "night" -> Night(NightMode.of(o.str("mode")))
            "get_state" -> GetState
            "list_recordings" -> ListRecordings(o.optLong("from_ms"), o.optLong("to_ms"))
            "play" -> Play(o.long("start_ms"), if (o.has("speed")) o.dbl("speed") else 1.0)
            "pause" -> Pause
            "resume" -> Resume
            "set_speed" -> SetSpeed(o.dbl("speed"))
            "live" -> Live
            "list_devices" -> ListDevices
            "create_invite" -> CreateInvite
            "approve_join" -> ApproveJoin(o.str("request_id"), if (o.has("owner")) o.bool("owner") else false)
            "deny_join" -> DenyJoin(o.str("request_id"))
            "revoke_device" -> RevokeDevice(o.str("device_id"))
            "set_tracking" -> SetTracking(o.bool("on"))
            "set_privacy" -> SetPrivacy(o.bool("on"))
            "set_dev_mode" -> SetDevMode(o.bool("on"), o.optStr("password"))
            "set_name" -> SetName(o.str("name"))
            "check_update" -> CheckUpdate
            "start_update" -> StartUpdate(o.optStr("tag"))
            "privacy" -> Privacy(o.bool("on"))
            "name" -> Name(o.str("name"))
            "thumbs" -> Thumbs(o.long("req"), o.arr("times_ms").map { it.jsonPrimitive.long }, o.long("tolerance_ms"))
            "set_storage_config" -> SetStorageConfig(StorageConfig.from(o.obj("config")))
            "get_storage_stats" -> GetStorageStats
            "pin_segment" -> PinSegment(o.long("start_ms"), o.bool("pinned"))
            "ack" -> Ack(o.bool("ok"), o.optStr("code")?.let(ErrorCode::of), o.optStr("message"))
            "state" -> State(CameraState.from(o.obj("state")))
            "recordings" -> Recordings(o.list("spans", RecordingSpan::from), o.list("motion", MotionSpan::from), o.long("now_ms"))
            "playback" -> Playback(o.long("position_ms"), o.dbl("speed"), o.bool("paused"))
            "playback_ended" -> PlaybackEnded
            "motion" -> Motion(o.bool("active"))
            "motion_boxes" -> MotionBoxes(o.list("boxes", MotionBox::from))
            "viewers" -> Viewers(o.int("live"), o.int("playback"))
            "devices" -> Devices(o.list("devices", DeviceSummary::from), o.list("pending", PendingJoin::from), o.str("you"))
            "invite" -> Invite(o.str("secret"), o.long("expires_ms"))
            "join_request" -> JoinRequest(PendingJoin.from(o.obj("request")))
            "update_info" -> UpdateInfo(o.str("current"), if (o.has("available")) OtaRelease.from(o.obj("available")) else null, o.bool("up_to_date"))
            "ota_progress" -> OtaProgress(OtaStatus.from(o.obj("status")))
            "storage_config" -> StorageConfigMsg(StorageConfig.from(o.obj("config")))
            "storage_stats" -> StorageStatsMsg(StorageStats.from(o.obj("stats")))
            else -> Unknown
        }
    }
}

// MARK: - Thumbnails

/** One binary message on the thumbs data channel (wb-proto `ThumbReply`):
 *  `ver u8 (1) | status u8 (0 picture, 1 none) | flags u8 (bit0 motion) | pad |
 *  req u32 | asked_ms u64 | wall_ms u64 | JPEG…`, little-endian. */
class ThumbReply(
    val req: Long,
    val askedMs: Long,
    val wallMs: Long,
    val motion: Boolean,
    /** null: nothing near that time. */
    val jpeg: ByteArray?,
) {
    companion object {
        const val MAX_TIMES = 64

        fun parse(b: ByteArray): ThumbReply? {
            if (b.size < 24 || b[0] != 1.toByte() || (b[1].toInt() and 0xff) > 1) return null
            fun le(at: Int, n: Int): Long {
                var v = 0L
                for (i in 0 until n) v = v or ((b[at + i].toLong() and 0xff) shl (8 * i))
                return v
            }
            return ThumbReply(
                req = le(4, 4),
                askedMs = le(8, 8),
                wallMs = le(16, 8),
                motion = b[2].toInt() and 1 != 0,
                jpeg = if (b[1] == 0.toByte()) b.copyOfRange(24, b.size) else null,
            )
        }
    }
}

/** Developer mode (`ControlMsg.SetDevMode`): limits the camera enforces. */
object DevMode {
    val PASSWORD_LENGTH = 12..128
}
