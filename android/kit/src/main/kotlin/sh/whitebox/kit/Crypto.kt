// Keys, signatures and sealed boxes for protocol v2 (docs/security.md).
// Byte-for-byte compatible with crates/wb-trust and the iOS WhiteboxKit;
// checked against both sides' vectors in proto/fixtures/crypto.
//
// Only the JCA is used (no BouncyCastle): the same code runs on the host JVM
// for the tests and on Android, where the device's keys live in the Android
// Keystore and are reached through `DeviceKeys`.
package sh.whitebox.kit

import java.io.ByteArrayOutputStream
import java.math.BigInteger
import java.security.AlgorithmParameters
import java.security.KeyFactory
import java.security.KeyPair
import java.security.KeyPairGenerator
import java.security.MessageDigest
import java.security.PrivateKey
import java.security.SecureRandom
import java.security.Signature
import java.security.interfaces.ECPrivateKey
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec
import java.security.spec.ECParameterSpec
import java.security.spec.ECPoint
import java.security.spec.ECPrivateKeySpec
import java.security.spec.ECPublicKeySpec
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.KeyAgreement
import javax.crypto.Mac
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec

// MARK: - Bytes

private val rng = SecureRandom()

fun randomBytes(count: Int): ByteArray = ByteArray(count).also { rng.nextBytes(it) }

/** base64url without padding. */
fun ByteArray.b64u(): String = Base64.getUrlEncoder().withoutPadding().encodeToString(this)

/** base64url without padding; nil for padded or malformed text. */
fun String.fromB64u(): ByteArray? {
    if (contains('=')) return null
    return try {
        Base64.getUrlDecoder().decode(this)
    } catch (_: IllegalArgumentException) {
        null
    }
}

fun ByteArray.hex(): String = joinToString("") { "%02x".format(it) }

internal fun String.utf8(): ByteArray = toByteArray(Charsets.UTF_8)

internal fun sha256(vararg parts: ByteArray): ByteArray {
    val d = MessageDigest.getInstance("SHA-256")
    for (p in parts) d.update(p)
    return d.digest()
}

// MARK: - Errors

sealed class TrustError(message: String) : Exception(message) {
    class Encoding(what: String) : TrustError("Bad encoding: $what")
    class Open : TrustError("A message from the camera could not be decrypted.")
    class BadSignature : TrustError("A message failed its signature check.")
    class Rejected(why: String) : TrustError(why)
    class Replay : TrustError("A message was received twice.")
}

// MARK: - P-256

object P256 {
    private val p = BigInteger("ffffffff00000001000000000000000000000000ffffffffffffffffffffffff", 16)
    private val b = BigInteger("5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604b", 16)
    private val three = BigInteger.valueOf(3)

    val params: ECParameterSpec by lazy {
        val ap = AlgorithmParameters.getInstance("EC")
        ap.init(ECGenParameterSpec("secp256r1"))
        ap.getParameterSpec(ECParameterSpec::class.java)
    }

    /** An uncompressed point on the curve: `04‖x‖y`, 65 bytes. Checked here
     *  because not every provider rejects off-curve points before using them. */
    fun isPoint(bytes: ByteArray): Boolean {
        if (bytes.size != 65 || bytes[0] != 4.toByte()) return false
        val x = BigInteger(1, bytes.copyOfRange(1, 33))
        val y = BigInteger(1, bytes.copyOfRange(33, 65))
        if (x >= p || y >= p) return false
        val lhs = y.multiply(y).mod(p)
        val rhs = x.pow(3).subtract(x.multiply(three)).add(b).mod(p)
        return lhs == rhs
    }

    fun publicKey(x963: ByteArray): ECPublicKey {
        if (!isPoint(x963)) throw TrustError.Encoding("public key")
        val pt = ECPoint(BigInteger(1, x963.copyOfRange(1, 33)), BigInteger(1, x963.copyOfRange(33, 65)))
        return KeyFactory.getInstance("EC").generatePublic(ECPublicKeySpec(pt, params)) as ECPublicKey
    }

