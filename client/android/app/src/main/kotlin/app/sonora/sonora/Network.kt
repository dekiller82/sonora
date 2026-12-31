package app.sonora.sonora

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network as AndroidNetwork
import android.net.NetworkCapabilities
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel

/** Tells the app whether the connection counts data, so that it can stream smaller copies, and the name of the phone. */
object Network {
    private var watching: ConnectivityManager.NetworkCallback? = null

    fun attach(engine: FlutterEngine, context: Context) {
        val channel = MethodChannel(engine.dartExecutor.binaryMessenger, "sonora/network")
        channel.setMethodCallHandler { call, result ->
            when (call.method) {
                "deviceName" -> result.success(Settings.Global.getString(context.contentResolver, "device_name") ?: Build.MODEL)
                else -> result.notImplemented()
            }
        }
        val manager = context.applicationContext.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
        watching?.let(manager::unregisterNetworkCallback)
        val watch = object : ConnectivityManager.NetworkCallback() {
            private var last: Boolean? = null

            override fun onCapabilitiesChanged(network: AndroidNetwork, about: NetworkCapabilities) {
                val metered = !about.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED)
                if (metered != last) {
                    last = metered
                    channel.invokeMethod("metered", metered)
                }
            }
        }
        watching = watch
        manager.registerDefaultNetworkCallback(watch, Handler(Looper.getMainLooper()))
    }
}
