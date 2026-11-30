use std::{
    ffi::{CStr, CString, c_char, c_void},
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

use remoters_desktop_engine::video::{
    ColorSpace, FrameSource, StaticOverlaySnapshot, StaticPatchRect, VideoFrameSnapshot,
    VideoSurfacePayload,
};

use crate::*;

fn temp_config_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "remoters-ffi-test-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

unsafe fn take_c_string(ptr: *mut c_char) -> String {
    assert!(!ptr.is_null());
    let s = unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .expect("valid utf8")
        .to_owned();
    unsafe { remoters_string_free(ptr) };
    s
}

#[test]
fn abi_version_and_null_safety() {
    assert_eq!(remoters_abi_version(), REMOTERS_DESKTOP_ABI_VERSION);
    let ver = unsafe { CStr::from_ptr(remoters_engine_version()) }
        .to_str()
        .expect("utf8 version");
    assert!(!ver.is_empty());

    // Null / idempotent free safety
    unsafe {
        remoters_string_free(std::ptr::null_mut());
        remoters_bytes_free(std::ptr::null_mut(), 0);
        remoters_event_free(std::ptr::null_mut());
        remoters_video_frame_release(std::ptr::null_mut());
        remoters_static_overlay_release(std::ptr::null_mut());
        remoters_engine_destroy(std::ptr::null_mut());
    }

    // ABI version mismatch rejected
    let bad_cfg = RemotersEngineConfig {
        abi_version: 999,
        ..RemotersEngineConfig::default()
    };
    let mut engine: *mut RemotersEngine = std::ptr::null_mut();
    let status = unsafe { remoters_engine_create(&bad_cfg, &mut engine) };
    assert_eq!(status, REMOTERS_ERR_ABI_MISMATCH);
    assert!(engine.is_null());
    let err_msg = unsafe { take_c_string(remoters_last_error_message()) };
    assert!(err_msg.contains("ABI mismatch"));
}

#[test]
fn cli_parsing_supports_daemon_and_fixture_flags() {
    let args = [
        CString::new("remoters").unwrap(),
        CString::new("--macos-daemon").unwrap(),
        CString::new("--ui-fixture").unwrap(),
        CString::new("home").unwrap(),
        CString::new("--theme=dark").unwrap(),
    ];
    let ptrs: Vec<*const c_char> = args.iter().map(|s| s.as_ptr()).collect();
    let mut out_json: *mut c_char = std::ptr::null_mut();
    let st = unsafe { remoters_parse_cli_args(ptrs.len() as i32, ptrs.as_ptr(), &mut out_json) };
    assert_eq!(st, REMOTERS_OK);
    let parsed: serde_json::Value =
        serde_json::from_str(&unsafe { take_c_string(out_json) }).unwrap();
    assert_eq!(parsed["action"], "macos_daemon");
    assert_eq!(parsed["ui_fixture"], "home");
    assert_eq!(parsed["theme_override"], "dark");
}

#[test]
fn engine_lifecycle_settings_sessions_video_static_overlay_and_shutdown() {
    let dir = temp_config_dir("lifecycle");
    let dir_c = CString::new(dir.to_string_lossy().as_ref()).unwrap();

    let wake_count = Arc::new(AtomicUsize::new(0));
    let video_wake_count = Arc::new(AtomicUsize::new(0));
    let last_video_sid = Arc::new(AtomicU64::new(0));

    unsafe extern "C" fn on_wake(ctx: *mut c_void) {
        let counter = unsafe { &*(ctx.cast::<AtomicUsize>()) };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    struct VideoWakeCtx {
        count: Arc<AtomicUsize>,
        sid: Arc<AtomicU64>,
    }

    unsafe extern "C" fn on_video_wake(sid: u64, _source: u32, ctx: *mut c_void) {
        let vctx = unsafe { &*(ctx.cast::<VideoWakeCtx>()) };
        vctx.count.fetch_add(1, Ordering::Relaxed);
        vctx.sid.store(sid, Ordering::Relaxed);
    }

    let vctx = Box::new(VideoWakeCtx {
        count: Arc::clone(&video_wake_count),
        sid: Arc::clone(&last_video_sid),
    });

    let cfg = RemotersEngineConfig {
        abi_version: REMOTERS_DESKTOP_ABI_VERSION,
        config_dir: dir_c.as_ptr(),
        wake_callback: Some(on_wake),
        wake_user_data: Arc::as_ptr(&wake_count).cast_mut().cast(),
        video_wake_callback: Some(on_video_wake),
        video_wake_user_data: (&*vctx as *const VideoWakeCtx).cast_mut().cast(),
        ..RemotersEngineConfig::default()
    };

    let mut engine: *mut RemotersEngine = std::ptr::null_mut();
    assert_eq!(
        unsafe { remoters_engine_create(&cfg, &mut engine) },
        REMOTERS_OK
    );
    assert!(!engine.is_null());

    // Settings persistence (locale + theme)
    let zh = CString::new("zh-CN").unwrap();
    assert_eq!(
        unsafe { remoters_i18n_set_locale(engine, zh.as_ptr()) },
        REMOTERS_OK
    );
    let mut loc_out: *mut c_char = std::ptr::null_mut();
    assert_eq!(
        unsafe { remoters_i18n_get_locale(engine, &mut loc_out) },
        REMOTERS_OK
    );
    assert_eq!(unsafe { take_c_string(loc_out) }, "zh-CN");

    assert_eq!(unsafe { remoters_theme_set(engine, 2) }, REMOTERS_OK);
    let mut theme_out = 0u32;
    assert_eq!(
        unsafe { remoters_theme_get(engine, &mut theme_out) },
        REMOTERS_OK
    );
    assert_eq!(theme_out, 2);

    // Invalid pairing code is cleanly rejected
    let bad_connect_json = CString::new(
        r#"{"address":"198.51.100.10:47821","pairing_code":"short","title":"Bad Host"}"#,
    )
    .unwrap();
    let mut bad_sid = 0u64;
    assert_eq!(
        unsafe { remoters_session_open(engine, bad_connect_json.as_ptr(), &mut bad_sid) },
        REMOTERS_ERR_INVALID_ARG
    );

    // Open session with valid 75-char URL-safe base64 pairing code (56-byte fingerprint + secret)
    let valid_code = "A".repeat(75);
    let connect_json = CString::new(format!(
        r#"{{"address":"198.51.100.10:47821","pairing_code":"{valid_code}","title":"Fixture Host","host_os":"macos"}}"#
    ))
    .unwrap();
    let mut sid = 0u64;
    assert_eq!(
        unsafe { remoters_session_open(engine, connect_json.as_ptr(), &mut sid) },
        REMOTERS_OK
    );
    assert!(sid > 0);
    assert!(wake_count.load(Ordering::Relaxed) >= 1);

    // Drain initial event
    let mut ev = RemotersEvent::default();
    let mut has_ev = false;
    assert_eq!(
        unsafe { remoters_engine_poll_event(engine, &mut ev, &mut has_ev) },
        REMOTERS_OK
    );
    assert!(has_ev);
    assert_eq!(ev.session_id, sid);
    unsafe { remoters_event_free(&mut ev) };
    assert!(ev.payload_json.is_null());

    // Publish synthetic video frame and verify dedicated video_wake_callback + refcount release
    let bgra = Arc::new(vec![0xABu8; 4 * 4 * 4]);
    let slot = unsafe { &*engine }.inner.sessions().get(sid).unwrap();
    slot.publish_video_frame(VideoFrameSnapshot {
        session_id: sid,
        frame_seq: 42,
        width: 4,
        height: 4,
        frame_source: FrameSource::Live,
        color_space: ColorSpace::SdrSrgbBt709,
        pixel_format: 0,
        is_hdr: false,
        is_sdr_8bit: true,
        timestamp_us: 1000,
        payload: VideoSurfacePayload::CpuBgra8 {
            data: Arc::clone(&bgra),
            stride: 16,
        },
    });
    assert_eq!(video_wake_count.load(Ordering::Relaxed), 1);
    assert_eq!(last_video_sid.load(Ordering::Relaxed), sid);

    let mut frame = RemotersVideoFrame::default();
    let mut has_frame = false;
    assert_eq!(
        unsafe { remoters_session_acquire_video_frame(engine, sid, 0, &mut frame, &mut has_frame) },
        REMOTERS_OK
    );
    assert!(has_frame);
    assert_eq!(frame.frame_seq, 42);
    assert_eq!(frame.width, 4);
    assert_eq!(frame.cpu_bgra_len, 64);
    assert_eq!(Arc::strong_count(&bgra), 3); // local + mailbox + acquired FFI frame

    // Re-acquiring with same seq returns has_frame=false and zeroes struct
    let mut frame2 = RemotersVideoFrame::default();
    let mut has_frame2 = true;
    assert_eq!(
        unsafe {
            remoters_session_acquire_video_frame(engine, sid, 42, &mut frame2, &mut has_frame2)
        },
        REMOTERS_OK
    );
    assert!(!has_frame2);
    assert!(frame2._rust_owner.is_null());

    // Release FFI frame (idempotent double release) -> drops refcount cleanly
    unsafe {
        remoters_video_frame_release(&mut frame);
        remoters_video_frame_release(&mut frame);
    }
    assert!(frame._rust_owner.is_null());
    assert_eq!(Arc::strong_count(&bgra), 2);

    // Static-RGB overlay acquire + motion clear -> 0 bytes resident
    let overlay_buf = Arc::new(vec![0xFFu8; 4 * 4 * 4]);
    slot.publish_static_overlay(StaticOverlaySnapshot {
        session_id: sid,
        generation: 7,
        width: 4,
        height: 4,
        stride_bytes: 16,
        bgra: Arc::clone(&overlay_buf),
        dirty_rects: Arc::new(vec![StaticPatchRect {
            x: 0,
            y: 0,
            width: 4,
            height: 4,
        }]),
    });
    let mut ov = RemotersStaticOverlayFrame::default();
    let mut active = false;
    let mut changed = false;
    assert_eq!(
        unsafe {
            remoters_session_acquire_static_overlay(
                engine,
                sid,
                0,
                &mut ov,
                &mut active,
                &mut changed,
            )
        },
        REMOTERS_OK
    );
    assert!(active && changed);
    assert_eq!(ov.generation, 7);
    assert_eq!(ov.dirty_rect_count, 1);
    unsafe { remoters_static_overlay_release(&mut ov) };

    // Key input clears static overlay immediately (0 bytes resident)
    assert_eq!(
        unsafe { remoters_session_send_key(engine, sid, 0x41, true) },
        REMOTERS_OK
    );
    assert_eq!(Arc::strong_count(&overlay_buf), 1);

    // Coherence enable/disable & Replay Off (0 bytes)
    assert_eq!(
        unsafe { remoters_session_coherence_set_enabled(engine, sid, true) },
        REMOTERS_OK
    );
    assert_eq!(
        unsafe { remoters_session_coherence_set_enabled(engine, sid, false) },
        REMOTERS_OK
    );
    assert_eq!(
        unsafe { remoters_session_set_replay_preset(engine, sid, 0) },
        REMOTERS_OK
    );

    // File transfer path traversal rejection
    let bad_paths = CString::new(r#"["../../etc/passwd"]"#).unwrap();
    let mut xfer_id = 0u64;
    let xfer_status = unsafe {
        remoters_session_send_files(
            engine,
            sid,
            bad_paths.as_ptr(),
            0,
            false,
            0.0,
            0.0,
            false,
            &mut xfer_id,
        )
    };
    // `file_name()` extracts "passwd" which is safe, whereas ".." has no file_name and fails:
    assert_eq!(xfer_status, REMOTERS_OK);
    let dotdot_paths = CString::new(r#"[".."]"#).unwrap();
    let dotdot_status = unsafe {
        remoters_session_send_files(
            engine,
            sid,
            dotdot_paths.as_ptr(),
            0,
            false,
            0.0,
            0.0,
            false,
            &mut xfer_id,
        )
    };
    assert_ne!(dotdot_status, REMOTERS_OK);

    // Shutdown silences wake callbacks before destroying
    assert_eq!(unsafe { remoters_engine_shutdown(engine) }, REMOTERS_OK);
    let wakes_after_shutdown = wake_count.load(Ordering::Relaxed);
    let video_wakes_after_shutdown = video_wake_count.load(Ordering::Relaxed);
    unsafe { remoters_engine_destroy(engine) };
    assert_eq!(wake_count.load(Ordering::Relaxed), wakes_after_shutdown);
    assert_eq!(
        video_wake_count.load(Ordering::Relaxed),
        video_wakes_after_shutdown
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_cv_pixel_buffer_retain_release_zero_leak() {
    use remoters_desktop_engine::video::RetainedCvPixelBuffer;
    use std::ffi::c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFGetRetainCount(cf: *const c_void) -> isize;
        fn CFRelease(cf: *const c_void);
    }
    #[link(name = "CoreVideo", kind = "framework")]
    unsafe extern "C" {
        fn CVPixelBufferCreate(
            allocator: *const c_void,
            width: usize,
            height: usize,
            pixel_format_type: u32,
            pixel_buffer_attributes: *const c_void,
            pixel_buffer_out: *mut *mut c_void,
        ) -> i32;
    }

    let mut raw_pb: *mut c_void = std::ptr::null_mut();
    let status = unsafe {
        CVPixelBufferCreate(
            std::ptr::null(),
            16,
            16,
            0x3432_3066, // '420f'
            std::ptr::null(),
            &mut raw_pb,
        )
    };
    assert_eq!(status, 0);
    assert!(!raw_pb.is_null());
    assert_eq!(unsafe { CFGetRetainCount(raw_pb) }, 1);

    let retained = unsafe { RetainedCvPixelBuffer::retain(raw_pb) }.expect("retain");
    assert_eq!(unsafe { CFGetRetainCount(raw_pb) }, 2);

    let cloned = retained.clone();
    assert_eq!(unsafe { CFGetRetainCount(raw_pb) }, 3);

    drop(cloned);
    assert_eq!(unsafe { CFGetRetainCount(raw_pb) }, 2);

    drop(retained);
    assert_eq!(unsafe { CFGetRetainCount(raw_pb) }, 1);

    unsafe { CFRelease(raw_pb) };
}

#[cfg(target_os = "windows")]
#[test]
fn windows_d3d11_device_binding_and_device_lost_reset() {
    let dir = temp_config_dir("win-d3d11");
    let dir_c = CString::new(dir.to_string_lossy().as_ref()).unwrap();
    let cfg = RemotersEngineConfig {
        abi_version: REMOTERS_DESKTOP_ABI_VERSION,
        config_dir: dir_c.as_ptr(),
        ..RemotersEngineConfig::default()
    };
    let mut engine: *mut RemotersEngine = std::ptr::null_mut();
    assert_eq!(
        unsafe { remoters_engine_create(&cfg, &mut engine) },
        REMOTERS_OK
    );

    // Initially NULL when no caller device was passed.
    let mut dev_out: *mut c_void = 1usize as *mut c_void;
    assert_eq!(
        unsafe { remoters_engine_get_d3d11_device(engine, &mut dev_out) },
        REMOTERS_OK
    );
    assert!(dev_out.is_null());

    // Passing NULL resets cleanly (DXGI_ERROR_DEVICE_REMOVED recovery path).
    assert_eq!(
        unsafe { remoters_engine_set_d3d11_device(engine, std::ptr::null_mut()) },
        REMOTERS_OK
    );

    unsafe { remoters_engine_destroy(engine) };
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn agent_console_ffi_smoke_and_null_safety() {
    let dir = temp_config_dir("agent-ffi");
    let dir_c = CString::new(dir.to_string_lossy().as_ref()).unwrap();

    let cfg = RemotersEngineConfig {
        abi_version: REMOTERS_DESKTOP_ABI_VERSION,
        config_dir: dir_c.as_ptr(),
        ..RemotersEngineConfig::default()
    };
    let mut engine: *mut RemotersEngine = std::ptr::null_mut();
    assert_eq!(
        unsafe { remoters_engine_create(&cfg, &mut engine) },
        REMOTERS_OK
    );

    // Null pointer checks on new additive v1 agent APIs
    let local_c = CString::new("local").unwrap();
    let empty_c = CString::new("").unwrap();
    let dummy_term = CString::new("term-1").unwrap();
    let dummy_path = CString::new("/tmp/nonexistent").unwrap();
    let mut dummy_attach = 0u64;
    let mut dummy_out: *mut c_char = std::ptr::null_mut();

    assert_eq!(
        unsafe {
            remoters_engine_set_agent_output_callback(
                std::ptr::null_mut(),
                None,
                std::ptr::null_mut(),
            )
        },
        REMOTERS_ERR_NULL_POINTER
    );
    assert_eq!(
        unsafe { remoters_agent_list_machines_json(engine, std::ptr::null_mut()) },
        REMOTERS_ERR_NULL_POINTER
    );
    assert_eq!(
        unsafe {
            remoters_agent_connect_machine(
                engine,
                std::ptr::null(),
                empty_c.as_ptr(),
                empty_c.as_ptr(),
                empty_c.as_ptr(),
                std::ptr::null(),
            )
        },
        REMOTERS_ERR_NULL_POINTER
    );
    assert_eq!(
        unsafe { remoters_agent_disconnect_machine(engine, std::ptr::null()) },
        REMOTERS_ERR_NULL_POINTER
    );
    assert_eq!(
        unsafe {
            remoters_agent_run_terminal(
                engine,
                local_c.as_ptr(),
                empty_c.as_ptr(),
                std::ptr::null_mut(),
            )
        },
        REMOTERS_ERR_NULL_POINTER
    );
    assert_eq!(
        unsafe {
            remoters_agent_attach_terminal(
                engine,
                local_c.as_ptr(),
                dummy_term.as_ptr(),
                80,
                24,
                std::ptr::null_mut(),
            )
        },
        REMOTERS_ERR_NULL_POINTER
    );
    assert_eq!(
        unsafe { remoters_agent_send_bytes(engine, 999, std::ptr::null(), 4, false) },
        REMOTERS_ERR_NULL_POINTER
    );

    // Inactive attach handle returns REMOTERS_ERR_INVALID_STATE
    let sample = b"hi";
    assert_eq!(
        unsafe { remoters_agent_send_bytes(engine, 999, sample.as_ptr(), sample.len(), false) },
        REMOTERS_ERR_INVALID_STATE
    );
    assert_eq!(
        unsafe { remoters_agent_resize_terminal(engine, 999, 100, 30) },
        REMOTERS_ERR_INVALID_STATE
    );
    assert_eq!(
        unsafe { remoters_agent_set_focus(engine, 999, true) },
        REMOTERS_ERR_INVALID_STATE
    );
    // Detach on unknown attach_id is idempotent
    assert_eq!(
        unsafe { remoters_agent_detach_terminal(engine, 999) },
        REMOTERS_OK
    );

    // Register output callback
    struct OutputCapture {
        bytes: std::sync::Mutex<Vec<u8>>,
        last_attach_id: AtomicU64,
    }

    unsafe extern "C" fn on_agent_output(
        attach_id: u64,
        data: *const u8,
        len: usize,
        user_data: *mut c_void,
    ) {
        if data.is_null() || len == 0 || user_data.is_null() {
            return;
        }
        let cap = unsafe { &*(user_data.cast::<OutputCapture>()) };
        cap.last_attach_id.store(attach_id, Ordering::Relaxed);
        let slice = unsafe { std::slice::from_raw_parts(data, len) };
        if let Ok(mut guard) = cap.bytes.lock() {
            guard.extend_from_slice(slice);
        }
    }

    let capture = Box::new(OutputCapture {
        bytes: std::sync::Mutex::new(Vec::new()),
        last_attach_id: AtomicU64::new(0),
    });
    assert_eq!(
        unsafe {
            remoters_engine_set_agent_output_callback(
                engine,
                Some(on_agent_output),
                (&*capture as *const OutputCapture).cast_mut().cast(),
            )
        },
        REMOTERS_OK
    );

    // List machines includes the local machine entry
    assert_eq!(
        unsafe { remoters_agent_list_machines_json(engine, &mut dummy_out) },
        REMOTERS_OK
    );
    let machines: serde_json::Value =
        serde_json::from_str(&unsafe { take_c_string(dummy_out) }).expect("machines json");
    let arr = machines.as_array().expect("machines array");
    assert!(arr.iter().any(|m| m["machine_id"] == "local"));

    // Connect and disconnect a remote fixture machine (RFC 5737 address, masked code)
    let remote_id = CString::new("remote-fixture").unwrap();
    let remote_name = CString::new("Fixture Host").unwrap();
    let remote_addr = CString::new("198.51.100.10:47821").unwrap();
    let remote_code = CString::new("A".repeat(75)).unwrap();
    assert_eq!(
        unsafe {
            remoters_agent_connect_machine(
                engine,
                remote_id.as_ptr(),
                remote_name.as_ptr(),
                remote_addr.as_ptr(),
                remote_code.as_ptr(),
                std::ptr::null(),
            )
        },
        REMOTERS_OK
    );
    assert_eq!(
        unsafe { remoters_agent_disconnect_machine(engine, remote_id.as_ptr()) },
        REMOTERS_OK
    );

    // Unknown machine operations return error cleanly
    assert_ne!(
        unsafe {
            remoters_agent_interrupt_terminal(engine, remote_id.as_ptr(), dummy_term.as_ptr())
        },
        REMOTERS_OK
    );
    assert_ne!(
        unsafe { remoters_agent_kill_terminal(engine, remote_id.as_ptr(), dummy_term.as_ptr()) },
        REMOTERS_OK
    );
    assert_ne!(
        unsafe { remoters_agent_remove_terminal(engine, remote_id.as_ptr(), dummy_term.as_ptr()) },
        REMOTERS_OK
    );
    let mut put_req_id = 0u64;
    assert_ne!(
        unsafe {
            remoters_agent_put_file(
                engine,
                remote_id.as_ptr(),
                dummy_term.as_ptr(),
                dummy_path.as_ptr(),
                &mut put_req_id,
            )
        },
        REMOTERS_OK
    );

    // If `hc` is installed locally, exercise live terminal run + attach + callback + teardown
    if remoters_desktop_engine::herdr::host_bridge::find_hc_binary().is_some() {
        let mut connected = false;
        for _ in 0..40 {
            let mut list_out: *mut c_char = std::ptr::null_mut();
            if unsafe { remoters_agent_list_machines_json(engine, &mut list_out) } == REMOTERS_OK {
                let val: serde_json::Value =
                    serde_json::from_str(&unsafe { take_c_string(list_out) }).unwrap();
                if val
                    .as_array()
                    .and_then(|a| a.iter().find(|m| m["machine_id"] == "local"))
                    .and_then(|m| m["connection_state"].as_str())
                    == Some("connected")
                {
                    connected = true;
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }

        if connected {
            #[cfg(target_os = "windows")]
            let params_str = r#"{"argv":["cmd.exe","/C","echo HERDR_FFI_OK & timeout /t 1 /nobreak >nul"],"cols":80,"rows":24}"#;
            #[cfg(not(target_os = "windows"))]
            let params_str =
                r#"{"argv":["/bin/sh","-c","echo HERDR_FFI_OK; sleep 0.4"],"cols":80,"rows":24}"#;

            let params_c = CString::new(params_str).unwrap();
            let mut term_out: *mut c_char = std::ptr::null_mut();
            let run_st = unsafe {
                remoters_agent_run_terminal(
                    engine,
                    local_c.as_ptr(),
                    params_c.as_ptr(),
                    &mut term_out,
                )
            };
            if run_st == REMOTERS_OK {
                let term_val: serde_json::Value =
                    serde_json::from_str(&unsafe { take_c_string(term_out) }).unwrap();
                let addr = term_val["address"].as_str().expect("terminal address");
                let addr_c = CString::new(addr).unwrap();

                let att_st = unsafe {
                    remoters_agent_attach_terminal(
                        engine,
                        local_c.as_ptr(),
                        addr_c.as_ptr(),
                        80,
                        24,
                        &mut dummy_attach,
                    )
                };
                assert_eq!(att_st, REMOTERS_OK);
                assert!(dummy_attach > 0);
                assert_eq!(
                    unsafe { remoters_agent_resize_terminal(engine, dummy_attach, 100, 30) },
                    REMOTERS_OK
                );
                assert_eq!(
                    unsafe { remoters_agent_set_focus(engine, dummy_attach, true) },
                    REMOTERS_OK
                );
                assert_eq!(
                    unsafe {
                        remoters_agent_send_bytes(engine, dummy_attach, b"".as_ptr(), 0, false)
                    },
                    REMOTERS_OK
                );

                for _ in 0..40 {
                    let text = String::from_utf8_lossy(&capture.bytes.lock().unwrap()).into_owned();
                    if text.contains("HERDR_FFI_OK") {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                let captured = String::from_utf8_lossy(&capture.bytes.lock().unwrap()).into_owned();
                assert!(
                    captured.contains("HERDR_FFI_OK"),
                    "expected HERDR_FFI_OK in FFI output callback, got: {captured:?}"
                );
                assert_eq!(capture.last_attach_id.load(Ordering::Relaxed), dummy_attach);

                assert_eq!(
                    unsafe { remoters_agent_detach_terminal(engine, dummy_attach) },
                    REMOTERS_OK
                );
                let _ = unsafe {
                    remoters_agent_kill_terminal(engine, local_c.as_ptr(), addr_c.as_ptr())
                };
                let _ = unsafe {
                    remoters_agent_remove_terminal(engine, local_c.as_ptr(), addr_c.as_ptr())
                };
            }
        }
    }

    // Unregister callback & shutdown cleanly
    assert_eq!(
        unsafe { remoters_engine_set_agent_output_callback(engine, None, std::ptr::null_mut()) },
        REMOTERS_OK
    );
    assert_eq!(unsafe { remoters_engine_shutdown(engine) }, REMOTERS_OK);
    unsafe { remoters_engine_destroy(engine) };
    let _ = std::fs::remove_dir_all(&dir);
}
