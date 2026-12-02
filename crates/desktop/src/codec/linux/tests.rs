//! Cross-platform and live-Linux unit tests for the Linux codec stack.

use std::{
    io::Cursor,
    time::{Duration, Instant},
};

use remoters_core::video::Codec;

use super::{
    EncoderArgsConfig, LinuxDecodeBackend, LinuxVideoBackend, build_decoder_args,
    build_decoder_args_for, build_encoder_args, build_encoder_args_with_input,
    ivf::{IvfReader, ivf_file_header, ivf_frame_header},
    low_latency_vbv_kbps,
    pipewire::LatestFrameSlot,
    resolve_backend_from_env, rgba_bytes_to_bgra, rgba_to_bgra,
};

#[test]
fn converts_rgba_pixels_to_bgra_for_gpui_render_image() {
    let mut pixels = vec![10, 20, 30, 255, 1, 2, 3, 128];
    rgba_to_bgra(&mut pixels);
    assert_eq!(pixels, vec![30, 20, 10, 255, 3, 2, 1, 128]);

    let copy = rgba_bytes_to_bgra(&[200, 100, 50, 255]);
    assert_eq!(copy, vec![50, 100, 200, 255]);
}

#[test]
fn low_latency_vbv_caps_burst_to_about_two_frames_with_safe_floor() {
    // 20 Mbps @ 60fps -> ~2 frames = 667k (vs old 40000k = 2 seconds!)
    assert_eq!(low_latency_vbv_kbps(20_000_000, 60), 667);
    // 35 Mbps @ 60fps -> 1167k
    assert_eq!(low_latency_vbv_kbps(35_000_000, 60), 1_167);
    // 70 Mbps @ 120fps -> 1167k
    assert_eq!(low_latency_vbv_kbps(70_000_000, 120), 1_167);
    // Low bitrate / high fps safely clamps to 250k floor
    assert_eq!(low_latency_vbv_kbps(5_000_000, 120), 250);
    assert_eq!(low_latency_vbv_kbps(500_000, 60), 250);
}

#[test]
fn resolves_linux_encoder_backend_overrides_and_fallbacks() {
    // Default auto prefers direct NVENC on SDR when available
    assert_eq!(
        resolve_backend_from_env(None, false, true, true),
        LinuxVideoBackend::NvencDirect
    );
    // Auto falls back to FFmpeg NVENC on HDR or when direct NVENC is unavailable
    assert_eq!(
        resolve_backend_from_env(None, true, true, true),
        LinuxVideoBackend::Nvenc
    );
    assert_eq!(
        resolve_backend_from_env(None, false, false, true),
        LinuxVideoBackend::Nvenc
    );
    assert_eq!(
        resolve_backend_from_env(None, false, false, false),
        LinuxVideoBackend::Software
    );
    // Explicit overrides
    assert_eq!(
        resolve_backend_from_env(Some("nvenc-direct"), false, true, true),
        LinuxVideoBackend::NvencDirect
    );
    assert_eq!(
        resolve_backend_from_env(Some("ffmpeg"), false, true, true),
        LinuxVideoBackend::Nvenc
    );
    assert_eq!(
        resolve_backend_from_env(Some("ffmpeg"), false, true, false),
        LinuxVideoBackend::Software
    );
    assert_eq!(
        resolve_backend_from_env(Some("vaapi"), false, true, true),
        LinuxVideoBackend::Vaapi
    );
    assert_eq!(
        resolve_backend_from_env(Some("software"), false, true, true),
        LinuxVideoBackend::Software
    );
}

