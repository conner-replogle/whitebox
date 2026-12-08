// End-to-end encrypted Cloudflare R2 cloud storage client & decryptor.
// Byte-for-byte compatible with crates/wb-trust/src/cloud.rs,
// crates/wb-media/src/{container,thumbs}.rs, and iOS WhiteboxKit/Cloud.swift.
package sh.whitebox.kit

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import java.io.ByteArrayOutputStream
import java.net.HttpURLConnection
import java.net.URL
import java.net.URLEncoder
import java.security.MessageDigest
import javax.crypto.Cipher
import javax.crypto.spec.IvParameterSpec
import javax.crypto.spec.SecretKeySpec

data class CloudKeyringEntry(val device: String, val enc: String, val ct: String)

data class CloudKeyring(
    val v: Int,
    val camera: String,
    val updatedMs: Long,
    val currentEpoch: Int,
    val entries: List<CloudKeyringEntry>,
    val sig: String,
) {
    companion object {
        fun from(o: JsonObject): CloudKeyring = CloudKeyring(
            v = o["v"]!!.jsonPrimitive.int,
            camera = o["camera"]!!.jsonPrimitive.content,
            updatedMs = o["updated_ms"]!!.jsonPrimitive.long,
            currentEpoch = o["current_epoch"]!!.jsonPrimitive.int,
            entries = o["entries"]!!.jsonArray.map {
                val e = it.jsonObject
                CloudKeyringEntry(
                    e["device"]!!.jsonPrimitive.content,
                    e["enc"]!!.jsonPrimitive.content,
                    e["ct"]!!.jsonPrimitive.content,
                )
            },
            sig = o["sig"]!!.jsonPrimitive.content,
        )
    }
}

data class CloudSegmentMeta(
    val startMs: Long,
    val endMs: Long,
    val bytes: Long,
    val idxBytes: Long,
    val thmBytes: Long,
    val epoch: Int,
    val segmentClass: String,
    val segKey: String,
    val idxKey: String?,
    val thmKey: String?,
) {
    companion object {
        fun from(o: JsonObject) = CloudSegmentMeta(
            startMs = o["start_ms"]!!.jsonPrimitive.long,
            endMs = o["end_ms"]!!.jsonPrimitive.long,
            bytes = o["bytes"]!!.jsonPrimitive.long,
            idxBytes = o["idx_bytes"]?.jsonPrimitive?.long ?: 0L,
            thmBytes = o["thm_bytes"]?.jsonPrimitive?.long ?: 0L,
            epoch = o["epoch"]!!.jsonPrimitive.int,
            segmentClass = o["class"]!!.jsonPrimitive.content,
            segKey = o["seg_key"]!!.jsonPrimitive.content,
            idxKey = o["idx_key"]?.takeIf { it.jsonPrimitive.isString }?.jsonPrimitive?.content,
            thmKey = o["thm_key"]?.takeIf { it.jsonPrimitive.isString }?.jsonPrimitive?.content,
        )
    }
}

data class CloudMotionMeta(val startMs: Long, val endMs: Long, val peak: Long, val labels: List<String>) {
    companion object {
        fun from(o: JsonObject) = CloudMotionMeta(
            startMs = o["start_ms"]!!.jsonPrimitive.long,
            endMs = o["end_ms"]!!.jsonPrimitive.long,
            peak = o["peak"]!!.jsonPrimitive.long,
            labels = (o["labels"] as? JsonArray)?.map { it.jsonPrimitive.content } ?: emptyList(),
        )
    }
}

data class CloudManifest(
    val bucket: Long,
    val updatedMs: Long,
    val segments: List<CloudSegmentMeta>,
    val motion: List<CloudMotionMeta>,
) {
    companion object {
        fun from(o: JsonObject) = CloudManifest(
            bucket = o["bucket"]!!.jsonPrimitive.long,
            updatedMs = o["updated_ms"]!!.jsonPrimitive.long,
            segments = o["segments"]!!.jsonArray.map { CloudSegmentMeta.from(it.jsonObject) },
            motion = (o["motion"] as? JsonArray)?.map { CloudMotionMeta.from(it.jsonObject) } ?: emptyList(),
        )
    }
}

