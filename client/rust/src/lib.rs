pub mod api;
#[allow(clippy::all)]
mod frb_generated;

/// The sound and network libraries need Android's application context.
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_app_sonora_sonora_SonoraApp_initNative(env: jni::JNIEnv, _this: jni::objects::JObject, context: jni::objects::JObject) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let (Ok(vm), Ok(ctx)) = (env.get_java_vm(), env.new_global_ref(context)) else { return };
        // SAFETY: both pointers stay valid for the life of the process, because the reference is never released.
        unsafe { ndk_context::initialize_android_context(vm.get_java_vm_pointer().cast(), ctx.as_obj().as_raw().cast()) };
        std::mem::forget(ctx);
    });
}