#[test]
fn latest_frame_slot_drops_stale_frames_and_preserves_capture_time() {
    let slot = LatestFrameSlot::new();
    let t1 = Instant::now();
    let mut f1 = vec![1u8; 16];
    slot.publish_swap(&mut f1, 2, 2, t1);

    let t2 = Instant::now();
    let mut f2 = vec![2u8; 16];
    slot.publish_swap(&mut f2, 2, 2, t2);

    let mut last_seq = 0u64;
    let mut dst = Vec::new();
    let meta = slot
        .take_latest(&mut dst, &mut last_seq, Duration::from_millis(50))
        .expect("expected latest frame");
    assert_eq!(meta.seq, 2);
    assert_eq!(meta.width, 2);
    assert_eq!(meta.height, 2);
    assert_eq!(meta.captured_at, t2);
    assert_eq!(dst, vec![2u8; 16]);
    assert_eq!(last_seq, 2);

    // No newer frame published -> returns None on close.
    slot.close();
    assert!(
        slot.take_latest(&mut dst, &mut last_seq, Duration::from_millis(50))
            .is_none()
    );
}

#[test]
fn builds_ffmpeg_encoder_args_for_software_vaapi_av1_and_hdr() {
    let h264 = build_encoder_args(&EncoderArgsConfig {
        codec: Codec::H264,
        input_width: 1920,
        input_height: 1080,
        output_width: 1920,
        output_height: 1080,
        fps: 60,
        bitrate_bps: 20_000_000,
        hdr: false,
        backend: LinuxVideoBackend::Software,
        input_pix_fmt: "rgba",
    });
    assert!(h264.windows(2).any(|w| w == ["-c:v", "libx264"]));
    assert!(h264.windows(2).any(|w| w == ["-preset", "ultrafast"]));
    assert!(h264.windows(2).any(|w| w == ["-tune", "zerolatency"]));
    assert!(h264.windows(2).any(|w| w == ["-b:v", "20000k"]));
    assert!(h264.windows(2).any(|w| w == ["-maxrate", "20000k"]));
    assert!(h264.windows(2).any(|w| w == ["-bufsize", "667k"]));
    assert!(h264.windows(2).any(|w| w == ["-flush_packets", "1"]));
    assert!(h264.windows(2).any(|w| w == ["-f", "h264"]));
    assert!(!h264.iter().any(|arg| arg == "-vf"));
    assert!(!h264.iter().any(|arg| arg == "-intra-refresh"));

    let hevc_scaled = build_encoder_args(&EncoderArgsConfig {
        codec: Codec::Hevc,
        input_width: 5120,
        input_height: 2880,
        output_width: 3840,
        output_height: 2160,
        fps: 120,
        bitrate_bps: 80_000_000,
        hdr: false,
        backend: LinuxVideoBackend::Software,
        input_pix_fmt: "rgba",
    });
    assert!(hevc_scaled.windows(2).any(|w| w == ["-c:v", "libx265"]));
    assert!(
        hevc_scaled
            .windows(2)
            .any(|w| w == ["-vf", "scale=3840:2160"])
    );
    assert!(hevc_scaled.windows(2).any(|w| w == ["-r", "120"]));
    assert!(hevc_scaled.windows(2).any(|w| w == ["-b:v", "80000k"]));
    assert!(hevc_scaled.windows(2).any(|w| w == ["-bufsize", "1334k"]));
    assert!(hevc_scaled.windows(2).any(|w| w == ["-f", "hevc"]));

    let av1_sw_hdr = build_encoder_args(&EncoderArgsConfig {
        codec: Codec::Av1,
        input_width: 3840,
        input_height: 2160,
        output_width: 3840,
        output_height: 2160,
        fps: 60,
        bitrate_bps: 45_000_000,
        hdr: true,
        backend: LinuxVideoBackend::Software,
        input_pix_fmt: "rgba",
    });
    assert!(av1_sw_hdr.windows(2).any(|w| w == ["-c:v", "libsvtav1"]));
    assert!(
        av1_sw_hdr
            .windows(2)
            .any(|w| w == ["-pix_fmt", "yuv420p10le"])
    );
    assert!(
        av1_sw_hdr
            .windows(2)
            .any(|w| w == ["-color_primaries", "bt2020"])
    );
    assert!(
        av1_sw_hdr
            .windows(2)
            .any(|w| w == ["-color_trc", "smpte2084"])
    );
    assert!(
        av1_sw_hdr
            .windows(2)
            .any(|w| w == ["-colorspace", "bt2020nc"])
    );
    assert!(av1_sw_hdr.windows(2).any(|w| w == ["-f", "ivf"]));

    let vaapi_hdr = build_encoder_args(&EncoderArgsConfig {
        codec: Codec::Hevc,
        input_width: 2560,
        input_height: 1440,
        output_width: 2560,
        output_height: 1440,
        fps: 60,
        bitrate_bps: 35_000_000,
        hdr: true,
        backend: LinuxVideoBackend::Vaapi,
        input_pix_fmt: "rgba",
    });
    assert!(
        vaapi_hdr
            .windows(2)
            .any(|w| w == ["-vaapi_device", "/dev/dri/renderD128"])
    );
    assert!(vaapi_hdr.windows(2).any(|w| w == ["-c:v", "hevc_vaapi"]));
    assert!(vaapi_hdr.windows(2).any(|w| w == ["-profile:v", "main10"]));
    assert!(
        vaapi_hdr
            .windows(2)
            .any(|w| w == ["-vf", "format=p010le,hwupload"])
    );
    assert!(
        vaapi_hdr
            .windows(2)
            .any(|w| w == ["-bsf:v", "hevc_metadata=aud=insert"])
    );
    assert!(vaapi_hdr.windows(2).any(|w| w == ["-bufsize", "1167k"]));

    let av1_vaapi = build_encoder_args(&EncoderArgsConfig {
        codec: Codec::Av1,
        input_width: 1920,
        input_height: 1080,
        output_width: 1920,
        output_height: 1080,
        fps: 60,
        bitrate_bps: 20_000_000,
        hdr: false,
        backend: LinuxVideoBackend::Vaapi,
        input_pix_fmt: "rgba",
    });
    assert!(av1_vaapi.windows(2).any(|w| w == ["-c:v", "av1_vaapi"]));
    assert!(
        av1_vaapi
            .windows(2)
            .any(|w| w == ["-vf", "format=nv12,hwupload"])
    );
    assert!(av1_vaapi.windows(2).any(|w| w == ["-f", "ivf"]));

    let av1_nvenc_hdr = build_encoder_args(&EncoderArgsConfig {
        codec: Codec::Av1,
        input_width: 3840,
        input_height: 2160,
        output_width: 3840,
        output_height: 2160,
        fps: 120,
        bitrate_bps: 70_000_000,
        hdr: true,
        backend: LinuxVideoBackend::Nvenc,
        input_pix_fmt: "rgba",
    });
    assert!(av1_nvenc_hdr.windows(2).any(|w| w == ["-c:v", "av1_nvenc"]));
    assert!(
        av1_nvenc_hdr
            .windows(2)
            .any(|w| w == ["-pix_fmt", "p010le"])
    );
    assert!(av1_nvenc_hdr.windows(2).any(|w| w == ["-tune", "ull"]));
    assert!(av1_nvenc_hdr.windows(2).any(|w| w == ["-rc", "cbr"]));
    assert!(av1_nvenc_hdr.windows(2).any(|w| w == ["-bufsize", "1167k"]));
    assert!(av1_nvenc_hdr.windows(2).any(|w| w == ["-f", "ivf"]));
    assert!(!av1_nvenc_hdr.iter().any(|arg| arg == "-intra-refresh"));

    let hevc_nvenc_hdr = build_encoder_args(&EncoderArgsConfig {
        codec: Codec::Hevc,
        input_width: 2560,
        input_height: 1440,
        output_width: 2560,
        output_height: 1440,
        fps: 60,
        bitrate_bps: 35_000_000,
        hdr: true,
        backend: LinuxVideoBackend::Nvenc,
        input_pix_fmt: "rgba",
    });
    assert!(
        hevc_nvenc_hdr
            .windows(2)
            .any(|w| w == ["-c:v", "hevc_nvenc"])
    );
    assert!(
        hevc_nvenc_hdr
            .windows(2)
            .any(|w| w == ["-profile:v", "main10"])
    );
    assert!(hevc_nvenc_hdr.windows(2).any(|w| w == ["-aud", "1"]));
    assert!(
        hevc_nvenc_hdr
            .windows(2)
            .any(|w| w == ["-intra-refresh", "1"])
    );
    assert!(hevc_nvenc_hdr.windows(2).any(|w| w == ["-forced-idr", "1"]));
    assert!(hevc_nvenc_hdr.windows(2).any(|w| w == ["-rc", "cbr"]));
    assert!(
        hevc_nvenc_hdr
            .windows(2)
            .any(|w| w == ["-bufsize", "1167k"])
    );
    assert!(hevc_nvenc_hdr.windows(2).any(|w| w == ["-f", "hevc"]));

    let h264_nvenc = build_encoder_args(&EncoderArgsConfig {
        codec: Codec::H264,
        input_width: 1920,
        input_height: 1080,
        output_width: 1920,
        output_height: 1080,
        fps: 60,
        bitrate_bps: 20_000_000,
        hdr: false,
        backend: LinuxVideoBackend::Nvenc,
        input_pix_fmt: "bgr0",
    });
    assert!(h264_nvenc.windows(2).any(|w| w == ["-c:v", "h264_nvenc"]));
    assert!(h264_nvenc.windows(2).any(|w| w == ["-intra-refresh", "1"]));
    assert!(h264_nvenc.windows(2).any(|w| w == ["-forced-idr", "1"]));
    assert!(h264_nvenc.windows(2).any(|w| w == ["-bufsize", "667k"]));

    let hevc_nvenc_x11grab = build_encoder_args_with_input(
        &EncoderArgsConfig {
            codec: Codec::Hevc,
            input_width: 2560,
            input_height: 1440,
            output_width: 2560,
            output_height: 1440,
            fps: 60,
            bitrate_bps: 35_000_000,
            hdr: false,
            backend: LinuxVideoBackend::Nvenc,
            input_pix_fmt: "bgr0",
        },
        Some(":0+0,0"),
    );
    assert!(
        hevc_nvenc_x11grab
            .windows(2)
            .any(|w| w == ["-f", "x11grab"])
    );
    assert!(hevc_nvenc_x11grab.windows(2).any(|w| w == ["-i", ":0+0,0"]));
    assert!(
        hevc_nvenc_x11grab
            .windows(2)
            .any(|w| w == ["-pix_fmt", "bgr0"])
    );
    assert!(
        hevc_nvenc_x11grab
            .windows(2)
            .any(|w| w == ["-flush_packets", "1"])
    );

    let av1_cuvid = build_decoder_args_for(Codec::Av1, LinuxDecodeBackend::Cuvid);
    assert!(av1_cuvid.windows(2).any(|w| w == ["-c:v", "av1_cuvid"]));
    assert!(av1_cuvid.windows(2).any(|w| w == ["-f", "ivf"]));
}

