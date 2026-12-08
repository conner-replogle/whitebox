package sh.whitebox.kit

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.io.File
import java.math.BigDecimal

val fixtures = File(System.getProperty("whitebox.fixtures") ?: "../../proto/fixtures")

fun json(text: String): JsonElement = Json.parseToJsonElement(text)

/** JSON values compared as values: key order ignored, 1 and 1.0 equal. */
fun same(a: JsonElement, b: JsonElement): Boolean = when {
    a is JsonObject && b is JsonObject -> a.keys == b.keys && a.keys.all { same(a[it]!!, b[it]!!) }
    a is JsonArray && b is JsonArray -> a.size == b.size && a.indices.all { same(a[it], b[it]) }
    a is JsonNull || b is JsonNull -> a == b
    a is JsonPrimitive && b is JsonPrimitive && !a.isString && !b.isString && a.content != "true" && a.content != "false" ->
        BigDecimal(a.content).compareTo(BigDecimal(b.content)) == 0
    else -> a == b
}

fun <T : Throwable> assertThrows(type: Class<T>, f: () -> Unit) {
    try {
        f()
    } catch (e: Throwable) {
        if (type.isInstance(e)) return
        throw AssertionError("expected ${type.simpleName}, got $e", e)
    }
    fail("expected ${type.simpleName}")
}

class WireTest {
    /** Every golden fixture decodes and re-encodes to the same JSON value. */
    @Test
    fun goldenFixturesRoundTrip() {
        val files = fixtures.listFiles { f -> f.extension == "json" }!!
        assertTrue(files.size >= 20)
        for (f in files) {
            val text = f.readText()
            val again = when {
                f.name.startsWith("hub.") -> HubFrame.decode(text).also { assertNotEquals(f.name, HubMsg.Unknown, it.msg) }.json()
                f.name.startsWith("sealed.") -> SealedBody.decode(text.toByteArray()).also { assertNotEquals(f.name, SealedMsg.Unknown, it.msg) }.json()
                else -> ControlFrame.decode(text).also { assertNotEquals(f.name, ControlMsg.Unknown, it.msg) }.json()
            }
            assertTrue("${f.name}: $again", same(json(again.toString()), json(text)))
        }
    }

    @Test
    fun unknownTypesAndFieldsAreTolerated() {
        assertEquals(HubMsg.Unknown, HubFrame.decode("""{"v":2,"type":"teleport","x":1}""").msg)
        val c = ControlFrame.decode("""{"v":2,"id":7,"type":"zoom","x":2}""")
        assertEquals(7L, c.id)
        assertEquals(ControlMsg.Unknown, c.msg)
        val e = HubFrame.decode("""{"v":2,"type":"error","code":"brand_new","message":"m"}""")
        assertEquals(HubMsg.Error(null, ErrorCode.UNKNOWN, "m"), e.msg)
    }

    @Test
    fun pingTextIsCanonical() {
        assertTrue(same(json(HubFrame(HubMsg.Ping).encoded()), json(Wire.PING_TEXT)))
    }

    @Test
    fun nullsAreOmitted() {
        val f = ControlFrame(ControlMsg.ListRecordings(null, 5), id = 1).json()
        assertFalse(f.containsKey("from_ms"))
        assertEquals("5", f["to_ms"]!!.jsonPrimitive.content)
        assertFalse(HubFrame(HubMsg.Ping).json().containsKey("to"))
    }

    @Test
    fun thumbReply() {
        fun le(v: Long, n: Int) = ByteArray(n) { (v shr (8 * it)).toByte() }
        val b = byteArrayOf(1, 0, 1, 0) + le(7, 4) + le(1_764_547_200_000, 8) + le(1_764_547_201_234, 8) + byteArrayOf(0xff.toByte(), 0xd8.toByte())
        val r = ThumbReply.parse(b)!!
        assertEquals(7L, r.req)
        assertEquals(1_764_547_200_000, r.askedMs)
        assertEquals(1_764_547_201_234, r.wallMs)
        assertTrue(r.motion)
        assertArrayEquals(byteArrayOf(0xff.toByte(), 0xd8.toByte()), r.jpeg)
        val none = b.copyOf(24).also { it[1] = 1 }
        assertNull(ThumbReply.parse(none)!!.jpeg)
        assertNull(ThumbReply.parse(b.copyOf(10)))
    }

