// whitebox://join links (an owner's invite) carry the camera's public keys:
// the trust anchor that keeps the hub from substituting its own. Setup codes
// go the other way: the phone shows one to the camera's lens
// (docs/security.md).
package sh.whitebox.kit

import java.io.ByteArrayOutputStream

/** Percent-encoding with a fixed allowed set (everything else as UTF-8 `%XX`). */
internal fun percentEncode(s: String, allowed: (Char) -> Boolean): String {
    val out = StringBuilder()
    for (b in s.utf8()) {
        val c = (b.toInt() and 0xff).toChar()
        if (b >= 0 && allowed(c)) out.append(c) else out.append("%%%02X".format(b.toInt() and 0xff))
    }
    return out.toString()
}

/** `%XX` → bytes, as UTF-8. Unlike form decoding, `+` stays `+`. */
internal fun percentDecode(s: String): String? {
    val out = ByteArrayOutputStream()
    var i = 0
    while (i < s.length) {
        val c = s[i]
        if (c == '%') {
            if (i + 3 > s.length) return null
            val v = s.substring(i + 1, i + 3).toIntOrNull(16) ?: return null
            out.write(v)
            i += 3
        } else {
            out.write(c.toString().utf8())
            i++
        }
    }
    return out.toByteArray().toString(Charsets.UTF_8)
}

private fun unreserved(c: Char) = c in 'A'..'Z' || c in 'a'..'z' || c in '0'..'9' || c == '-' || c == '.' || c == '_' || c == '~'

data class WhiteboxLink(
    val kind: Kind,
    /** The hub's https origin. */
    val server: String,
    val hubId: String,
    val name: String,
    val sigPub: ByteArray,
    val kemPub: ByteArray,
    val secret: String,
    /** Join links: the owner device that made the invite. */
    val invitedBy: String? = null,
) {
    enum class Kind(val wire: String) { JOIN("join") }

    /** The camera as this link describes it. */
    val camera: CameraInfo get() = CameraInfo(Trust.keyID(sigPub), hubId, name, sigPub.b64u(), kemPub.b64u())

    val url: String
        get() {
            val items = listOf(
                "v" to "2", "hub" to server, "cam" to hubId, "name" to name,
                "sig" to sigPub.b64u(), "kem" to kemPub.b64u(), "s" to secret,
            ) + listOfNotNull(invitedBy?.let { "by" to it })
            return "whitebox://${kind.wire}?" + items.joinToString("&") { (k, v) -> "$k=${percentEncode(v, ::unreserved)}" }
        }

    override fun equals(other: Any?) = other is WhiteboxLink && other.url == url
    override fun hashCode() = url.hashCode()

    companion object {
        /** A link as scanned, pasted or opened; null if it isn't a valid v2 invite. */
        fun parse(text: String): WhiteboxLink? {
            val s = text.trim()
            if (!s.startsWith("whitebox://")) return null
            val rest = s.removePrefix("whitebox://")
            val q = rest.indexOf('?')
            if (q < 0) return null
            val kind = Kind.entries.firstOrNull { it.wire == rest.substring(0, q).trimEnd('/') } ?: return null
            val items = rest.substring(q + 1).split('&').mapNotNull { part ->
                val eq = part.indexOf('=')
                if (eq < 0) null else percentDecode(part.substring(0, eq))?.let { k -> percentDecode(part.substring(eq + 1))?.let { k to it } }
            }
            fun q(k: String) = items.firstOrNull { it.first == k }?.second?.takeIf { it.isNotEmpty() }
            if (q("v") != "2") return null
            // Tokens must never travel in the clear.
            val hub = q("hub")?.takeIf { it.startsWith("https://") } ?: return null
            val cam = q("cam") ?: return null
            val sig = q("sig")?.fromB64u()?.takeIf(P256::isPoint) ?: return null
            val kem = q("kem")?.fromB64u()?.takeIf(P256::isPoint) ?: return null
            val secret = q("s")?.takeIf { it.fromB64u()?.size == 16 } ?: return null
            return WhiteboxLink(kind, hub, cam, q("name") ?: "Camera", sig, kem, secret, q("by"))
        }
    }
}

