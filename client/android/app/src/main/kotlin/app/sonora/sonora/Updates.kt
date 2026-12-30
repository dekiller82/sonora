package app.sonora.sonora

import android.app.Activity
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageInstaller
import android.os.Build
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel
import java.io.File
import java.util.UUID
import kotlin.concurrent.thread

/** Gives a downloaded package to Android's installer. Android checks that the same key signed it as this app. */
class Updates(private val activity: Activity, messenger: BinaryMessenger) : MethodChannel.MethodCallHandler {
    /** A secret name, so that other apps cannot send a false status. Older systems cannot keep them out otherwise. */
    private val action = "app.sonora.sonora.UPDATE_${UUID.randomUUID()}"
    private val channel = MethodChannel(messenger, "sonora/updates").apply { setMethodCallHandler(this@Updates) }
    private var waiting: MethodChannel.Result? = null
    private val receiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            when (val status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
                PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                    @Suppress("DEPRECATION")
                    val ask = intent.getParcelableExtra<Intent>(Intent.EXTRA_INTENT)
                    if (ask != null) activity.startActivity(ask) else finish("Android did not open its installer.")
                }
                PackageInstaller.STATUS_SUCCESS -> finish(null)
                PackageInstaller.STATUS_FAILURE_ABORTED -> finish("The update was cancelled.")
                PackageInstaller.STATUS_FAILURE_CONFLICT -> finish("This copy of Sonora was signed with another key. Remove it once, then install the new version.")
                PackageInstaller.STATUS_FAILURE_STORAGE -> finish("There is not enough free space for the update.")
                else -> finish(intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE) ?: "Android refused the update ($status).")
            }
        }
    }

    init {
        val filter = IntentFilter(action)
        if (Build.VERSION.SDK_INT >= 33) {
            activity.registerReceiver(receiver, filter, Context.RECEIVER_NOT_EXPORTED)
        } else {
            @Suppress("UnspecifiedRegisterReceiverFlag")
            activity.registerReceiver(receiver, filter)
        }
    }

    fun close() {
        channel.setMethodCallHandler(null)
        activity.unregisterReceiver(receiver)
    }

    private fun finish(problem: String?) {
        val r = waiting ?: return
        waiting = null
        if (problem == null) r.success(null) else r.error("update", problem, null)
    }

    override fun onMethodCall(call: MethodCall, result: MethodChannel.Result) {
        if (call.method != "install") return result.notImplemented()
        waiting?.error("update", "Another update started.", null)
        waiting = result
        val file = File(call.arguments as String)
        thread {
            try {
                install(file)
            } catch (e: Exception) {
                activity.runOnUiThread { finish(e.message ?: "The update could not be installed.") }
            } finally {
                file.delete()
            }
        }
    }

    private fun install(file: File) {
        val installer = activity.packageManager.packageInstaller
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
        params.setAppPackageName(activity.packageName)
        params.setSize(file.length())
        // After the first update, Android can install the next ones without asking again.
        if (Build.VERSION.SDK_INT >= 31) params.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
        installer.openSession(installer.createSession(params)).use { session ->
            session.openWrite("sonora.apk", 0, file.length()).use { out ->
                file.inputStream().use { it.copyTo(out) }
                session.fsync(out)
            }
            val mutable = if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0
            val done = PendingIntent.getBroadcast(activity, 0, Intent(action).setPackage(activity.packageName), PendingIntent.FLAG_UPDATE_CURRENT or mutable)
            session.commit(done.intentSender)
        }
    }
}
