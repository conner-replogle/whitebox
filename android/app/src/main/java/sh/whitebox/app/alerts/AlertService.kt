// The alert connection: a foreground service that keeps the process (and so
// each camera's hub socket in AppModel) alive while motion alerts are on.
// `specialUse`, not `dataSync`: Android 15+ budgets dataSync services and then
// refuses to restart them from the background, which silently ends alerts.
// Its notification can be hidden (Notifications.service). A boot receiver
// re-arms it, and a WorkManager check every 30 minutes is the safety net. Exempt the app from battery optimisation or some phones pause
// the connection: `adb shell cmd deviceidle whitelist +sh.whitebox.app`.
package sh.whitebox.app.alerts

import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.IBinder
import android.util.Log
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import androidx.work.CoroutineWorker
import androidx.work.ExistingPeriodicWorkPolicy
import androidx.work.PeriodicWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import sh.whitebox.app.WhiteboxApp
import java.util.concurrent.TimeUnit

class AlertService : Service() {
    override fun onCreate() {
        super.onCreate()
        Notifications.ensureChannels(this)
        try {
            ServiceCompat.startForeground(
                this, Notifications.SERVICE_ID, Notifications.service(this),
                ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE,
            )
            running = true
        } catch (e: RuntimeException) {
            // Android 12+ can refuse a start from the background; the check retries later.
            Log.w(TAG, "startForeground refused", e)
            stopSelf()
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val app = application as WhiteboxApp
        if (!app.alerts.enabled) {
            stopSelf()
            return START_NOT_STICKY
        }
        app.model.alertsChanged()
        return START_STICKY
    }

    /** Android 15+ service timeouts (specialUse shouldn't get one): stop
     *  gracefully rather than be killed; the check re-arms later. */
    override fun onTimeout(startId: Int, fgsType: Int) {
        Log.w(TAG, "foreground service timed out (type $fgsType)")
        stopSelf()
    }

    override fun onDestroy() {
        running = false
        val app = application as WhiteboxApp
        // Nothing keeps the hubs up in the background any more.
        if (!app.model.foreground) app.model.alertsChanged()
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null

    companion object {
        private const val TAG = "whitebox"

        @Volatile
        var running = false
            private set

        fun start(context: Context) {
            try {
                ContextCompat.startForegroundService(context, Intent(context, AlertService::class.java))
            } catch (e: RuntimeException) {
                Log.w(TAG, "could not start the alert connection", e)
            }
        }

        fun stop(context: Context) {
            context.stopService(Intent(context, AlertService::class.java))
        }
    }
}

/** Re-arms the alert connection after a reboot or an app update. */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val app = context.applicationContext as WhiteboxApp
        if (app.alerts.enabled) {
            AlertService.start(context)
            AlertCheck.schedule(context)
        }
    }
}

/** Every 30 minutes: if alerts are on and the service isn't, start it again. */
class AlertCheck(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result {
        val app = applicationContext as WhiteboxApp
        if (app.alerts.enabled && !AlertService.running) AlertService.start(applicationContext)
        return Result.success()
    }

    companion object {
        private const val NAME = "alert-check"

        fun schedule(context: Context) {
            WorkManager.getInstance(context).enqueueUniquePeriodicWork(
                NAME, ExistingPeriodicWorkPolicy.KEEP, PeriodicWorkRequestBuilder<AlertCheck>(30, TimeUnit.MINUTES).build(),
            )
        }

        fun cancel(context: Context) {
            WorkManager.getInstance(context).cancelUniqueWork(NAME)
        }
    }
}
