package app.sonora.sonora

import android.app.Application
import android.content.Context

/** Gives the Rust library the context it needs for sound and network, before anything uses it. */
class SonoraApp : Application() {
    override fun onCreate() {
        super.onCreate()
        System.loadLibrary("sonora_bridge")
        initNative(this)
    }

    private external fun initNative(context: Context)
}