    /** The same cases as wb-proto's `camera_names`. */
    @Test
    fun cameraNames() {
        assertEquals("Front Door", CameraName.check("  Front Door ").getOrNull())
        assertTrue(CameraName.check("   ").isFailure)
        assertTrue(CameraName.check("a\nb").isFailure)
        assertTrue(CameraName.check("x".repeat(CameraName.MAX)).isSuccess)
        assertTrue(CameraName.check("x".repeat(CameraName.MAX + 1)).isFailure)
        assertTrue(CameraName.check("é".repeat(CameraName.MAX)).isSuccess)
    }
}

// MARK: - Crypto

class Party(o: JsonObject) {
    val sigPriv = o.s("sig_priv")
    val kemPriv = o.s("kem_priv")
    val sigPub = o.s("sig_pub")
    val kemPub = o.s("kem_pub")
    val id = o.s("id")
}

fun JsonObject.s(k: String) = this[k]!!.jsonPrimitive.content

fun load(p: Party): SoftwareKeys {
    val k = SoftwareKeys.fromRaw(p.sigPriv.fromB64u()!!, p.sigPub.fromB64u()!!, p.kemPriv.fromB64u()!!, p.kemPub.fromB64u()!!)
    assertEquals(p.sigPriv, k.sigRaw.b64u())
    assertEquals(p.id, k.id)
    return k
}

class CryptoTest {
    private fun vectors(name: String) = json(File(fixtures, "crypto/$name").readText()).jsonObject

    @Test
    fun sealOpenRoundTrip() {
        val cam = SoftwareKeys.generate()
        val dev = SoftwareKeys.generate()
        val camera = CameraInfo(cam.id, "pan", "Pan", cam.sigPub.b64u(), cam.kemPub.b64u())
        val frame = CameraChannel(dev, camera).seal(SealedMsg.Hangup("s"))
        val sealed = frame.msg as HubMsg.Sealed
        assertEquals("pan", frame.to)
        val enc = sealed.enc.fromB64u()!!
        val (sig, body) = Trust.open(enc, sealed.ct.fromB64u()!!, cam)
        assertTrue(Trust.verify(dev.sigPub, Trust.signedBytes(enc, body), sig))
        val parsed = SealedBody.decode(body)
        assertEquals(SealedMsg.Hangup("s"), parsed.msg)
        assertEquals(dev.id, parsed.from)
        assertEquals(cam.id, parsed.to)
        // Someone else can't open it.
        assertThrows(TrustError.Open::class.java) { Trust.open(enc, sealed.ct.fromB64u()!!, SoftwareKeys.generate()) }
    }

    @Test
    fun cameraRepliesOpenOnlyFromThePinnedCamera() {
        val cam = SoftwareKeys.generate()
        val dev = SoftwareKeys.generate()
        val camera = CameraInfo(cam.id, "pan", "Pan", cam.sigPub.b64u(), cam.kemPub.b64u())
        fun boxFrom(signer: SoftwareKeys, from: String): HubMsg.Sealed {
            val body = SealedBody(from, dev.id, 1, randomBytes(16).b64u(), SealedMsg.Revoked).encoded()
            val (enc, ct) = Trust.seal(body, dev.kemPub, signer)
            return HubMsg.Sealed(enc.b64u(), ct.b64u())
        }
        val ch = CameraChannel(dev, camera)
        val good = boxFrom(cam, cam.id)
        assertEquals(SealedMsg.Revoked, ch.open(good.enc, good.ct).msg)
        val impostor = boxFrom(SoftwareKeys.generate(), cam.id)
        assertThrows(TrustError.BadSignature::class.java) { ch.open(impostor.enc, impostor.ct) }
    }

    @Test
    fun replayCache() {
        val r = ReplayCache(limit = 2)
        assertTrue(r.insert("a") && r.insert("b") && !r.insert("a"))
        assertTrue(r.insert("c") && r.insert("a"))
    }

    @Test
    fun derRawConversionKeepsLeadingZeros() {
        val raw = ByteArray(64).also { it[31] = 1; it[32] = 0x80.toByte(); it[63] = 2 }
        assertArrayEquals(raw, P256.derToRaw(P256.rawToDer(raw)))
        val k = SoftwareKeys.generate()
        repeat(50) {
            val m = randomBytes(40)
            assertTrue(Trust.verify(k.sigPub, m, k.sign(m)))
        }
    }

    @Test
    fun offCurvePointsAreRefused() {
        val k = SoftwareKeys.generate().kemPub.copyOf()
        k[64] = (k[64] + 1).toByte()
        assertFalse(P256.isPoint(k))
        assertThrows(TrustError.Encoding::class.java) { Trust.checkPoint(k) }
    }