/** A sealed conversation with one camera whose keys are pinned. */
class CameraChannel(val keys: DeviceKeys, val camera: CameraInfo) {
    private val cameraSig: ByteArray = camera.sigPub.fromB64u() ?: throw TrustError.Encoding("camera keys")
    private val cameraKem: ByteArray = camera.kemPub.fromB64u() ?: throw TrustError.Encoding("camera keys")

    init {
        Trust.checkPoint(cameraSig)
        Trust.checkPoint(cameraKem)
        if (Trust.keyID(cameraSig) != camera.id) throw TrustError.Rejected("camera id does not match its key")
    }

    /** A hub frame carrying `msg`, sealed to the camera and signed by us. */
    fun seal(msg: SealedMsg, nowMs: Long = System.currentTimeMillis()): HubFrame {
        val body = SealedBody(keys.id, camera.id, nowMs, randomBytes(16).b64u(), msg).encoded()
        val (enc, ct) = Trust.seal(body, cameraKem, keys)
        return HubFrame(HubMsg.Sealed(enc.b64u(), ct.b64u()), to = camera.hubId)
    }

    /** Open and verify a sealed box from the camera. */
    fun open(enc: String, ct: String): SealedBody {
        val e = enc.fromB64u() ?: throw TrustError.Encoding("sealed box")
        val c = ct.fromB64u() ?: throw TrustError.Encoding("sealed box")
        val (sig, body) = Trust.open(e, c, keys)
        if (!Trust.verify(cameraSig, Trust.signedBytes(e, body), sig)) throw TrustError.BadSignature()
        val parsed = SealedBody.decode(body)
        if (parsed.from != camera.id) throw TrustError.Rejected("message from another camera")
        if (parsed.to != keys.id) throw TrustError.Rejected("message for another device")
        return parsed
    }
}

/** The code a phone shows the camera's lens to set it up (format and
 *  derivations in crates/wb-trust setup.rs): `WB2:<secret>[:<ssid>:<password>]`.
 *  Small on purpose (QR version 2–5) so the camera's fixed-focus lens reads
 *  it from a phone held close. The camera answers with a hello sealed with a
 *  key derived from the secret, at a rendezvous derived from it. */
data class SetupCode(
    /** 16 random bytes, b64u. */
    val secret: String = randomBytes(16).b64u(),
    val wifi: Wifi?,
) {
    data class Wifi(val ssid: String, val password: String) {
        /** Same rule as the camera (wb-trust `setup::wifi_ok`): it refuses
         *  anything else. A name may not contain control characters, `"` or
         *  `\`, nor start with `-` (thingino writes it into wpa_supplicant.conf
         *  unescaped). A password is 8–63 printable ASCII characters, not
         *  starting with `-`. */
        val isValid: Boolean
            get() {
                val ssidOk = ssid.isNotEmpty() && ssid.utf8().size <= 32 && !ssid.startsWith("-") &&
                    ssid.codePoints().noneMatch { Character.getType(it) == Character.CONTROL.toInt() || it == '"'.code || it == '\\'.code }
                val p = password.utf8()
                val passOk = p.size in 8..63 && !password.startsWith("-") && p.all { it in 0x20..0x7e }
                return ssidOk && passOk
            }
    }

    val text: String
        get() {
            val w = wifi
            if (w == null || w.ssid.isEmpty()) return "WB2:$secret"
            return "WB2:$secret:${encode(w.ssid)}:${encode(w.password)}"
        }

    private fun derive(info: String, count: Int) = Hkdf.derive(secret.fromB64u() ?: ByteArray(0), info, count)

    /** Where to wait on the hub for the camera's hello. */
    val rendezvous: String get() = derive("whitebox.v2 setup rendezvous", 12).b64u()

    /** Open the camera's hello: its info, which only a camera that read this
     *  code could have sealed. */
    fun openHello(hello: String): CameraInfo {
        val b = hello.fromB64u() ?: throw TrustError.Open()
        val pt = AesGcm.openBox(derive("whitebox.v2 setup key", 32), b, "whitebox.v2 setup hello".utf8())
        val cam = CameraInfo.from(Wire.parse(pt.toString(Charsets.UTF_8)))
        val sig = cam.sigPub.fromB64u()
        if (sig == null || Trust.keyID(sig) != cam.id) throw TrustError.Rejected("camera id mismatch")
        Trust.checkPoint(sig)
        return cam
    }

    companion object {
        private fun encode(s: String) = percentEncode(s) { unreserved(it) || it == ' ' }
    }
}
