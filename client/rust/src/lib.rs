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

/// Called by the Windows runner before it opens a window, for `sonora.exe --finish-update <installed sonora.exe>`.
#[cfg(windows)]
#[unsafe(no_mangle)]
pub extern "C" fn sonora_finish_update() -> i32 {
    let start = std::env::args_os().nth(2).unwrap_or_default();
    sonora_core::update::finish(std::path::Path::new(&start)).is_err() as i32
}
