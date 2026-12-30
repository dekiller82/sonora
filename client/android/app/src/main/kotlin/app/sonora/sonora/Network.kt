package app.sonora.sonora

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network as AndroidNetwork
import android.net.NetworkCapabilities
import android.os.Handler
import android.os.Looper
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel

/** Tells the app whether the connection counts data, so that it can stream smaller copies. */
object Network {
    private var watching: ConnectivityManager.NetworkCallback? = null

    fun attach(engine: FlutterEngine, context: Context) {
        val channel = MethodChannel(engine.dartExecutor.binaryMessenger, "sonora/network")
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