    fun x963(key: ECPublicKey): ByteArray = byteArrayOf(4) + fixed(key.w.affineX) + fixed(key.w.affineY)

    fun privateKey(raw: ByteArray): ECPrivateKey =
        KeyFactory.getInstance("EC").generatePrivate(ECPrivateKeySpec(BigInteger(1, raw), params)) as ECPrivateKey

    fun raw(key: ECPrivateKey): ByteArray = fixed(key.s)

    fun generate(): KeyPair = KeyPairGenerator.getInstance("EC").apply { initialize(ECGenParameterSpec("secp256r1"), rng) }.generateKeyPair()

    /** ECDSA P-256 / SHA-256, raw `r‖s` (64 bytes). */
    fun sign(key: PrivateKey, message: ByteArray): ByteArray {
        val s = Signature.getInstance("SHA256withECDSA")
        s.initSign(key)
        s.update(message)
        return derToRaw(s.sign())
    }

    /** Accepts high-S, like CryptoKit and wb-trust. */
    fun verify(sigPub: ByteArray, message: ByteArray, signature: ByteArray): Boolean = try {
        val s = Signature.getInstance("SHA256withECDSA")
        s.initVerify(publicKey(sigPub))
        s.update(message)
        signature.size == 64 && s.verify(rawToDer(signature))
    } catch (_: Exception) {
        false
    }

    /** ECDH: the shared point's x-coordinate (32 bytes). */
    fun ecdh(key: PrivateKey, peer: ByteArray, provider: String? = null): ByteArray {
        val ka = if (provider == null) KeyAgreement.getInstance("ECDH") else KeyAgreement.getInstance("ECDH", provider)
        ka.init(key)
        ka.doPhase(publicKey(peer), true)
        val secret = ka.generateSecret()
        return if (secret.size == 32) secret else fixed(BigInteger(1, secret))
    }

    private fun fixed(n: BigInteger): ByteArray {
        val bytes = n.toByteArray()
        return when {
            bytes.size == 32 -> bytes
            bytes.size > 32 -> bytes.copyOfRange(bytes.size - 32, bytes.size)
            else -> ByteArray(32 - bytes.size) + bytes
        }
    }

    fun derToRaw(der: ByteArray): ByteArray {
        var i = 0
        fun len(): Int {
            val first = der[i++].toInt() and 0xff
            if (first < 0x80) return first
            var n = 0
            repeat(first and 0x7f) { n = (n shl 8) or (der[i++].toInt() and 0xff) }
            return n
        }
        fun int(): ByteArray {
            require(der[i++] == 0x02.toByte()) { "not an INTEGER" }
            val n = len()
            val v = der.copyOfRange(i, i + n)
            i += n
            return fixed(BigInteger(1, v))
        }
        require(der[i++] == 0x30.toByte()) { "not a SEQUENCE" }
        len()
        return int() + int()
    }

    fun rawToDer(raw: ByteArray): ByteArray {
        fun int(v: ByteArray): ByteArray {
            var s = v.dropWhile { it == 0.toByte() }.toByteArray()
            if (s.isEmpty()) s = byteArrayOf(0)
            if (s[0].toInt() and 0x80 != 0) s = byteArrayOf(0) + s
            return byteArrayOf(0x02, s.size.toByte()) + s
        }
        val body = int(raw.copyOfRange(0, 32)) + int(raw.copyOfRange(32, 64))
        return byteArrayOf(0x30, body.size.toByte()) + body
    }
}

// MARK: - HKDF, AES-GCM

object Hkdf {
    fun extract(salt: ByteArray, ikm: ByteArray): ByteArray {
        val mac = Mac.getInstance("HmacSHA256")
        // An empty salt is HashLen zeros (RFC 5869); the JCA refuses empty keys.
        mac.init(SecretKeySpec(if (salt.isEmpty()) ByteArray(32) else salt, "HmacSHA256"))
        return mac.doFinal(ikm)
    }

