package app.sonora.sonora

import android.content.Context
import android.net.wifi.WifiManager
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel

/** Wi-Fi locks for finding speakers and for sending music to them. */
object Speakers {
    private var wifi: WifiManager.WifiLock? = null
    private var search: WifiManager.MulticastLock? = null

    private fun manager(context: Context) = context.applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager

    fun attach(engine: FlutterEngine, context: Context) {
        MethodChannel(engine.dartExecutor.binaryMessenger, "sonora/speakers").setMethodCallHandler { call, result ->
            if (call.method == "lock") {
                lock(context, call.arguments == true)
                result.success(null)
            } else {
                result.notImplemented()
            }
        }
    }

    private fun lock(context: Context, on: Boolean) {
        // Its replacement only works while the screen is on.
        @Suppress("DEPRECATION")
        val l = wifi ?: manager(context).createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "sonora:speaker").apply { setReferenceCounted(false) }.also { wifi = it }
        if (on) l.acquire() else l.release()
    }

    /** Android drops the answers of speakers unless an app asks for them. */
    fun listen(context: Context, on: Boolean) {
        val l = search ?: manager(context).createMulticastLock("sonora:search").apply { setReferenceCounted(false) }.also { search = it }
        if (on) l.acquire() else l.release()
    }
}
