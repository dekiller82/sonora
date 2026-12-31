package app.sonora.sonora

import android.content.Intent
import com.ryanheise.audioservice.AudioServiceActivity
import io.flutter.embedding.engine.FlutterEngine

class MainActivity : AudioServiceActivity() {
    private var updates: Updates? = null
    private var links: Links? = null
    private var files: Files? = null

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        Speakers.attach(flutterEngine, this)
        Network.attach(flutterEngine, this)
        updates = Updates(this, flutterEngine.dartExecutor.binaryMessenger)
        links = Links(this, flutterEngine.dartExecutor.binaryMessenger)
        files = Files(this, flutterEngine.dartExecutor.binaryMessenger)
    }

    override fun cleanUpFlutterEngine(flutterEngine: FlutterEngine) {
        updates?.close()
        updates = null
        links?.close()
        links = null
        files?.close()
        files = null
        super.cleanUpFlutterEngine(flutterEngine)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        links?.opened(intent)
    }

    @Deprecated("Flutter's activity has no newer way")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        if (links?.scanned(requestCode, resultCode, data) != true && files?.picked(requestCode, resultCode, data) != true) super.onActivityResult(requestCode, resultCode, data)
    }

    override fun onStart() {
        super.onStart()
        Speakers.listen(this, true)
    }

    override fun onStop() {
        Speakers.listen(this, false)
        super.onStop()
    }
}
