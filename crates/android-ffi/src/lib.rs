mod account;
mod input;
mod jni_bridge;
mod qr;
mod session;
mod types;

pub use account::{
    Java_com_remoters_android_nativebridge_NativeBridge_accountChangePassword,
    Java_com_remoters_android_nativebridge_NativeBridge_accountCreateDeviceShare,
    Java_com_remoters_android_nativebridge_NativeBridge_accountCreateGuestInvite,
    Java_com_remoters_android_nativebridge_NativeBridge_accountCreateRegistrationInvite,
    Java_com_remoters_android_nativebridge_NativeBridge_accountDeleteDevice,
    Java_com_remoters_android_nativebridge_NativeBridge_accountDisableTotp,
    Java_com_remoters_android_nativebridge_NativeBridge_accountEnableTotp,
    Java_com_remoters_android_nativebridge_NativeBridge_accountListAuditLogs,
    Java_com_remoters_android_nativebridge_NativeBridge_accountListDeviceShares,
    Java_com_remoters_android_nativebridge_NativeBridge_accountListDevices,
    Java_com_remoters_android_nativebridge_NativeBridge_accountListGuestInvites,
    Java_com_remoters_android_nativebridge_NativeBridge_accountListRegistrationInvites,
    Java_com_remoters_android_nativebridge_NativeBridge_accountListSessions,
    Java_com_remoters_android_nativebridge_NativeBridge_accountLogin,
    Java_com_remoters_android_nativebridge_NativeBridge_accountLoginWithTotp,
    Java_com_remoters_android_nativebridge_NativeBridge_accountLogout,
    Java_com_remoters_android_nativebridge_NativeBridge_accountMe,
    Java_com_remoters_android_nativebridge_NativeBridge_accountRegister,
    Java_com_remoters_android_nativebridge_NativeBridge_accountRegisterWithInvite,
    Java_com_remoters_android_nativebridge_NativeBridge_accountRevokeDeviceShare,
    Java_com_remoters_android_nativebridge_NativeBridge_accountRevokeGuestInvite,
    Java_com_remoters_android_nativebridge_NativeBridge_accountRevokeRegistrationInvite,
    Java_com_remoters_android_nativebridge_NativeBridge_accountRevokeSession,
    Java_com_remoters_android_nativebridge_NativeBridge_accountSendDeviceCommand,
    Java_com_remoters_android_nativebridge_NativeBridge_accountSendDeviceWol,
    Java_com_remoters_android_nativebridge_NativeBridge_accountSetupTotp,
    Java_com_remoters_android_nativebridge_NativeBridge_accountUpdateDevice,
    Java_com_remoters_android_nativebridge_NativeBridge_discoverNearby,
};
pub use input::{
    build_stream_preference, clamp_point, codec_label, codec_to_int, is_keyframe, map_bitrate_mbps,
    map_gamepad_input, map_key_input, map_pointer_button, map_scroll_input,
};
pub use qr::{
    Java_com_remoters_android_nativebridge_NativeBridge_decodePairingQrLuma,
    Java_com_remoters_android_nativebridge_NativeBridge_parsePairingUri,
};
pub use session::{
    Java_com_remoters_android_nativebridge_NativeBridge_sessionReleaseAll,
    Java_com_remoters_android_nativebridge_NativeBridge_sessionSendFileBatch,
    Java_com_remoters_android_nativebridge_NativeBridge_sessionSendGamepad,
    Java_com_remoters_android_nativebridge_NativeBridge_sessionSendKey,
    Java_com_remoters_android_nativebridge_NativeBridge_sessionSendPointerButton,
    Java_com_remoters_android_nativebridge_NativeBridge_sessionSendPointerMove,
    Java_com_remoters_android_nativebridge_NativeBridge_sessionSendScroll,
    Java_com_remoters_android_nativebridge_NativeBridge_sessionSetAudioMuted,
    Java_com_remoters_android_nativebridge_NativeBridge_sessionSetBitrate,
    Java_com_remoters_android_nativebridge_NativeBridge_sessionStart,
    Java_com_remoters_android_nativebridge_NativeBridge_sessionStartWithRelay,
    Java_com_remoters_android_nativebridge_NativeBridge_sessionStop,
    Java_com_remoters_android_nativebridge_NativeBridge_setFileStagingDir,
};

#[cfg(target_os = "android")]
static ANDROID_APP_CONTEXT: std::sync::OnceLock<jni::objects::GlobalRef> =
    std::sync::OnceLock::new();
#[cfg(target_os = "android")]
static ANDROID_JNI_INIT: std::sync::Once = std::sync::Once::new();

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_remoters_android_nativebridge_NativeBridge_initAndroidContext(
    env: jni::JNIEnv<'_>,
    _class: jni::objects::JClass<'_>,
    context: jni::objects::JObject<'_>,
) {
    #[cfg(target_os = "android")]
    {
        if context.is_null() {
            return;
        }
        ANDROID_JNI_INIT.call_once(|| {
            let Ok(vm) = env.get_java_vm() else {
                return;
            };
            let Ok(global_ctx) = env.new_global_ref(&context) else {
                return;
            };
            let ctx_ptr = global_ctx.as_raw().cast::<std::ffi::c_void>();
            let vm_ptr = vm.get_java_vm_pointer().cast::<std::ffi::c_void>();
            // Keep the GlobalRef alive for the lifetime of the process as required by
            // `iroh::dns::install_android_jni_context` / `ndk_context`.
            let _ = ANDROID_APP_CONTEXT.set(global_ctx);
            unsafe {
                remoters_core::network::nat_relay::install_android_jni_context(vm_ptr, ctx_ptr);
            }
        });
    }
    #[cfg(not(target_os = "android"))]
    let _ = (env, context);
}
