use jni::{objects::JClass, sys::jint};

/// `HideMailActivity.onTrimMemory`, with the device's API level.
#[unsafe(no_mangle)]
extern "system" fn Java_com_hachitech_hidemail_HideMailActivity_nativeTrimMemory(
    _env: jni::JNIEnv,
    _class: JClass,
    level: jint,
    sdk: jint,
) {
    hidemail::platform::trim_memory(level, sdk);
}