    /** Boxes, signatures, safety code, hub token and setup hello made by crates/wb-trust. */
    @Test
    fun rustVectors() = openVectors(vectors("rust-vectors.json"))

    /** Boxes made by the iOS app's WhiteboxKit (CryptoKit). */
    @Test
    fun swiftVectors() {
        val v = vectors("swift-vectors.json")
        openVectors(v)
        // The setup code as iOS shows it: this side must produce the same text.
        val code = SetupCode(ByteArray(16) { 7 }.b64u(), SetupCode.Wifi("the Matrix: ☕", "pa:ss%w0rd!"))
        assertEquals(v.s("setup_code"), code.text)
    }

    private fun openVectors(v: JsonObject) {
        val cam = load(Party(v["camera"]!!.jsonObject))
        val dev = load(Party(v["device"]!!.jsonObject))
        assertEquals(v.s("safety"), Trust.safetyCode(cam.sigPub, dev.sigPub))
        for (e in v["boxes"] as JsonArray) {
            val b = e.jsonObject
            val toCamera = b.s("direction") == "device_to_camera"
            val (to, from) = if (toCamera) cam to dev else dev to cam
            val enc = b.s("enc").fromB64u()!!
            val (sig, body) = Trust.open(enc, b.s("ct").fromB64u()!!, to)
            assertEquals(b.s("body"), body.toString(Charsets.UTF_8))
            assertTrue(b.s("direction"), Trust.verify(from.sigPub, Trust.signedBytes(enc, body), sig))
            assertNotEquals(SealedMsg.Unknown, SealedBody.decode(body).msg)
            if (!toCamera) {
                val camera = CameraInfo(cam.id, "pan", "x", cam.sigPub.b64u(), cam.kemPub.b64u())
                CameraChannel(dev, camera).open(b.s("enc"), b.s("ct"))
            }
        }
        // Hub token: verify the other side's signature.
        val token = v["hub_auth"]!!.jsonObject.s("token").split(".")
        assertTrue(Trust.verify(dev.sigPub, "whitebox.v2 hub-auth\u0000${token[0]}".toByteArray(), token[1].fromB64u()!!))
        // The camera's setup hello (Rust only): same rendezvous, opens with the secret.
        val h = v["setup_hello"]?.jsonObject ?: return
        val code = SetupCode(h.s("secret"), null)
        assertEquals(h.s("rendezvous"), code.rendezvous)
        assertEquals(cam.sigPub.b64u(), code.openHello(h.s("hello")).sigPub)
        assertThrows(TrustError::class.java) { SetupCode(wifi = null).openHello(h.s("hello")) }
    }

    /** Boxes this side seals open with this side's keys, and with the vector keys
     *  (the same check wb-trust runs on the Swift vectors). */
    @Test
    fun kotlinSealsWhatOthersOpen() {
        val v = vectors("rust-vectors.json")
        val cam = load(Party(v["camera"]!!.jsonObject))
        val dev = load(Party(v["device"]!!.jsonObject))
        val camera = CameraInfo(cam.id, "pan", "x", cam.sigPub.b64u(), cam.kemPub.b64u())
        val device = DeviceInfo(dev.id, "Pixel", "Google Pixel 9", dev.sigPub.b64u(), dev.kemPub.b64u())
        val frame = CameraChannel(dev, camera).seal(SealedMsg.Join(ByteArray(16) { 9 }.b64u(), device))
        val s = frame.msg as HubMsg.Sealed
        val (sig, body) = Trust.open(s.enc.fromB64u()!!, s.ct.fromB64u()!!, cam)
        assertTrue(Trust.verify(dev.sigPub, Trust.signedBytes(s.enc.fromB64u()!!, body), sig))
        assertEquals(SealedMsg.Join(ByteArray(16) { 9 }.b64u(), device), SealedBody.decode(body).msg)
        // A hub token this side makes verifies like the hub verifies it.
        val t = HubAuth.token(dev, "pan", HubAuth.Purpose.WS, 1_764_547_200_000).split(".")
        assertTrue(Trust.verify(dev.sigPub, "whitebox.v2 hub-auth\u0000${t[0]}".toByteArray(), t[1].fromB64u()!!))
        val payload = json(t[0].fromB64u()!!.toString(Charsets.UTF_8)).jsonObject
        assertEquals(dev.id, payload.s("d"))
        assertEquals("pan", payload.s("c"))
        assertEquals("ws", payload.s("p"))
        assertEquals(16, payload.s("n").length)
    }

