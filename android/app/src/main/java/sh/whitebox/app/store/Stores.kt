// This phone's keys and what it is paired with. The iOS app keeps these in
// the keychain (`WhenUnlockedThisDeviceOnly`) and its keys in the Secure
// Enclave; here the keys are in the Android Keystore (hardware-backed where
// the phone has it) and everything else is in files under noBackupFilesDir,
// sealed with a Keystore AES key. Nothing here is backed up or synced, so
// losing the phone means pairing again; an owner can remove the lost one.
//
// One difference from iOS: the keys are usable while the phone is locked, so
// the alert connection (AlertService) can sign in to the relay and open the
// camera's sealed messages in the background, the way APNs and the iOS
// notification extension do it there.
package sh.whitebox.app.store

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyInfo
import android.security.keystore.KeyProperties
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import sh.whitebox.kit.CameraInfo
import sh.whitebox.kit.DeviceKeys
import sh.whitebox.kit.DeviceRole
import sh.whitebox.kit.P256
import sh.whitebox.kit.SoftwareKeys
import sh.whitebox.kit.b64u
import sh.whitebox.kit.fromB64u
import sh.whitebox.kit.randomBytes
import java.io.File
import java.security.KeyFactory
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

private const val KEYSTORE = "AndroidKeyStore"

private fun keystore(): KeyStore = KeyStore.getInstance(KEYSTORE).apply { load(null) }

/** Small files sealed with a Keystore AES-GCM key: `nonce[12] ‖ ct ‖ tag`. */
class SecureFiles(context: Context) {
    private val dir = File(context.noBackupFilesDir, "whitebox").apply { mkdirs() }

    private fun key(): SecretKey {
        (keystore().getKey(ALIAS, null) as? SecretKey)?.let { return it }
        val g = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE)
        g.init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return g.generateKey()
    }

    @Synchronized
    fun read(name: String): ByteArray? {
        val f = File(dir, name)
        if (!f.exists()) return null
        val b = f.readBytes()
        if (b.size < 12 + 16) return null
        return try {
            val c = Cipher.getInstance("AES/GCM/NoPadding")
            c.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, b.copyOfRange(0, 12)))
            c.updateAAD(name.toByteArray())
            c.doFinal(b, 12, b.size - 12)
        } catch (_: Exception) {
            null
        }
    }

    @Synchronized
    fun write(name: String, data: ByteArray) {
        val c = Cipher.getInstance("AES/GCM/NoPadding")
        c.init(Cipher.ENCRYPT_MODE, key())
        c.updateAAD(name.toByteArray())
        val sealed = c.iv + c.doFinal(data)
        val tmp = File(dir, "$name.tmp")
        tmp.writeBytes(sealed)
        if (!tmp.renameTo(File(dir, name))) throw IllegalStateException("could not save $name")
    }

    @Synchronized
    fun delete(name: String) {
        File(dir, name).delete()
    }

    fun readJson(name: String): JsonObject? = read(name)?.let { runCatching { Json.parseToJsonElement(it.decodeToString()).jsonObject }.getOrNull() }

    fun writeJson(name: String, o: JsonObject) = write(name, o.toString().toByteArray())

    companion object {
        private const val ALIAS = "whitebox.storage"
    }
}

/** Keys that never leave the Keystore: ECDSA signing and ECDH key agreement. */
class KeystoreKeys(private val sig: PrivateKey, override val sigPub: ByteArray, private val kem: PrivateKey, override val kemPub: ByteArray) : DeviceKeys {
    override fun sign(message: ByteArray): ByteArray = P256.sign(sig, message)
    override fun kemAgree(peer: ByteArray): ByteArray = P256.ecdh(kem, peer, KEYSTORE)

    /** TEE or StrongBox. */
    val hardwareBacked: Boolean
        get() = runCatching {
            val info = KeyFactory.getInstance(sig.algorithm, KEYSTORE).getKeySpec(sig, KeyInfo::class.java)
            info.securityLevel == KeyProperties.SECURITY_LEVEL_TRUSTED_ENVIRONMENT || info.securityLevel == KeyProperties.SECURITY_LEVEL_STRONGBOX
        }.getOrDefault(false)
}

/** This phone's identity: Keystore keys when the phone can hold both,
 *  otherwise software keys sealed in `SecureFiles`. */
object IdentityStore {
    private const val SIG = "whitebox.sig"
    private const val KEM = "whitebox.kem"
    private const val FILE = "identity.json"

    class Loaded(val keys: DeviceKeys, val description: String)