    fun expand(prk: ByteArray, info: ByteArray, length: Int): ByteArray {
        val mac = Mac.getInstance("HmacSHA256")
        mac.init(SecretKeySpec(prk, "HmacSHA256"))
        val out = ByteArrayOutputStream()
        var t = ByteArray(0)
        var i = 1
        while (out.size() < length) {
            mac.update(t)
            mac.update(info)
            mac.update(i.toByte())
            t = mac.doFinal()
            out.write(t)
            i++
        }
        return out.toByteArray().copyOf(length)
    }

    /** CryptoKit's `HKDF<SHA256>.deriveKey(inputKeyMaterial:info:outputByteCount:)` (no salt). */
    fun derive(ikm: ByteArray, info: String, length: Int): ByteArray = expand(extract(ByteArray(0), ikm), info.utf8(), length)
}

object AesGcm {
    /** `ciphertext ‖ tag`. */
    fun seal(key: ByteArray, nonce: ByteArray, aad: ByteArray, plaintext: ByteArray): ByteArray {
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.ENCRYPT_MODE, SecretKeySpec(key, "AES"), GCMParameterSpec(128, nonce))
        c.updateAAD(aad)
        return c.doFinal(plaintext)
    }

    fun open(key: ByteArray, nonce: ByteArray, aad: ByteArray, sealed: ByteArray): ByteArray {
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.DECRYPT_MODE, SecretKeySpec(key, "AES"), GCMParameterSpec(128, nonce))
        c.updateAAD(aad)
        return c.doFinal(sealed)
    }

    /** `nonce[12] ‖ ciphertext ‖ tag` → plaintext; `TrustError.Open` on any failure. */
    fun openBox(key: ByteArray, box: ByteArray, aad: ByteArray): ByteArray {
        if (box.size <= 12 + 16) throw TrustError.Open()
        return try {
            open(key, box.copyOfRange(0, 12), aad, box.copyOfRange(12, box.size))
        } catch (_: Exception) {
            throw TrustError.Open()
        }
    }
}

// MARK: - HPKE (RFC 9180): base mode, DHKEM(P-256, HKDF-SHA256), HKDF-SHA256, AES-256-GCM

object Hpke {
    private val v1 = "HPKE-v1".utf8()
    private val kemSuite = "KEM".utf8() + i2osp(0x0010, 2)
    private val suite = "HPKE".utf8() + i2osp(0x0010, 2) + i2osp(0x0001, 2) + i2osp(0x0002, 2)

    private fun i2osp(n: Int, len: Int) = ByteArray(len) { (n shr (8 * (len - 1 - it))).toByte() }

    private fun labeledExtract(id: ByteArray, salt: ByteArray, label: String, ikm: ByteArray) =
        Hkdf.extract(salt, v1 + id + label.utf8() + ikm)

    private fun labeledExpand(id: ByteArray, prk: ByteArray, label: String, info: ByteArray, length: Int) =
        Hkdf.expand(prk, i2osp(length, 2) + v1 + id + label.utf8() + info, length)

    private fun sharedSecret(dh: ByteArray, enc: ByteArray, pkR: ByteArray): ByteArray {
        val prk = labeledExtract(kemSuite, ByteArray(0), "eae_prk", dh)
        return labeledExpand(kemSuite, prk, "shared_secret", enc + pkR, 32)
    }

    /** (key, base nonce) for a single-shot context: the one message is sequence 0. */
    private fun schedule(shared: ByteArray, info: ByteArray): Pair<ByteArray, ByteArray> {
        val pskIdHash = labeledExtract(suite, ByteArray(0), "psk_id_hash", ByteArray(0))
        val infoHash = labeledExtract(suite, ByteArray(0), "info_hash", info)
        val context = byteArrayOf(0) + pskIdHash + infoHash
        val secret = labeledExtract(suite, shared, "secret", ByteArray(0))
        return labeledExpand(suite, secret, "key", context, 32) to labeledExpand(suite, secret, "base_nonce", context, 12)
    }

