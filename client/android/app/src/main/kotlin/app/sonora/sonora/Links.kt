package app.sonora.sonora

import android.app.Activity
import android.content.Intent
import com.google.zxing.integration.android.IntentIntegrator
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel

/** Scans QR codes, and passes on sign-in links that the phone's camera app opened. The app asks before it uses either. */
class Links(private val activity: Activity, messenger: BinaryMessenger) {
    private var first: String? = link(activity.intent)
    private var waiting: MethodChannel.Result? = null
    private val channel = MethodChannel(messenger, "sonora/links").apply {
        setMethodCallHandler { call, result ->
            when (call.method) {
                "first" -> {
                    result.success(first)
                    first = null
                }
                "scan" -> {
                    waiting?.success(null)
                    waiting = result
                    IntentIntegrator(activity)
                        .setDesiredBarcodeFormats(IntentIntegrator.QR_CODE)
                        .setPrompt("Scan the QR code of a Sonora server or device")
                        .setBeepEnabled(false)
                        .setOrientationLocked(false)
                        .initiateScan()
                }
                else -> result.notImplemented()
            }
        }
    }

    /** Codes that approve a new device only count from the scanner, so that no web page can open them. */
    private fun link(intent: Intent?): String? {
        // Opening the app from the list of recent apps repeats its old intent.
        val again = intent != null && intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0
        return intent?.data?.takeIf { !again && it.scheme == "sonora" && it.host == "join" }?.toString()
    }

    fun opened(intent: Intent) {
        link(intent)?.let { channel.invokeMethod("link", it) }
    }

    fun scanned(request: Int, code: Int, data: Intent?): Boolean {
        if (request != IntentIntegrator.REQUEST_CODE) return false
        waiting?.success(IntentIntegrator.parseActivityResult(request, code, data)?.contents)
        waiting = null
        return true
    }

    fun close() = channel.setMethodCallHandler(null)
}