#[test]
fn builds_ffmpeg_decoder_args_for_h264_hevc_and_av1() {
    let h264 = build_decoder_args(Codec::H264);
    assert!(h264.windows(2).any(|w| w == ["-flags", "low_delay"]));
    assert!(h264.windows(2).any(|w| w == ["-f", "h264"]));
    assert!(h264.windows(2).any(|w| w == ["-pix_fmt", "bgra"]));
    assert!(h264.windows(2).any(|w| w == ["-f", "rawvideo"]));

    let hevc = build_decoder_args(Codec::Hevc);
    assert!(hevc.windows(2).any(|w| w == ["-f", "hevc"]));
    assert!(hevc.windows(2).any(|w| w == ["-pix_fmt", "bgra"]));

    let av1 = build_decoder_args(Codec::Av1);
    assert!(av1.windows(2).any(|w| w == ["-f", "ivf"]));
    assert!(av1.windows(2).any(|w| w == ["-pix_fmt", "bgra"]));
}

#[test]
fn reads_av1_access_units_from_ivf_stream() {
    // OBU_SEQUENCE_HEADER (type 1, has_size=1, size=2) + OBU_FRAME (type 6, keyframe)
    let seq_obu = [0x0a, 0x02, 0x00, 0x00];
    let key_obu = [0x32, 0x02, 0x00, 0xaa];
    let key_au = [seq_obu.as_slice(), key_obu.as_slice()].concat();
    let delta_au = [0x32, 0x02, 0x20, 0x55];

    let mut stream = Vec::new();
    stream.extend_from_slice(&ivf_file_header(1920, 1080, 60));
    stream.extend_from_slice(&ivf_frame_header(key_au.len() as u32, 0));
    stream.extend_from_slice(&key_au);
    stream.extend_from_slice(&ivf_frame_header(delta_au.len() as u32, 1));
    stream.extend_from_slice(&delta_au);

    let mut reader = IvfReader::new(Cursor::new(stream));
    let u0 = reader.next_unit().unwrap().unwrap();
    assert_eq!(u0.sequence, 0);
    assert!(u0.is_random_access());
    assert_eq!(u0.bytes().as_ref(), key_au.as_slice());

    let u1 = reader.next_unit().unwrap().unwrap();
    assert_eq!(u1.sequence, 1);
    assert!(!u1.is_random_access());
    assert_eq!(u1.bytes().as_ref(), delta_au.as_slice());

    assert!(reader.next_unit().unwrap().is_none());
}