    /** A single-shot sender context: `enc` is known (and can be signed) before sealing. */
    class Sender internal constructor(val enc: ByteArray, private val key: ByteArray, private val nonce: ByteArray) {
        fun seal(aad: ByteArray, plaintext: ByteArray): ByteArray = AesGcm.seal(key, nonce, aad, plaintext)
    }

    /** SetupBaseS(pkR, info) with a fresh ephemeral key. */
    fun sender(pkR: ByteArray, info: ByteArray): Sender {
        val eph = P256.generate()
        val enc = P256.x963(eph.public as ECPublicKey)
        val dh = P256.ecdh(eph.private, pkR)
        val (key, nonce) = schedule(sharedSecret(dh, enc, pkR), info)
        return Sender(enc, key, nonce)
    }

    fun open(enc: ByteArray, keys: DeviceKeys, info: ByteArray, aad: ByteArray, ciphertext: ByteArray): ByteArray {
        val dh = keys.kemAgree(enc)
        val (key, nonce) = schedule(sharedSecret(dh, enc, keys.kemPub), info)
        return AesGcm.open(key, nonce, aad, ciphertext)
    }
}

// MARK: - Trust

object Trust {
    val sealInfo = "whitebox.v2 sealed".utf8()
    private val bodyContext = "whitebox.v2 sealed-body\u0000".utf8()
    internal const val HUB_AUTH_CONTEXT = "whitebox.v2 hub-auth\u0000"
    private val safetyContext = "whitebox.v2 safety\u0000".utf8()

    /** `b64u(SHA-256(sig_pub)[0..16])`. */
    fun keyID(sigPub: ByteArray): String = sha256(sigPub).copyOf(16).b64u()

    /** The 8-digit code both phones show while a join waits for approval. */
    fun safetyCode(cameraSigPub: ByteArray, deviceSigPub: ByteArray): String {
        val h = sha256(safetyContext, cameraSigPub, deviceSigPub)
        val n = BigInteger(1, h.copyOf(8)).mod(BigInteger.valueOf(100_000_000)).toLong()
        return n.toString().padStart(8, '0')
    }

    /** `1234 5678`. */
    fun formatSafety(code: String): String = if (code.length == 8) "${code.take(4)} ${code.takeLast(4)}" else code

    fun verify(sigPub: ByteArray, message: ByteArray, signature: ByteArray): Boolean = P256.verify(sigPub, message, signature)

    /** A public key must be an uncompressed P-256 point. */
    fun checkPoint(bytes: ByteArray) {
        if (!P256.isPoint(bytes)) throw TrustError.Encoding("public key")
    }

    fun signedBytes(enc: ByteArray, body: ByteArray): ByteArray = bodyContext + enc + body

    /** Seal `body` to `toKem`, signed by `signer`: (enc, ct). */
    fun seal(body: ByteArray, toKem: ByteArray, signer: DeviceKeys): Pair<ByteArray, ByteArray> {
        checkPoint(toKem)
        val sender = Hpke.sender(toKem, sealInfo)
        val sig = signer.sign(signedBytes(sender.enc, body))
        return sender.enc to sender.seal(ByteArray(0), sig + body)
    }

    /** Decrypt a box with `keys`: the unverified signature and body. */
    fun open(enc: ByteArray, ct: ByteArray, keys: DeviceKeys): Pair<ByteArray, ByteArray> {
        val pt = try {
            Hpke.open(enc, keys, sealInfo, ByteArray(0), ct)
        } catch (_: Exception) {
            throw TrustError.Open()
        }
        if (pt.size <= 64) throw TrustError.Open()
        return pt.copyOfRange(0, 64) to pt.copyOfRange(64, pt.size)
    }
}

// MARK: - Device keys

/** A device's two P-256 key pairs: ECDSA signing and HPKE key agreement. */
interface DeviceKeys {
    /** X9.63 uncompressed. */
    val sigPub: ByteArray
    val kemPub: ByteArray

    /** ECDSA P-256 / SHA-256, raw `r‖s`. */
    fun sign(message: ByteArray): ByteArray