data class CloudManifestEnvelope(
    val v: Int,
    val camera: String,
    val bucket: Long,
    val epoch: Int,
    val updatedMs: Long,
    val blob: String,
    val sig: String,
) {
    companion object {
        fun from(o: JsonObject) = CloudManifestEnvelope(
            v = o["v"]!!.jsonPrimitive.int,
            camera = o["camera"]!!.jsonPrimitive.content,
            bucket = o["bucket"]!!.jsonPrimitive.long,
            epoch = o["epoch"]!!.jsonPrimitive.int,
            updatedMs = o["updated_ms"]!!.jsonPrimitive.long,
            blob = o["blob"]!!.jsonPrimitive.content,
            sig = o["sig"]!!.jsonPrimitive.content,
        )
    }
}

data class CloudCameraUsage(
    val camera: String,
    val usedBytes: Long,
    val quotaBytes: Long,
    val objectCount: Long,
    val segmentCount: Long,
    val oldestMs: Long?,
    val newestMs: Long?,
) {
    companion object {
        fun from(o: JsonObject) = CloudCameraUsage(
            camera = o["camera"]!!.jsonPrimitive.content,
            usedBytes = o["used_bytes"]!!.jsonPrimitive.long,
            quotaBytes = o["quota_bytes"]!!.jsonPrimitive.long,
            objectCount = o["object_count"]!!.jsonPrimitive.long,
            segmentCount = o["segment_count"]!!.jsonPrimitive.long,
            oldestMs = o["oldest_ms"]?.takeIf { it.jsonPrimitive.content != "null" }?.jsonPrimitive?.long,
            newestMs = o["newest_ms"]?.takeIf { it.jsonPrimitive.content != "null" }?.jsonPrimitive?.long,
        )
    }
}

data class CloudUsageResponse(
    val totalUsedBytes: Long,
    val totalQuotaBytes: Long,
    val cameras: List<CloudCameraUsage>,
) {
    companion object {
        fun from(o: JsonObject) = CloudUsageResponse(
            totalUsedBytes = o["total_used_bytes"]!!.jsonPrimitive.long,
            totalQuotaBytes = o["total_quota_bytes"]!!.jsonPrimitive.long,
            cameras = o["cameras"]!!.jsonArray.map { CloudCameraUsage.from(it.jsonObject) },
        )
    }
}

object CloudCrypto {
    private val keyringSigContext = "whitebox.v2 cloud-keyring\u0000".utf8()
    private val manifestKeyInfo = "whitebox.v2 cloud-manifest"
    private val manifestAadPrefix = "whitebox.v2 cloud-manifest\u0000".utf8()
    private val manifestSigContext = "whitebox.v2 cloud-manifest-sig\u0000".utf8()
    private val recInfo = "whitebox.v1 recording".utf8()
    private val thumbInfo = "whitebox.v1 thumbnail".utf8()

    private fun keyringSigningBytes(kr: CloudKeyring): ByteArray {
        val digest = MessageDigest.getInstance("SHA-256")
        for (e in kr.entries.sortedBy { it.device }) {
            digest.update(e.device.utf8())
            digest.update(byteArrayOf(0))
            digest.update(e.enc.utf8())
            digest.update(byteArrayOf(0))
            digest.update(e.ct.utf8())
            digest.update(byteArrayOf(0x0a))
        }
        val out = ByteArrayOutputStream()
        out.write(keyringSigContext)
        out.write(kr.camera.utf8()); out.write(0)
        out.write(kr.updatedMs.toString().utf8()); out.write(0)
        out.write(kr.currentEpoch.toString().utf8()); out.write(0)
        out.write(digest.digest())
        return out.toByteArray()
    }