    /** Writes kotlin-vectors.json (when missing or WB_WRITE_VECTORS is set);
     *  crates/wb-trust/tests/vectors.rs opens and verifies them. Same shape and
     *  cases as the Swift vectors. */
    @Test
    fun kotlinVectors() {
        val file = File(fixtures, "crypto/kotlin-vectors.json")
        if (System.getenv("WB_WRITE_VECTORS") != null || !file.exists()) {
            val cam = SoftwareKeys.generate()
            val dev = SoftwareKeys.generate()
            val device = DeviceInfo(dev.id, "Kotlin Pixel", "Google Pixel 9", dev.sigPub.b64u(), dev.kemPub.b64u())
            val cases = listOf(
                Triple("device_to_camera", dev to cam, SealedMsg.Offer("s-1", "v=0\r\no=- 1 2 IN IP4 0.0.0.0\r\n")),
                Triple("device_to_camera", dev to cam, SealedMsg.Join(ByteArray(16) { 9 }.b64u(), device)),
                Triple("camera_to_device", cam to dev, SealedMsg.JoinPending("r-1", "12345678")),
                Triple("camera_to_device", cam to dev, SealedMsg.Revoked),
            )
            fun party(k: SoftwareKeys) = kotlinx.serialization.json.buildJsonObject {
                put("sig_priv", JsonPrimitive(k.sigRaw.b64u())); put("kem_priv", JsonPrimitive(k.kemRaw.b64u()))
                put("sig_pub", JsonPrimitive(k.sigPub.b64u())); put("kem_pub", JsonPrimitive(k.kemPub.b64u())); put("id", JsonPrimitive(k.id))
            }
            val t = 1_764_547_200_000
            val v = kotlinx.serialization.json.buildJsonObject {
                put("camera", party(cam))
                put("device", party(dev))
                put("safety", JsonPrimitive(Trust.safetyCode(cam.sigPub, dev.sigPub)))
                put("boxes", JsonArray(cases.map { (dir, keys, msg) ->
                    val (from, to) = keys
                    val body = SealedBody(from.id, to.id, t, ByteArray(16) { 2 }.b64u(), msg).encoded()
                    val (enc, ct) = Trust.seal(body, to.kemPub, from)
                    kotlinx.serialization.json.buildJsonObject {
                        put("direction", JsonPrimitive(dir)); put("enc", JsonPrimitive(enc.b64u()))
                        put("ct", JsonPrimitive(ct.b64u())); put("body", JsonPrimitive(body.toString(Charsets.UTF_8)))
                    }
                }))
                put("hub_auth", kotlinx.serialization.json.buildJsonObject {
                    put("token", JsonPrimitive(HubAuth.token(dev, "pan", HubAuth.Purpose.WS, t)))
                    put("device_id", JsonPrimitive(dev.id)); put("t", JsonPrimitive(t))
                })
                put("setup_code", JsonPrimitive(SetupCode(ByteArray(16) { 7 }.b64u(), SetupCode.Wifi("the Matrix: ☕", "pa:ss%w0rd!")).text))
            }
            file.writeText(Json { prettyPrint = true }.encodeToString(JsonObject.serializer(), v) + "\n")
        }
        val v = vectors("kotlin-vectors.json")
        assertEquals(4, (v["boxes"] as JsonArray).size)
        openVectors(v)
    }

    /** The camera's push note (crates/wb-trust push.rs): open it, and seal the
     *  same bytes with the same nonce to the same payload. */
    @Test
    fun pushVector() {
        val v = vectors("push.json")
        val key = v.s("key").fromB64u()!!
        val note = PushBox.open(key, v.s("camera"), v.s("payload"))
        assertEquals("Front door ☕", note.name)
        assertEquals("motion", note.kind)
        assertEquals(1_764_547_200_000, note.atMs)
        assertEquals(v.s("payload"), PushBox.seal(key, v.s("camera"), v.s("note").toByteArray(), v.s("nonce").fromB64u()!!))
        assertThrows(TrustError::class.java) { PushBox.open(key, "another", v.s("payload")) }
        assertThrows(TrustError::class.java) { PushBox.open(ByteArray(32) { 1 }, v.s("camera"), v.s("payload")) }
        assertEquals("""{"home":true,"ts":1764547200123}""", v.s("presence"))
        assertEquals(v.s("presence_blob"), PushBox.sealPresence(key, v.s("device"), true, 1_764_547_200_123, v.s("nonce").fromB64u()!!))
        val img = note.img!!
        assertEquals(v.s("image_id"), img.id)
        assertEquals(v.s("image_key"), img.key)
        val blob = v.s("image_blob").fromB64u()!!
        assertArrayEquals(v.s("image_jpeg").fromB64u(), AlertImage.open(img, v.s("camera"), note.atMs, blob))
        assertThrows(TrustError::class.java) { AlertImage.open(img, v.s("camera"), note.atMs + 1, blob) }
        assertThrows(TrustError::class.java) { AlertImage.open(img, "another", note.atMs, blob) }
        assertThrows(TrustError::class.java) { AlertImage.open(img, v.s("camera"), note.atMs, blob.copyOf(blob.size - 1)) }
    }