    fun loadOrCreate(files: SecureFiles): Loaded {
        val stored = files.readJson(FILE)
        when (stored?.get("kind")?.jsonPrimitive?.content) {
            "keystore" -> {
                val keys = keystoreKeys() ?: throw IllegalStateException(
                    "This phone's keys are missing from the Android Keystore. Remove and reinstall Whitebox, then pair again.",
                )
                return Loaded(keys, describe(keys))
            }
            "software" -> {
                fun f(k: String) = stored[k]!!.jsonPrimitive.content.fromB64u()!!
                return Loaded(SoftwareKeys.fromRaw(f("sig_priv"), f("sig_pub"), f("kem_priv"), f("kem_pub")), "App storage (no Keystore key agreement)")
            }
        }
        val made = runCatching { createKeystoreKeys() }.getOrNull()
        if (made != null) {
            files.writeJson(FILE, buildJsonObject { put("kind", JsonPrimitive("keystore")) })
            return Loaded(made, describe(made))
        }
        val sw = SoftwareKeys.generate()
        files.writeJson(FILE, buildJsonObject {
            put("kind", JsonPrimitive("software"))
            put("sig_priv", JsonPrimitive(sw.sigRaw.b64u())); put("sig_pub", JsonPrimitive(sw.sigPub.b64u()))
            put("kem_priv", JsonPrimitive(sw.kemRaw.b64u())); put("kem_pub", JsonPrimitive(sw.kemPub.b64u()))
        })
        return Loaded(sw, "App storage (no Keystore key agreement)")
    }

    private fun describe(k: KeystoreKeys) = if (k.hardwareBacked) "Android Keystore (hardware)" else "Android Keystore (software)"

    private fun keystoreKeys(): KeystoreKeys? {
        val ks = keystore()
        val sig = ks.getKey(SIG, null) as? PrivateKey ?: return null
        val kem = ks.getKey(KEM, null) as? PrivateKey ?: return null
        val sigPub = P256.x963(ks.getCertificate(SIG).publicKey as ECPublicKey)
        val kemPub = P256.x963(ks.getCertificate(KEM).publicKey as ECPublicKey)
        return KeystoreKeys(sig, sigPub, kem, kemPub)
    }

    private fun generate(alias: String, purposes: Int) {
        val g = KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, KEYSTORE)
        g.initialize(
            KeyGenParameterSpec.Builder(alias, purposes)
                .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
                .setDigests(KeyProperties.DIGEST_SHA256)
                .build(),
        )
        g.generateKeyPair()
    }

    /** Both keys, checked once (some Keystores refuse ECDH on use, not on creation). */
    private fun createKeystoreKeys(): KeystoreKeys {
        val ks = keystore()
        try {
            generate(SIG, KeyProperties.PURPOSE_SIGN or KeyProperties.PURPOSE_VERIFY)
            generate(KEM, KeyProperties.PURPOSE_AGREE_KEY)
            val keys = keystoreKeys() ?: error("keys not found after creating them")
            val m = randomBytes(32)
            require(P256.verify(keys.sigPub, m, keys.sign(m)))
            val other = P256.generate()
            require(keys.kemAgree(P256.x963(other.public as ECPublicKey)).contentEquals(P256.ecdh(other.private, keys.kemPub)))
            return keys
        } catch (e: Exception) {
            ks.deleteEntry(SIG)
            ks.deleteEntry(KEM)
            throw e
        }
    }
}

/** A camera this phone is paired with. */
data class PairedCamera(
    /** The relay's https origin. */
    val server: String,
    val camera: CameraInfo,
    val role: DeviceRole,
    val pairedAtMs: Long = System.currentTimeMillis(),
) {
    val id: String get() = camera.id

    fun json() = buildJsonObject {
        put("server", JsonPrimitive(server)); put("camera", camera.json()); put("role", JsonPrimitive(role.wire)); put("paired_at", JsonPrimitive(pairedAtMs))
    }

    companion object {
        fun from(o: JsonObject) = PairedCamera(
            o["server"]!!.jsonPrimitive.content, CameraInfo.from(o["camera"]!!.jsonObject),
            DeviceRole.of(o["role"]!!.jsonPrimitive.content), o["paired_at"]?.jsonPrimitive?.long ?: 0,
        )
    }
}

class CameraStore(private val files: SecureFiles) {
    fun load(): List<PairedCamera> =
        files.readJson(FILE)?.get("cameras")?.jsonArray?.mapNotNull { runCatching { PairedCamera.from(it.jsonObject) }.getOrNull() } ?: emptyList()

    fun save(cameras: List<PairedCamera>) = files.writeJson(FILE, buildJsonObject { put("cameras", JsonArray(cameras.map { it.json() })) })

    private companion object {
        const val FILE = "cameras.json"
    }
}

/** This phone's push key per camera (by camera key id). The camera uses it to
 *  open this phone's presence reports and to seal APNs notes; Android gets
 *  no APNs notes, but sends the key so the camera's view of each phone is the
 *  same on both platforms. */
class PushKeys(private val files: SecureFiles) {
    @Synchronized
    fun all(): Map<String, ByteArray> =
        files.readJson(FILE)?.mapNotNull { (k, v) -> v.jsonPrimitive.content.fromB64u()?.let { k to it } }?.toMap() ?: emptyMap()

    @Synchronized
    fun keyOrCreate(camera: String): ByteArray {
        val keys = all().toMutableMap()
        keys[camera]?.let { return it }
        val k = randomBytes(32)
        keys[camera] = k
        save(keys)
        return k
    }

    @Synchronized
    fun retain(cameras: Set<String>) {
        val keys = all()
        if (keys.keys.all { it in cameras }) return
        save(keys.filterKeys { it in cameras })
    }

    private fun save(keys: Map<String, ByteArray>) = files.writeJson(FILE, JsonObject(keys.mapValues { JsonPrimitive(it.value.b64u()) }))

    private companion object {
        const val FILE = "push-keys.json"
    }
}