    fun openKeyring(kr: CloudKeyring, keys: DeviceKeys, cameraSigPub: ByteArray): Map<Int, ByteArray> {
        if (kr.v != 1) throw TrustError.Rejected("unsupported cloud keyring version")
        val camId = Trust.keyId(cameraSigPub)
        if (kr.camera != camId) throw TrustError.Rejected("keyring is for another camera")
        val sig = kr.sig.fromB64u() ?: throw TrustError.Encoding("keyring sig")
        if (!P256.verify(cameraSigPub, keyringSigningBytes(kr), sig)) throw TrustError.BadSignature()

        val myId = keys.id
        val entry = kr.entries.firstOrNull { it.device == myId }
            ?: throw TrustError.Rejected("this device is not in the cloud keyring")
        val enc = entry.enc.fromB64u() ?: throw TrustError.Encoding("keyring enc")
        val ct = entry.ct.fromB64u() ?: throw TrustError.Encoding("keyring ct")
        val (innerSig, body) = Trust.open(enc, ct, keys)
        if (!P256.verify(cameraSigPub, Trust.signedBytes(enc, body), innerSig)) throw TrustError.BadSignature()

        val payload = Json.parseToJsonElement(body.decodeToString()).jsonObject
        if (payload["camera"]?.jsonPrimitive?.content != camId || payload["device"]?.jsonPrimitive?.content != myId) {
            throw TrustError.Rejected("keyring identity mismatch")
        }
        val map = LinkedHashMap<Int, ByteArray>()
        for (item in payload["epochs"]!!.jsonArray) {
            val eo = item.jsonObject
            val ep = eo["epoch"]!!.jsonPrimitive.int
            val raw = eo["key"]!!.jsonPrimitive.content.fromB64u() ?: throw TrustError.Encoding("epoch key")
            if (raw.size != 32) throw TrustError.Encoding("epoch key length")
            map[ep] = raw
        }
        return map
    }

    fun openManifest(env: CloudManifestEnvelope, cameraSigPub: ByteArray, epochKey: ByteArray): CloudManifest {
        if (env.v != 1) throw TrustError.Rejected("unsupported manifest version")
        val camId = Trust.keyId(cameraSigPub)
        if (env.camera != camId) throw TrustError.Rejected("manifest is for another camera")
        val sigMsg = ByteArrayOutputStream().apply {
            write(manifestSigContext)
            write(env.camera.utf8()); write(0)
            write(env.bucket.toString().utf8()); write(0)
            write(env.epoch.toString().utf8()); write(0)
            write(env.updatedMs.toString().utf8()); write(0)
            write(env.blob.utf8())
        }.toByteArray()
        val sig = env.sig.fromB64u() ?: throw TrustError.Encoding("manifest sig")
        if (!P256.verify(cameraSigPub, sigMsg, sig)) throw TrustError.BadSignature()

        val raw = env.blob.fromB64u() ?: throw TrustError.Open()
        val derived = Hkdf.derive(epochKey, manifestKeyInfo, 32)
        val aad = ByteArrayOutputStream().apply {
            write(manifestAadPrefix)
            write(env.camera.utf8()); write(0)
            write(env.bucket.toString().utf8()); write(0)
            write(env.epoch.toString().utf8())
        }.toByteArray()
        val pt = AesGcm.openBox(derived, raw, aad)
        val manifest = CloudManifest.from(Json.parseToJsonElement(pt.decodeToString()).jsonObject)
        if (manifest.bucket != env.bucket) throw TrustError.Rejected("manifest bucket mismatch")
        return manifest
    }