    /** ECDH with the key-agreement key: the shared x-coordinate. */
    fun kemAgree(peer: ByteArray): ByteArray

    val id: String get() = Trust.keyID(sigPub)
}

/** Keys in memory (tests, vectors, and devices whose Keystore can't hold
 *  key-agreement keys, where the app keeps them encrypted at rest). */
class SoftwareKeys(
    val sig: ECPrivateKey,
    override val sigPub: ByteArray,
    val kem: ECPrivateKey,
    override val kemPub: ByteArray,
) : DeviceKeys {
    val sigRaw: ByteArray get() = P256.raw(sig)
    val kemRaw: ByteArray get() = P256.raw(kem)

    override fun sign(message: ByteArray): ByteArray = P256.sign(sig, message)

    override fun kemAgree(peer: ByteArray): ByteArray = P256.ecdh(kem, peer)

    /** Signs and agrees once, so a mismatched pair (wrong public key) fails here, not later. */
    fun check(): SoftwareKeys {
        val m = "whitebox key check".utf8()
        require(P256.verify(sigPub, m, sign(m))) { "signing key pair does not match" }
        val other = P256.generate()
        require(kemAgree(P256.x963(other.public as ECPublicKey)).contentEquals(P256.ecdh(other.private, kemPub))) {
            "key agreement pair does not match"
        }
        return this
    }

    companion object {
        fun generate(): SoftwareKeys {
            val s = P256.generate()
            val k = P256.generate()
            return SoftwareKeys(
                s.private as ECPrivateKey, P256.x963(s.public as ECPublicKey),
                k.private as ECPrivateKey, P256.x963(k.public as ECPublicKey),
            )
        }

        fun fromRaw(sigRaw: ByteArray, sigPub: ByteArray, kemRaw: ByteArray, kemPub: ByteArray): SoftwareKeys {
            Trust.checkPoint(sigPub)
            Trust.checkPoint(kemPub)
            return SoftwareKeys(P256.privateKey(sigRaw), sigPub, P256.privateKey(kemRaw), kemPub).check()
        }
    }
}

// MARK: - Hub auth

object HubAuth {
    /** What a token is for (`p`): the WebSocket, TURN credentials, or E2E cloud storage. */
    enum class Purpose(val wire: String) { WS("ws"), ICE("ice"), CLOUD("cloud") }

    /** `b64u({"d":id,"t":ms,"c":camera,"p":purpose,"n":nonce}) "." b64u(sig)`
     *  (wb-trust hubauth.rs). Good for one request to one camera's endpoint:
     *  the hub refuses a nonce it has seen. */
    fun token(keys: DeviceKeys, camera: String, purpose: Purpose, nowMs: Long = System.currentTimeMillis()): String {
        val payload = kotlinx.serialization.json.buildJsonObject {
            put("d", kotlinx.serialization.json.JsonPrimitive(keys.id))
            put("t", kotlinx.serialization.json.JsonPrimitive(nowMs))
            put("c", kotlinx.serialization.json.JsonPrimitive(camera))
            put("p", kotlinx.serialization.json.JsonPrimitive(purpose.wire))
            put("n", kotlinx.serialization.json.JsonPrimitive(randomBytes(12).b64u()))
        }.toString().utf8().b64u()
        val sig = keys.sign((Trust.HUB_AUTH_CONTEXT + payload).utf8())
        return "$payload.${sig.b64u()}"
    }

    /** The `Authorization` header value for one request. */
    fun header(keys: DeviceKeys, camera: String, purpose: Purpose): String = "Whitebox ${token(keys, camera, purpose)}"
}

// MARK: - Replay

/** The last nonces seen from a camera. */
class ReplayCache(private val limit: Int = 512) {
    private val order = ArrayDeque<String>()
    private val seen = HashSet<String>()

    /** False when `nonce` was seen before. */
    @Synchronized
    fun insert(nonce: String): Boolean {
        if (!seen.add(nonce)) return false
        order.addLast(nonce)
        if (order.size > limit) seen.remove(order.removeFirst())
        return true
    }
}
