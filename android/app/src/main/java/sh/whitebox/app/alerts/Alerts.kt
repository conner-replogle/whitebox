// Motion alerts on Android.
//
// The iOS app gets alerts through Apple push: the camera seals a note for
// APNs and the relay forwards it. Android has no APNs and this app uses no
// Firebase, so alerts come from the app's own connection instead: while
// alerts are on, a foreground service (AlertService) keeps each camera's hub
// socket open, and the camera already sends every paired device a sealed
// `event` when motion starts (crates/whiteboxd signaling.rs). The phone opens
// it and posts the notification itself. The relay still sees only sealed
// boxes, and no third party is involved at all.
//
// Android requires a foreground service to post a notification of its own.
// This one is silent and minimised, can be swiped away (Android 13+), and its
// "Hide" button opens the channel's settings to turn it off for good. The
// service keeps running either way.
//
// What iOS has that this doesn't (yet): alert pictures (they travel in the
// APNs note's key) and "quiet at home" (a geofence reporting presence).
package sh.whitebox.app.alerts

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.content.pm.PackageManager
import android.os.Build
import android.provider.Settings
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import sh.whitebox.app.MainActivity
import sh.whitebox.app.R
import sh.whitebox.app.model.CameraSession
import sh.whitebox.app.store.PairedCamera
import sh.whitebox.app.store.PushKeys
import sh.whitebox.kit.CameraEvent
import sh.whitebox.kit.NotifyMode
import sh.whitebox.kit.NotifySettings
import sh.whitebox.kit.PushEnv
import sh.whitebox.kit.SealedMsg
import sh.whitebox.kit.Trust
import sh.whitebox.kit.b64u

class Alerts(private val context: Context, private val prefs: SharedPreferences, private val pushKeys: PushKeys) {
    /** The user turned motion alerts on (the service runs while this is true). */
    var enabled by mutableStateOf(prefs.getBoolean(KEY_ENABLED, false))
        private set

    /** Notifications are allowed (Android 13+ asks). */
    var permission by mutableStateOf(hasPermission(context))
        private set

    /** The alert connection's own notification would show (its channel is on). */
    var connectionShown by mutableStateOf(Notifications.connectionShown(context))
        private set
    var modes by mutableStateOf(loadModes())
        private set

    /** The camera whose live view is on screen (its alerts aren't posted). */
    var watching: String? = null

    /** Settings changed: re-send them to every connected camera. */
    var onSettingsChanged: (() -> Unit)? = null

    /** Alerts turned on or off: the model connects or drops the hubs. */
    var onEnabledChanged: (() -> Unit)? = null

    private val lastAlert = HashMap<String, Long>()

    fun refreshPermission() {
        permission = hasPermission(context)
        connectionShown = Notifications.connectionShown(context)
    }

    fun enable(on: Boolean) {
        enabled = on
        prefs.edit().putBoolean(KEY_ENABLED, on).apply()
        if (on) {
            AlertService.start(context)
            AlertCheck.schedule(context)
        } else {
            AlertService.stop(context)
            AlertCheck.cancel(context)
        }
        onEnabledChanged?.invoke()
        onSettingsChanged?.invoke()
    }

    /** Android offers Always and Off: "away" modes need presence, which this
     *  app doesn't report yet. */
    fun mode(camera: String): NotifyMode = modes[camera] ?: NotifyMode.ALWAYS

    fun setMode(mode: NotifyMode, camera: String) {
        modes = modes + (camera to mode)
        prefs.edit().putString(KEY_MODES, modes.entries.joinToString(",") { "${it.key}=${it.value.wire}" }).apply()
        onSettingsChanged?.invoke()
    }

    private fun loadModes(): Map<String, NotifyMode> = (prefs.getString(KEY_MODES, "") ?: "").split(',').mapNotNull {
        val kv = it.split('=')
        if (kv.size == 2) kv[0] to NotifyMode.of(kv[1]) else null
    }.toMap()

    /** What to tell `camera`: no APNs token (so it sends no pushes), this
     *  phone's push key for it, and the mode. */
    fun settings(camera: String): NotifySettings? = runCatching {
        NotifySettings("", PushEnv.PRODUCTION, pushKeys.keyOrCreate(camera).b64u(), if (enabled) mode(camera) else NotifyMode.OFF, images = false)
    }.getOrNull()

    fun updateTargets(cameras: List<PairedCamera>) {
        val ids = cameras.map { it.id }.toSet()
        pushKeys.retain(ids)
        if (modes.keys.any { it !in ids }) {
            modes = modes.filterKeys { it in ids }
            prefs.edit().putString(KEY_MODES, modes.entries.joinToString(",") { "${it.key}=${it.value.wire}" }).apply()
        }
    }

    /** The app came to the foreground. */
    fun becameActive() {
        refreshPermission()
        if (enabled) AlertService.start(context)
    }