    fun openChaChaRecord(epochKey: ByteArray, fileId: ByteArray, isThumb: Boolean, offset: Long, recHeader: ByteArray, sealedBody: ByteArray): ByteArray {
        val fileKey = Hkdf.expand(Hkdf.extract(fileId, epochKey), if (isThumb) thumbInfo else recInfo, 32)
        val nonce = ByteArray(12)
        for (i in 0 until 8) nonce[i] = ((offset ushr (8 * i)) and 0xff).toByte()
        return try {
            val cipher = Cipher.getInstance("ChaCha20-Poly1305")
            cipher.init(Cipher.DECRYPT_MODE, SecretKeySpec(fileKey, "ChaCha20"), IvParameterSpec(nonce))
            cipher.updateAAD(recHeader)
            cipher.doFinal(sealedBody)
        } catch (_: Exception) {
            throw TrustError.Open()
        }
    }
}

/** HTTP client for Cloudflare R2 E2E cloud storage endpoints. */
class CloudClient(
    private val server: String,
    private val cameraHubId: String,
    private val cameraSigPub: ByteArray,
    private val keys: DeviceKeys,
) {
    private val base = server.trimEnd('/')
    @Volatile
    private var epochKeys: Map<Int, ByteArray> = emptyMap()

    private fun get(path: String, range: String? = null): ByteArray {
        val conn = (URL("$base$path").openConnection() as HttpURLConnection).apply {
            requestMethod = "GET"
            connectTimeout = 15_000
            readTimeout = 30_000
            setRequestProperty("Authorization", HubAuth.header(keys, cameraHubId, HubAuth.Purpose.CLOUD))
            if (range != null) setRequestProperty("Range", range)
        }
        val code = conn.responseCode
        if (code !in 200..206) {
            throw TrustError.Rejected("cloud HTTP $code")
        }
        return conn.inputStream.use { it.readBytes() }
    }

    fun refreshKeyring(): Map<Int, ByteArray> {
        val cam = URLEncoder.encode(cameraHubId, "UTF-8")
        val raw = get("/api/cloud/keyring?camera=$cam")
        val kr = CloudKeyring.from(Json.parseToJsonElement(raw.decodeToString()).jsonObject)
        val unwrapped = CloudCrypto.openKeyring(kr, keys, cameraSigPub)
        epochKeys = unwrapped
        return unwrapped
    }

    fun fetchUsage(): CloudUsageResponse {
        val cam = URLEncoder.encode(cameraHubId, "UTF-8")
        val raw = get("/api/cloud/usage?camera=$cam")
        return CloudUsageResponse.from(Json.parseToJsonElement(raw.decodeToString()).jsonObject)
    }

    fun loadTimeline(sinceMs: Long): Pair<List<CloudSegmentMeta>, List<CloudMotionMeta>> {
        if (epochKeys.isEmpty()) refreshKeyring()
        val cam = URLEncoder.encode(cameraHubId, "UTF-8")
        val listRaw = get("/api/cloud/list?camera=$cam&prefix=manifests/")
        val objs = Json.parseToJsonElement(listRaw.decodeToString()).jsonObject["objects"]!!.jsonArray
        val minBucket = sinceMs / 3_600_000L
        val segs = ArrayList<CloudSegmentMeta>()
        val motion = ArrayList<CloudMotionMeta>()
        for (el in objs) {
            val o = el.jsonObject
            if (o["kind"]?.jsonPrimitive?.content != "manifest") continue
            if ((o["end_ms"]?.jsonPrimitive?.long ?: 0L) < sinceMs) continue
            val key = o["key"]!!.jsonPrimitive.content
            val raw = get("/api/cloud/object?camera=$cam&key=${URLEncoder.encode(key, "UTF-8")}")
            val env = CloudManifestEnvelope.from(Json.parseToJsonElement(raw.decodeToString()).jsonObject)
            if (env.bucket < minBucket) continue
            if (!epochKeys.containsKey(env.epoch)) refreshKeyring()
            val ek = epochKeys[env.epoch] ?: continue
            runCatching { CloudCrypto.openManifest(env, cameraSigPub, ek) }.getOrNull()?.let { m ->
                segs.addAll(m.segments)
                motion.addAll(m.motion)
            }
        }
        segs.sortBy { it.startMs }
        motion.sortBy { it.startMs }
        return segs to motion
    }
}