    @Test
    fun safetyCodeFormat() {
        val code = Trust.safetyCode(ByteArray(65) { 4 }, ByteArray(65) { 5 })
        assertEquals(8, code.length)
        assertTrue(code.all { it.isDigit() })
        assertEquals("1234 5678", Trust.formatSafety("12345678"))
    }

    @Test
    fun cloudVector() {
        val v = vectors("cloud.json")
        val cam = load(Party(v["camera"]!!.jsonObject))
        val dev = load(Party(v["device"]!!.jsonObject))
        val epoch = v["epoch"]!!.jsonPrimitive.content.toInt()
        val epochKey = v.s("epoch_key").fromB64u()!!
        val kr = CloudKeyring.from(v["keyring"]!!.jsonObject)
        val env = CloudManifestEnvelope.from(v["envelope"]!!.jsonObject)
        val expected = CloudManifest.from(v["manifest"]!!.jsonObject)

        val epochs = CloudCrypto.openKeyring(kr, dev, cam.sigPub)
        assertArrayEquals(epochKey, epochs[epoch])
        val opened = CloudCrypto.openManifest(env, cam.sigPub, epochKey)
        assertEquals(expected, opened)
    }
}

class LinksTest {
    @Test
    fun roundTrip() {
        val cam = SoftwareKeys.generate()
        val link = WhiteboxLink(
            WhiteboxLink.Kind.JOIN, "https://dash.whitebox.sh", "pan", "Front door + porch & co",
            cam.sigPub, cam.kemPub, randomBytes(16).b64u(), "Conner's Pixel",
        )
        val again = WhiteboxLink.parse(link.url)!!
        assertEquals(link, again)
        assertEquals("Front door + porch & co", again.name)
        assertEquals("Conner's Pixel", again.invitedBy)
        assertEquals(cam.id, again.camera.id)
    }

    /** As iOS's URLComponents writes it: most punctuation raw, `+` as %2B. */
    @Test
    fun parsesIosLinks() {
        val cam = SoftwareKeys.generate()
        val s = randomBytes(16).b64u()
        val text = "whitebox://join?v=2&hub=https://dash.whitebox.sh&cam=pan&name=Front%20door%20%2B%20porch" +
            "&sig=${cam.sigPub.b64u()}&kem=${cam.kemPub.b64u()}&s=$s&by=Conner's%20iPhone"
        val link = WhiteboxLink.parse(text)!!
        assertEquals("https://dash.whitebox.sh", link.server)
        assertEquals("Front door + porch", link.name)
        assertEquals("Conner's iPhone", link.invitedBy)
    }

    @Test
    fun plainHttpRelaysAreRefused() {
        val cam = SoftwareKeys.generate()
        val link = WhiteboxLink(WhiteboxLink.Kind.JOIN, "http://dash.whitebox.sh", "pan", "Cam", cam.sigPub, cam.kemPub, randomBytes(16).b64u())
        assertNull(WhiteboxLink.parse(link.url))
        assertNotNull(WhiteboxLink.parse(link.copy(server = "https://dash.whitebox.sh").url))
    }

    @Test
    fun setupCodeIsSmall() {
        val code = SetupCode(wifi = SetupCode.Wifi("a-typical-network", "correcthorsebattery"))
        assertTrue(code.text.startsWith("WB2:"))
        assertTrue(code.text.length <= 70)
        assertEquals(26, SetupCode(wifi = null).text.length)
    }

    @Test
    fun wifiRuleMatchesTheCamera() {
        assertTrue(SetupCode.Wifi("home", "correcthorse").isValid)
        assertTrue(SetupCode.Wifi("Café ☕ 5G", "p@ss w\"rd").isValid)
        for ((ssid, pass) in listOf(
            "x\"\nctrl_interface=/tmp" to "correcthorse", "back\\slash" to "correcthorse", "-oops" to "correcthorse",
            "home" to "-correcthorse", "home" to "pass\nword1", "home" to "pässwörd1", "home" to "",
        )) {
            assertFalse("$ssid $pass", SetupCode.Wifi(ssid, pass).isValid)
        }
    }
}
