package sh.whitebox.app

import android.app.Application
import android.content.Context
import android.graphics.Bitmap
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner
import sh.whitebox.app.alerts.Alerts
import sh.whitebox.app.alerts.Notifications
import sh.whitebox.app.model.AppModel
import sh.whitebox.app.model.Prefs
import sh.whitebox.app.store.PushKeys
import sh.whitebox.app.store.SecureFiles
import sh.whitebox.app.webrtc.Rtc
import java.io.File
import java.net.URLDecoder
import java.net.URLEncoder
import java.util.UUID

class WhiteboxApp : Application() {
    lateinit var model: AppModel
        private set
    lateinit var alerts: Alerts
        private set
    lateinit var photos: PhotoStore
        private set
    lateinit var lock: AppLock
        private set

    override fun onCreate() {
        super.onCreate()
        Rtc.init(this)
        Notifications.ensureChannels(this)
        val prefs = getSharedPreferences(Prefs.FILE, Context.MODE_PRIVATE)
        val files = SecureFiles(this)
        alerts = Alerts(this, prefs, PushKeys(files))
        model = AppModel(this, prefs, files, alerts)
        alerts.onEnabledChanged = { model.alertsChanged() }
        photos = PhotoStore(this)
        lock = AppLock(prefs)
        // Hubs follow the app on screen (and alerts): a whole-process view, so
        // rotating or a dialog doesn't drop them.
        ProcessLifecycleOwner.get().lifecycle.addObserver(object : DefaultLifecycleObserver {
            override fun onStart(owner: LifecycleOwner) = model.onForeground(true)
            override fun onStop(owner: LifecycleOwner) {
                model.onForeground(false)
                lock.background()
            }
        })
        if (alerts.enabled) alerts.becameActive()
    }
}

/** Optional biometric lock when the app opens (iOS: "Require Face ID"). */
class AppLock(private val prefs: android.content.SharedPreferences) {
    var enabled by mutableStateOf(prefs.getBoolean(Prefs.APP_LOCK, false))
        private set
    var locked by mutableStateOf(enabled)
        private set

    fun enable(on: Boolean) {
        enabled = on
        prefs.edit().putBoolean(Prefs.APP_LOCK, on).apply()
    }

    fun background() {
        if (enabled) locked = true
    }

    fun unlocked() {
        locked = false
    }
}

/** Photos taken from the stream. They stay in the app's private storage
 *  (encrypted by Android until the phone is first unlocked) until the user
 *  shares one. */
class PhotoStore(context: Context) {
    data class Photo(val file: File, val dateMs: Long, val camera: String)

    private val dir = File(context.filesDir, "photos").apply { mkdirs() }
    var photos by mutableStateOf<List<Photo>>(emptyList())
        private set

    init {
        reload()
    }

    fun reload() {
        photos = (dir.listFiles() ?: emptyArray()).filter { it.extension == "jpg" }.map { f ->
            val camera = runCatching { URLDecoder.decode(f.nameWithoutExtension.substringBefore("__"), "UTF-8") }.getOrDefault("")
            Photo(f, f.lastModified(), camera)
        }.sortedByDescending { it.dateMs }
    }

    fun save(image: Bitmap, camera: String): Photo? {
        val name = URLEncoder.encode(camera, "UTF-8") + "__" + UUID.randomUUID() + ".jpg"
        val f = File(dir, name)
        val tmp = File(dir, "$name.tmp")
        val ok = runCatching { tmp.outputStream().use { image.compress(Bitmap.CompressFormat.JPEG, 92, it) } && tmp.renameTo(f) }.getOrDefault(false)
        if (!ok) return null
        reload()
        return photos.firstOrNull { it.file == f }
    }

    fun delete(p: Photo) {
        p.file.delete()
        reload()
    }
}