#[cfg(target_os = "linux")]
#[test]
fn linux_nvidia_hardware_codec_probes_report_cleanly() {
    let av1_enc = super::probe_av1_encoder();
    let hevc_enc = super::probe_hevc_encoder();
    let hdr_enc = super::probe_hdr_encoder();
    let av1_dec = super::probe_av1_decoder();
    let hevc_dec = super::probe_hevc_decoder();
    let direct_h264 = super::nvenc::probe_direct_nvenc(Codec::H264);
    let direct_hevc = super::nvenc::probe_direct_nvenc(Codec::Hevc);
    let direct_av1 = super::nvenc::probe_direct_nvenc(Codec::Av1);
    eprintln!(
        "Linux codec probe: av1_enc={av1_enc} hevc_enc={hevc_enc} hdr_enc={hdr_enc} \
         av1_dec={av1_dec} hevc_dec={hevc_dec} direct_nvenc=(h264={direct_h264}, hevc={direct_hevc}, av1={direct_av1})"
    );
    if super::ffmpeg_args::probe_cuvid_codec(Codec::Av1) {
        assert!(super::ffmpeg_args::probe_nvenc_codec(Codec::H264, false));
        assert!(super::ffmpeg_args::probe_nvenc_codec(Codec::Hevc, true));
        assert!(super::ffmpeg_args::probe_nvenc_codec(Codec::Av1, true));
        assert!(direct_h264 && direct_hevc && direct_av1);
        assert!(av1_enc && hevc_enc && hdr_enc && av1_dec && hevc_dec);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_direct_nvenc_encodes_live_frames_when_gpu_available() {
    use remoters_core::video::AccessUnit;

    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        if !super::nvenc::probe_direct_nvenc(codec) {
            continue;
        }
        let mut enc =
            super::nvenc::DirectNvencEncoder::new(codec, 640, 360, 60, 10_000_000, "bgr0")
                .expect("direct NVENC init should succeed");
        let frame = vec![0x40u8; 640 * 360 * 4];
        let au0 = enc
            .encode_frame(&frame, false)
            .expect("initial NVENC frame should encode");
        let parsed0 = AccessUnit::from_annex_b(codec, 0, au0.into())
            .expect("initial direct NVENC frame should parse as AccessUnit");
        assert!(parsed0.is_random_access(), "{codec:?} frame 0 must be IDR");

        let au1 = enc
            .encode_frame(&frame, false)
            .expect("delta NVENC frame should encode");
        let _parsed1 = AccessUnit::from_annex_b(codec, 1, au1.into())
            .expect("delta direct NVENC frame should parse as AccessUnit");

        enc.set_bitrate(20_000_000)
            .expect("live NVENC bitrate reconfigure should succeed");

        let au2 = enc
            .encode_frame(&frame, true)
            .expect("forced-IDR NVENC frame should encode");
        let parsed2 = AccessUnit::from_annex_b(codec, 2, au2.into())
            .expect("forced-IDR direct NVENC frame should parse as AccessUnit");
        assert!(
            parsed2.is_random_access(),
            "{codec:?} forced keyframe must be random-access"
        );

        if enc.supports_rfi() {
            let expected_window = if codec == Codec::Av1 { 5 } else { 11 };
            assert!(
                enc.rfi_usable_dpb_window() >= 1 && enc.rfi_usable_dpb_window() <= expected_window
            );
            let f3 = enc.encode_unit_frame(&frame, false, 3).expect("frame 3");
            assert!(!f3.rfi_recovery);
            let f4 = enc.encode_unit_frame(&frame, false, 4).expect("frame 4");
            assert!(!f4.rfi_recovery);
            assert_eq!(
                enc.invalidate_frames_after(2),
                super::nvenc_ffi::RfiOutcome::Invalidated { count: 2 }
            );
            let recovery = enc
                .encode_unit_frame(&frame, false, 5)
                .expect("RFI recovery frame");
            let parsed_recovery = AccessUnit::from_annex_b(codec, 5, recovery.bytes.into())
                .expect("RFI recovery unit should parse")
                .with_rfi_recovery(recovery.rfi_recovery);
            assert!(parsed_recovery.rfi_recovery);
            assert!(!parsed_recovery.is_random_access());
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_zero_copy_nvdec_decodes_and_renders_h264_hevc_and_av1_on_gpu() {
    use remoters_core::video::{Format, ReceivedFrame};

    use crate::platform::linux_video_layer::LinuxDecodePath;

    let Ok(gpu) = gpui::LinuxGpuDevice::new_headless() else {
        eprintln!("Skipping Linux zero-copy GPU test: headless Vulkan device unavailable");
        return;
    };
    if gpu.is_software_emulated() {
        eprintln!(
            "Skipping Linux zero-copy GPU test on software adapter '{}'",
            gpu.device_name()
        );
        return;
    }

    let make_bgr0_frame = |w: u32, h: u32, b: u8, g: u8, r: u8| -> Vec<u8> {
        let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
        for px in buf.chunks_exact_mut(4) {
            px[0] = b;
            px[1] = g;
            px[2] = r;
            px[3] = 255;
        }
        buf
    };

    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        if !super::nvenc::probe_direct_nvenc(codec)
            || !super::cuvid_decoder::probe_direct_cuvid(codec)
        {
            continue;
        }
        let mut enc =
            super::nvenc::DirectNvencEncoder::new(codec, 640, 360, 60, 10_000_000, "bgr0")
                .expect("direct NVENC init should succeed");
        let mut dec = super::Decoder::with_gpu_and_format(
            Some(gpu.clone()),
            Format {
                codec,
                width: 640,
                height: 360,
                frames_per_second: 60,
                hdr: false,
            },
        );

        // Vivid orange-gold BGR0 (B=40, G=180, R=220) exercises both Y and Cb/Cr planes.
        let src = make_bgr0_frame(640, 360, 40, 180, 220);
        let mut decoded_frame = None;
        for seq in 0..4u64 {
            let encoded = enc
                .encode_frame(&src, seq == 0)
                .expect("NVENC frame encode should succeed");
            let rf = ReceivedFrame {
                codec,
                hdr: false,
                rtp_timestamp: seq * 1500,
                host_latency_us: 0,
                rfi_recovery: false,
                bytes: encoded.into(),
            };
            if let Some(frame) = dec.decode(&rf).expect("zero-copy decode should succeed") {
                decoded_frame = Some(frame);
            }
        }
        let frame = decoded_frame.unwrap_or_else(|| {
            panic!("{codec:?} zero-copy NVDEC produced no output frame");
        });
        assert_eq!(dec.active_path(), LinuxDecodePath::ZeroCopyCuvid);
        assert_eq!((frame.width, frame.height), (640, 360));
        assert!(
            frame.surface.is_zero_copy(),
            "{codec:?} must use GPU surface"
        );
        assert!(
            frame.surface.as_bytes(0).is_none(),
            "{codec:?} zero-copy surface must never expose CPU pixel readback"
        );
        assert!(frame.surface.software_image().is_none());

        let gpu_surface = frame
            .surface
            .gpu_surface()
            .expect("expected gpui::LinuxSurface");
        let rendered = gpu
            .render_surface_offscreen_rgba(gpu_surface, 640, 360)
            .expect("Vulkan Blade fs_surface render should succeed");
        assert_eq!(rendered.len(), 640 * 360 * 4);
        let center = (180 * 640 + 320) * 4;
        let (r, g, b, a) = (
            rendered[center],
            rendered[center + 1],
            rendered[center + 2],
            rendered[center + 3],
        );
        eprintln!(
            "Zero-copy {codec:?} on '{}': rendered center RGBA=({r}, {g}, {b}, {a})",
            gpu.device_name()
        );
        assert!(
            r >= 175 && g >= 135 && b <= 90 && a == 255,
            "{codec:?} rendered color mismatch (expected ~220,180,40,255, got {r},{g},{b},{a})"
        );
    }

    // Verify dynamic resolution switch (640x360 -> 1280x720) and zero FD leaks across cycles.
    if super::nvenc::probe_direct_nvenc(Codec::H264)
        && super::cuvid_decoder::probe_direct_cuvid(Codec::H264)
    {
        let count_open_fds = || -> usize {
            std::fs::read_dir("/proc/self/fd")
                .map(|entries| entries.count())
                .unwrap_or(0)
        };

        let run_cycle = |gpu: &gpui::LinuxGpuDevice| {
            let mut dec = super::Decoder::with_gpu_and_format(
                Some(gpu.clone()),
                Format {
                    codec: Codec::H264,
                    width: 640,
                    height: 360,
                    frames_per_second: 60,
                    hdr: false,
                },
            );
            let mut enc_small =
                super::nvenc::DirectNvencEncoder::new(Codec::H264, 640, 360, 60, 8_000_000, "bgr0")
                    .expect("small NVENC init");
            let small_src = make_bgr0_frame(640, 360, 210, 80, 40);
            let mut small_out = None;
            for seq in 0..3u64 {
                let bytes = enc_small.encode_frame(&small_src, seq == 0).unwrap();
                if let Some(frame) = dec
                    .decode(&ReceivedFrame {
                        codec: Codec::H264,
                        hdr: false,
                        rtp_timestamp: seq * 1500,
                        host_latency_us: 0,
                        rfi_recovery: false,
                        bytes: bytes.into(),
                    })
                    .unwrap()
                {
                    small_out = Some(frame);
                }
            }
            let small = small_out.expect("expected 640x360 zero-copy frame");
            assert_eq!((small.width, small.height), (640, 360));
            assert!(small.surface.is_zero_copy());

            // Mid-stream resolution switch to 1280x720 on the same Decoder instance.
            dec.set_dimensions(1280, 720);
            let mut enc_hd = super::nvenc::DirectNvencEncoder::new(
                Codec::H264,
                1280,
                720,
                60,
                16_000_000,
                "bgr0",
            )
            .expect("HD NVENC init");
            let hd_src = make_bgr0_frame(1280, 720, 50, 210, 60);
            let mut hd_out = None;
            for seq in 3..6u64 {
                let bytes = enc_hd.encode_frame(&hd_src, seq == 3).unwrap();
                if let Some(frame) = dec
                    .decode(&ReceivedFrame {
                        codec: Codec::H264,
                        hdr: false,
                        rtp_timestamp: seq * 1500,
                        host_latency_us: 0,
                        rfi_recovery: false,
                        bytes: bytes.into(),
                    })
                    .unwrap()
                {
                    hd_out = Some(frame);
                }
            }
            let hd = hd_out.expect("expected 1280x720 zero-copy frame after resize");
            assert_eq!((hd.width, hd.height), (1280, 720));
            assert!(hd.surface.is_zero_copy());
            let rgba = gpu
                .render_surface_offscreen_rgba(hd.surface.gpu_surface().unwrap(), 1280, 720)
                .expect("offscreen render after resize");
            let center = (360 * 1280 + 640) * 4;
            assert!(
                rgba[center + 1] >= 165 && rgba[center] <= 105 && rgba[center + 2] <= 105,
                "resized green frame mismatch: got {:?}",
                &rgba[center..center + 4]
            );
        };

        // Warm-up cycle so one-time driver FDs are already open.
        run_cycle(&gpu);
        let fds_before = count_open_fds();
        for _ in 0..3 {
            run_cycle(&gpu);
        }
        let fds_after = count_open_fds();
        assert_eq!(
            fds_before, fds_after,
            "Vulkan/CUDA OPAQUE_FD leak detected across decode/resize cycles ({fds_before} -> {fds_after})"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_decoder_falls_back_to_ffmpeg_when_gpu_context_is_absent() {
    use remoters_core::video::{Format, ReceivedFrame};

    use crate::platform::linux_video_layer::LinuxDecodePath;

    if !super::nvenc::probe_direct_nvenc(Codec::H264) {
        return;
    }
    let mut enc =
        super::nvenc::DirectNvencEncoder::new(Codec::H264, 640, 360, 60, 8_000_000, "bgr0")
            .expect("NVENC init");
    let mut dec = super::Decoder::with_format(Format {
        codec: Codec::H264,
        width: 640,
        height: 360,
        frames_per_second: 60,
        hdr: false,
    });
    let src = vec![0x60u8; 640 * 360 * 4];
    let mut output = None;
    for seq in 0..24u64 {
        let bytes = enc.encode_frame(&src, seq == 0).unwrap();
        if let Some(frame) = dec
            .decode(&ReceivedFrame {
                codec: Codec::H264,
                hdr: false,
                rtp_timestamp: seq * 1500,
                host_latency_us: 0,
                rfi_recovery: false,
                bytes: bytes.into(),
            })
            .expect("ffmpeg fallback decode should succeed")
        {
            output = Some(frame);
            break;
        }
    }
    let frame = output.expect("expected ffmpeg fallback frame");
    assert_eq!(dec.active_path(), LinuxDecodePath::FfmpegFallback);
    assert!(!frame.surface.is_zero_copy());
    assert!(frame.surface.as_bytes(0).is_some());
}

#[cfg(target_os = "linux")]
#[test]
fn linux_vaapi_dmabuf_probe_and_graceful_skip() {
    let h264 = super::vaapi_decode::probe_vaapi_decode(Codec::H264);
    let hevc = super::vaapi_decode::probe_vaapi_decode(Codec::Hevc);
    let av1 = super::vaapi_decode::probe_vaapi_decode(Codec::Av1);
    eprintln!("Linux VA-API DMA-BUF probe: h264={h264} hevc={hevc} av1={av1}");
}
