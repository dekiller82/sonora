package app.sonora.sonora

import com.ryanheise.audioservice.AudioServiceActivity
import io.flutter.embedding.engine.FlutterEngine

class MainActivity : AudioServiceActivity() {
    private var updates: Updates? = null

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        Speakers.attach(flutterEngine, this)
        Network.attach(flutterEngine, this)
        updates = Updates(this, flutterEngine.dartExecutor.binaryMessenger)
    }

    override fun cleanUpFlutterEngine(flutterEngine: FlutterEngine) {
        updates?.close()
        updates = null
        super.cleanUpFlutterEngine(flutterEngine)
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