    /** A sealed message from a camera that may deserve a notification. */
    fun onCameraMessage(session: CameraSession, msg: SealedMsg) {
        if (!permission) return
        when (msg) {
            is SealedMsg.Event -> {
                if (msg.event !is CameraEvent.MotionStarted || !enabled || mode(session.id) == NotifyMode.OFF) return
                if (watching == session.id) return
                // At most one a minute per camera, as the camera does for push.
                val now = System.currentTimeMillis()
                if (now - (lastAlert[session.id] ?: 0) < 60_000) return
                lastAlert[session.id] = now
                Notifications.motion(context, session.id, session.name)
            }
            is SealedMsg.JoinRequest -> {
                if (watching == session.id) return
                Notifications.joinRequest(context, session.id, session.name, msg.request.device.name, Trust.formatSafety(msg.request.safety))
            }
            else -> {}
        }
    }

    companion object {
        private const val KEY_ENABLED = "alerts.enabled"
        private const val KEY_MODES = "alerts.modes"

        /** Android 12 has no notification permission: only the app-wide switch. */
        fun hasPermission(context: Context): Boolean =
            if (Build.VERSION.SDK_INT >= 33) {
                ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
            } else {
                NotificationManagerCompat.from(context).areNotificationsEnabled()
            }
    }
}

object Notifications {
    const val MOTION = "motion"
    const val JOINS = "joins"
    const val SERVICE = "service"
    const val SERVICE_ID = 1
    const val EXTRA_CAMERA = "camera"

    fun ensureChannels(context: Context) {
        val nm = context.getSystemService(NotificationManager::class.java)
        nm.createNotificationChannels(
            listOf(
                NotificationChannel(MOTION, "Motion", NotificationManager.IMPORTANCE_HIGH).apply {
                    description = "When a camera sees motion"
                },
                NotificationChannel(JOINS, "Join requests", NotificationManager.IMPORTANCE_HIGH).apply {
                    description = "When someone asks to join a camera you own"
                },
                NotificationChannel(SERVICE, "Alert connection", NotificationManager.IMPORTANCE_MIN).apply {
                    description = "Shown while Whitebox stays connected to your cameras for alerts"
                    setShowBadge(false)
                },
            ),
        )
    }

    private fun open(context: Context, camera: String?): PendingIntent {
        val i = Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP)
        camera?.let { i.putExtra(EXTRA_CAMERA, it) }
        return PendingIntent.getActivity(context, camera?.hashCode() ?: 0, i, PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
    }

    fun motion(context: Context, camera: String, name: String) {
        val n = NotificationCompat.Builder(context, MOTION)
            .setSmallIcon(R.drawable.ic_logo)
            .setContentTitle(name)
            .setContentText("Motion detected")
            .setCategory(NotificationCompat.CATEGORY_EVENT)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setAutoCancel(true)
            .setContentIntent(open(context, camera))
            .build()
        post(context, "motion:$camera".hashCode(), n)
    }

    fun joinRequest(context: Context, camera: String, cameraName: String, device: String, safety: String) {
        val n = NotificationCompat.Builder(context, JOINS)
            .setSmallIcon(R.drawable.ic_logo)
            .setContentTitle("$device wants to join $cameraName")
            .setContentText("Check the code $safety matches, then approve in Devices.")
            .setCategory(NotificationCompat.CATEGORY_SOCIAL)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setAutoCancel(true)
            .setContentIntent(open(context, camera))
            .build()
        post(context, "join:$camera".hashCode(), n)
    }

    /** The alert service's notification, which Android requires. Not ongoing,
     *  so Android 13+ lets it be swiped away while the service runs on. */
    fun service(context: Context): Notification = NotificationCompat.Builder(context, SERVICE)
        .setSmallIcon(R.drawable.ic_logo)
        .setContentTitle("Motion alerts are on")
        .setContentText("Hide this notification and alerts keep working.")
        .setPriority(NotificationCompat.PRIORITY_MIN)
        .setCategory(NotificationCompat.CATEGORY_SERVICE)
        .setSilent(true)
        .setShowWhen(false)
        .setOngoing(false)
        .setContentIntent(open(context, null))
        .addAction(0, "Hide", PendingIntent.getActivity(context, 1, connectionSettings(context), PendingIntent.FLAG_IMMUTABLE))
        .build()

    /** Whether the service's notification would show. Android raises a
     *  minimised service channel to "low" until the user picks a level, so
     *  only the user turning the channel off hides it. */
    fun connectionShown(context: Context): Boolean {
        val nm = context.getSystemService(NotificationManager::class.java)
        val channel = nm.getNotificationChannel(SERVICE) ?: return true
        return nm.areNotificationsEnabled() && channel.importance != NotificationManager.IMPORTANCE_NONE
    }

    /** The system page for the service's channel, where it can be turned off. */
    fun connectionSettings(context: Context): Intent {
        ensureChannels(context)
        return Intent(Settings.ACTION_CHANNEL_NOTIFICATION_SETTINGS)
            .putExtra(Settings.EXTRA_APP_PACKAGE, context.packageName)
            .putExtra(Settings.EXTRA_CHANNEL_ID, SERVICE)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    }

    private fun post(context: Context, id: Int, n: Notification) {
        if (!Alerts.hasPermission(context)) return
        NotificationManagerCompat.from(context).notify(id, n)
    }
}
