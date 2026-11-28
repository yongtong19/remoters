//! Unit tests for VideoToolbox rate control, PTS clamping, encoding, and AV1 decode setup.

use std::{
    mem::{align_of, offset_of, size_of},
    sync::Arc,
};

use core_video::pixel_buffer::{
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use remoters_core::video::{AccessUnit, Codec, Format, ReceivedFrame, obu};
use screencapturekit::cv::CVPixelBuffer;

use super::{
    decoder::{
        DecodeSession, Decoder, SamplePool, create_arc_block_buffer, create_av1_format_description,
        create_pooled_block_buffer, supports_av1_hardware_decoder,
    },
    encoder::HardwareEncoder,
    ffi::{CMBlockBufferCopyDataBytes, CMBlockBufferCustomBlockSource, CMBlockBufferGetDataLength},
    rate_control::{DATA_RATE_LIMIT_WINDOW_SECS, PtsClamper, data_rate_limits},
};

#[test]
fn data_rate_limits_uses_tight_burst_window_and_scales_with_bitrate() {
    assert_eq!(
        data_rate_limits(5_000_000),
        (93_750, DATA_RATE_LIMIT_WINDOW_SECS)
    );
    assert_eq!(
        data_rate_limits(20_000_000),
        (375_000, DATA_RATE_LIMIT_WINDOW_SECS)
    );
    assert_eq!(
        data_rate_limits(35_000_000),
        (656_250, DATA_RATE_LIMIT_WINDOW_SECS)
    );
    assert_eq!(
        data_rate_limits(50_000_000),
        (937_500, DATA_RATE_LIMIT_WINDOW_SECS)
    );
    assert_eq!(
        data_rate_limits(150_000_000),
        (2_812_500, DATA_RATE_LIMIT_WINDOW_SECS)
    );

    let (min_bytes, window) = data_rate_limits(0);
    assert_eq!(min_bytes, 1);
    assert!((0.1..=0.25).contains(&window));
}

#[test]
fn pts_clamper_preserves_normal_cadence_and_bounds_static_gaps() {
    let mut clamper = PtsClamper::new(60);
    assert_eq!(clamper.max_step_ticks(), 3_000);

    // Initial frame and steady 60fps cadence pass through untouched.
    assert_eq!(clamper.next(0), 0);
    assert_eq!(clamper.next(1_500), 1_500);
    assert_eq!(clamper.next(3_000), 3_000);

    // A 10-second static screen pause (+900,000 ticks) clamps to 2 * frame_duration (+3,000).
    assert_eq!(clamper.next(903_000), 6_000);

    // The immediately following 60fps frame resumes exact 1x cadence (+1,500), not +3,000.
    assert_eq!(clamper.next(904_500), 7_500);

    // Duplicate or out-of-order raw timestamps still advance monotonically by 1 tick.
    assert_eq!(clamper.next(904_500), 7_501);
    assert_eq!(clamper.next(904_000), 7_502);

    // High-refresh 120fps stream bounds pauses and 200ms keepalives to 1,500 ticks (16.7ms).
    let mut fast = PtsClamper::new(120);
    assert_eq!(fast.max_step_ticks(), 1_500);
    assert_eq!(fast.next(10_000), 10_000);
    assert_eq!(fast.next(28_000), 11_500); // 200ms keepalive (+18,000 ticks)
    assert_eq!(fast.next(28_750), 12_250); // next 120fps frame (+750 ticks)
}

#[test]
fn hardware_encoder_applies_data_rate_limits_and_encodes_with_clamped_pts() {
    let surface = CVPixelBuffer::create(320, 180, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange)
        .expect("NV12 pixel buffer");

    for codec in [Codec::H264, Codec::Hevc] {
        let format = Format {
            codec,
            width: 320,
            height: 180,
            frames_per_second: 60,
            hdr: false,
        };
        let mut encoder = HardwareEncoder::new(format, 10_000_000)
            .expect("macOS VideoToolbox hardware encoder should initialize");
        assert!(
            !encoder.data_rate_limits_warned(),
            "VideoToolbox should accept DataRateLimits for {codec:?}"
        );

        let frame0 = encoder
            .encode(&surface, 0, true)
            .expect("encode initial keyframe")
            .expect("initial keyframe output");
        assert!(!frame0.is_empty());
        if codec == Codec::H264 {
            // Verify SPS profile_idc == 100 (High profile, upgraded from Baseline 66).
            let sps = remoters_core::video::nal_units(&frame0)
                .find(|nal| (nal[0] & 0x1f) == 7)
                .expect("H.264 keyframe should include SPS NAL");
            assert!(
                sps.len() >= 2 && sps[1] == 100,
                "expected H.264 High profile (profile_idc=100), got {:?}",
                sps.get(1)
            );
        }
        let _ = encoder.low_latency_rate_control();

        // Simulate a 5-second static screen jump in raw 90 kHz ticks.
        let frame1 = encoder
            .encode(&surface, 450_000, false)
            .expect("encode post-static frame")
            .expect("post-static frame output");
        assert!(!frame1.is_empty());

        encoder
            .set_bitrate(20_000_000)
            .expect("live bitrate + DataRateLimits update");
        assert!(
            !encoder.data_rate_limits_warned(),
            "VideoToolbox should accept live DataRateLimits update for {codec:?}"
        );

        let frame2 = encoder
            .encode(&surface, 451_500, false)
            .expect("encode after bitrate change")
            .expect("post-bitrate frame output");
        assert!(!frame2.is_empty());
    }
}

#[test]
fn av1_hardware_decode_probe_and_av1c_format_work() {
    let supported = supports_av1_hardware_decoder();
    let build_seq_obu = |high_bitdepth: bool| -> Vec<u8> {
        let mut bits: Vec<bool> = Vec::new();
        let push_bits = |bits: &mut Vec<bool>, val: u32, n: u8| {
            for shift in (0..n).rev() {
                bits.push(((val >> shift) & 1) != 0);
            }
        };
        push_bits(&mut bits, 0, 3); // seq_profile = 0 (Main)
        bits.push(false); // still_picture
        bits.push(false); // reduced_still_picture_header
        bits.push(false); // timing_info_present_flag
        bits.push(false); // initial_display_delay_present_flag
        push_bits(&mut bits, 0, 5); // operating_points_cnt_minus_1 = 0
        push_bits(&mut bits, 0, 12); // operating_point_idc[0]
        push_bits(&mut bits, 12, 5); // seq_level_idx[0] = 5.0
        bits.push(false); // seq_tier[0]
        push_bits(&mut bits, 10, 4); // frame_width_bits_minus_1 = 10 (11 bits)
        push_bits(&mut bits, 10, 4); // frame_height_bits_minus_1 = 10 (11 bits)
        push_bits(&mut bits, 1919, 11); // max_frame_width_minus_1
        push_bits(&mut bits, 1079, 11); // max_frame_height_minus_1
        bits.push(false); // frame_id_numbers_present_flag
        bits.push(true); // use_128x128_superblock
        bits.push(false); // enable_filter_intra
        bits.push(false); // enable_intra_edge_filter
        bits.push(false); // enable_interintra_compound
        bits.push(false); // enable_masked_compound
        bits.push(false); // enable_warped_motion
        bits.push(false); // enable_dual_filter
        bits.push(true); // enable_order_hint
        bits.push(false); // enable_jnt_comp
        bits.push(false); // enable_ref_frame_mvs
        bits.push(true); // seq_choose_screen_content_tools
        bits.push(true); // seq_choose_integer_mv
        push_bits(&mut bits, 6, 3); // order_hint_bits_minus_1
        bits.push(false); // enable_superres
        bits.push(true); // enable_cdef
        bits.push(true); // enable_restoration
        bits.push(high_bitdepth); // high_bitdepth (8-bit or 10-bit)
        bits.push(false); // mono_chrome = false
        bits.push(true); // color_description_present_flag
        if high_bitdepth {
            push_bits(&mut bits, 9, 8); // BT.2020 primaries
            push_bits(&mut bits, 16, 8); // SMPTE ST 2084 PQ
            push_bits(&mut bits, 9, 8); // BT.2020 NCL
        } else {
            push_bits(&mut bits, 1, 8); // BT.709
            push_bits(&mut bits, 1, 8);
            push_bits(&mut bits, 1, 8);
        }
        bits.push(false); // color_range (studio/limited)
        push_bits(&mut bits, 0, 2); // chroma_sample_position
        bits.push(false); // separate_uv_delta_q
        bits.push(false); // film_grain_params_present
        bits.push(true); // trailing_one_bit

        let mut payload = Vec::new();
        for chunk in bits.chunks(8) {
            let mut byte = 0u8;
            for (i, &bit) in chunk.iter().enumerate() {
                if bit {
                    byte |= 1 << (7 - i);
                }
            }
            payload.push(byte);
        }
        let mut obu = vec![0x0a, payload.len() as u8]; // OBU_SEQUENCE_HEADER (1) + obu_has_size_field (1)
        obu.extend_from_slice(&payload);
        obu
    };
    let av1c_sdr = obu::build_av1c(&build_seq_obu(false)).expect("valid 8-bit av1C");
    let av1c_hdr = obu::build_av1c(&build_seq_obu(true)).expect("valid 10-bit av1C");
    create_av1_format_description(&av1c_sdr, 1920, 1080, false).expect("SDR av01 format desc");
    create_av1_format_description(&av1c_hdr, 1920, 1080, true).expect("HDR av01 format desc");
    eprintln!(
        "supports_av1_hardware_decoder() = {supported}, av1C sdr={}B hdr={}B",
        av1c_sdr.len(),
        av1c_hdr.len()
    );
    if supported {
        DecodeSession::new_av1(&av1c_sdr, 1920, 1080, false)
            .expect("M3/M4 hardware AV1 SDR DecodeSession should open cleanly");
        DecodeSession::new_av1(&av1c_hdr, 1920, 1080, true)
            .expect("M3/M4 hardware AV1 HDR10 DecodeSession should open cleanly");
    }
}

#[test]
fn cm_block_buffer_custom_block_source_matches_coremedia_abi() {
    // CoreMedia wraps CMBlockBufferCustomBlockSource in `#pragma pack(push, 4)`.
    assert_eq!(size_of::<CMBlockBufferCustomBlockSource>(), 28);
    assert_eq!(align_of::<CMBlockBufferCustomBlockSource>(), 4);
    assert_eq!(offset_of!(CMBlockBufferCustomBlockSource, version), 0);
    assert_eq!(
        offset_of!(CMBlockBufferCustomBlockSource, allocate_block),
        4
    );
    assert_eq!(offset_of!(CMBlockBufferCustomBlockSource, free_block), 12);
    assert_eq!(offset_of!(CMBlockBufferCustomBlockSource, ref_con), 20);
}

#[test]
fn zero_copy_cm_block_buffer_preserves_bytes_and_releases_cleanly() {
    // 1. Arc<[u8]> zero-copy path (used by AV1): refcount increments while live and drops on release.
    let empty_arc: Arc<[u8]> = Arc::from(Vec::<u8>::new());
    assert!(create_arc_block_buffer(Arc::clone(&empty_arc)).is_err());
    assert_eq!(Arc::strong_count(&empty_arc), 1);

    for i in 0..200u8 {
        let payload: Arc<[u8]> = Arc::from(vec![i; 4096 + usize::from(i)]);
        assert_eq!(Arc::strong_count(&payload), 1);
        let (block, len) =
            create_arc_block_buffer(Arc::clone(&payload)).expect("zero-copy Arc CMBlockBuffer");
        assert_eq!(len, payload.len());
        assert_eq!(Arc::strong_count(&payload), 2);

        let mut roundtrip = vec![0u8; len];
        // SAFETY: `block` is a valid CMBlockBuffer of length `len`.
        unsafe {
            assert_eq!(CMBlockBufferGetDataLength(block.0), len);
            assert_eq!(
                CMBlockBufferCopyDataBytes(block.0, 0, len, roundtrip.as_mut_ptr()),
                0
            );
        }
        assert_eq!(roundtrip.as_slice(), &*payload);
        drop(block);
        assert_eq!(
            Arc::strong_count(&payload),
            1,
            "CoreMedia FreeBlock must release the Arc refcount on finalization"
        );
    }

    // 2. PooledBuffer zero-copy path (used by H.264/HEVC): buffer recycles back to SamplePool.
    let pool = Arc::new(SamplePool::default());
    let empty_buf = pool.take(64);
    assert!(create_pooled_block_buffer(empty_buf).is_err());
    assert_eq!(pool.len(), 1);

    let mut first_ptr = None;
    for i in 0..150u8 {
        let mut buf = pool.take(2048);
        buf.data.extend_from_slice(&[i ^ 0x5a; 2048]);
        let ptr = buf.data.as_ptr();
        if let Some(expected_ptr) = first_ptr {
            assert_eq!(
                ptr, expected_ptr,
                "PooledBuffer should reuse the exact backing allocation across frames"
            );
        } else {
            first_ptr = Some(ptr);
        }
        let (block, len) = create_pooled_block_buffer(buf).expect("zero-copy pooled CMBlockBuffer");
        assert_eq!(len, 2048);
        assert_eq!(pool.len(), 0);

        let mut roundtrip = vec![0u8; len];
        // SAFETY: `block` is a valid CMBlockBuffer of length `len`.
        unsafe {
            assert_eq!(CMBlockBufferGetDataLength(block.0), len);
            assert_eq!(
                CMBlockBufferCopyDataBytes(block.0, 0, len, roundtrip.as_mut_ptr()),
                0
            );
        }
        assert!(roundtrip.iter().all(|&b| b == (i ^ 0x5a)));
        drop(block);
        assert_eq!(
            pool.len(),
            1,
            "CoreMedia FreeBlock must recycle PooledBuffer back to SamplePool"
        );
    }

    // 3. Dropping SamplePool before an outstanding CMBlockBuffer must not crash or leak.
    let orphan_pool = Arc::new(SamplePool::default());
    let mut orphan_buf = orphan_pool.take(128);
    orphan_buf.data.extend_from_slice(&[0xab; 128]);
    let (orphan_block, _) =
        create_pooled_block_buffer(orphan_buf).expect("orphan zero-copy CMBlockBuffer");
    drop(orphan_pool);
    drop(orphan_block);
}

#[test]
fn hardware_decoder_decodes_h264_and_hevc_over_120_frames_with_zero_copy_and_async_pipeline() {
    let surface = CVPixelBuffer::create(320, 180, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange)
        .expect("NV12 pixel buffer");

    for codec in [Codec::H264, Codec::Hevc] {
        let format = Format {
            codec,
            width: 320,
            height: 180,
            frames_per_second: 60,
            hdr: false,
        };
        let mut encoder = HardwareEncoder::new(format, 8_000_000)
            .expect("macOS VideoToolbox hardware encoder should initialize");
        let mut encoded_frames = Vec::with_capacity(120);
        for index in 0..120u64 {
            let bytes = encoder
                .encode(&surface, index * 1_500, index % 30 == 0)
                .expect("encode frame")
                .expect("encoded output");
            encoded_frames.push(ReceivedFrame {
                codec,
                rtp_timestamp: index * 1_500,
                host_latency_us: 0,
                rfi_recovery: false,
                bytes: Arc::from(bytes),
            });
        }

        // 1. Synchronous-return `decode()` path (used by viewer.rs) across 120 frames.
        let mut decoder = Decoder::with_format(format);
        for (index, frame) in encoded_frames.iter().enumerate() {
            let decoded = decoder
                .decode(frame)
                .unwrap_or_else(|err| panic!("decode {codec:?} frame {index} failed: {err:#}"))
                .unwrap_or_else(|| panic!("{codec:?} frame {index} produced no VideoFrame"));
            assert_eq!(decoded.width, 320);
            assert_eq!(decoded.height, 180);
            assert!(
                [
                    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                ]
                .contains(&decoded.surface.pixel_format()),
                "unexpected decoded pixel format {:#x}",
                decoded.surface.pixel_format()
            );
        }
        assert!(
            decoder.pooled_sample_count() >= 1,
            "SamplePool should retain recycled AVCC/HVCC buffer(s) after 120 {codec:?} frames"
        );
        drop(decoder);

        // 2. Overlapped async pipelining (`submit_async` + `try_recv_decoded` + `flush`).
        let mut async_decoder = Decoder::with_format(format);
        let mut total_decoded = 0usize;
        for chunk in encoded_frames[..60].chunks(4) {
            for frame in chunk {
                async_decoder
                    .submit_async(frame)
                    .expect("submit_async should accept valid frame");
            }
            while let Some(decoded) = async_decoder
                .try_recv_decoded()
                .expect("try_recv_decoded should succeed")
            {
                assert_eq!(decoded.width, 320);
                assert_eq!(decoded.height, 180);
                total_decoded += 1;
            }
            for decoded in async_decoder.flush().expect("flush should drain in-flight") {
                assert_eq!(decoded.width, 320);
                assert_eq!(decoded.height, 180);
                total_decoded += 1;
            }
        }
        assert_eq!(
            total_decoded, 60,
            "async pipeline must emit every submitted {codec:?} frame without loss"
        );

        // 3. Session teardown immediately after submitting async frames (no explicit flush).
        for frame in &encoded_frames[..4] {
            async_decoder
                .submit_async(frame)
                .expect("submit_async before drop");
        }
        drop(async_decoder);
    }
}

#[test]
fn hardware_encoder_enforces_infinite_gop_forced_keyframes_and_live_bitrate_updates() {
    let surface = CVPixelBuffer::create(320, 180, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange)
        .expect("NV12 pixel buffer");

    for codec in [Codec::H264, Codec::Hevc] {
        let format = Format {
            codec,
            width: 320,
            height: 180,
            frames_per_second: 60,
            hdr: false,
        };
        let mut encoder = HardwareEncoder::new(format, 15_000_000)
            .expect("macOS VideoToolbox hardware encoder should initialize");

        // Frame 0 is always an initial random-access IDR even without force flag.
        let f0 = encoder
            .encode(&surface, 0, false)
            .expect("encode frame 0")
            .expect("frame 0 output");
        let u0 = AccessUnit::from_annex_b(codec, 0, f0.into()).expect("parse frame 0");
        assert!(u0.is_random_access(), "{codec:?} frame 0 must be IDR");

        // Infinite GOP: 90 consecutive frames without keyframe request must all be P-frames.
        for idx in 1..=90u64 {
            let bytes = encoder
                .encode(&surface, idx * 1_500, false)
                .expect("encode P-frame")
                .expect("P-frame output");
            let unit = AccessUnit::from_annex_b(codec, idx, bytes.into()).expect("parse P-frame");
            assert!(
                !unit.is_random_access(),
                "{codec:?} frame {idx} emitted unrequested IDR under infinite GOP"
            );
        }

        // Live bitrate updates (idempotent, step up, step down) must not cause DataRateLimits
        // warnings or unrequested IDR keyframe storms.
        encoder.set_bitrate(15_000_000).expect("idempotent bitrate");
        for (step, bps) in [(91u64, 30_000_000u32), (92u64, 8_000_000u32)] {
            encoder
                .set_bitrate(bps)
                .expect("live bitrate update should succeed");
            assert!(
                !encoder.data_rate_limits_warned(),
                "{codec:?} DataRateLimits should remain valid at {bps} bps"
            );
            let bytes = encoder
                .encode(&surface, step * 1_500, false)
                .expect("encode after bitrate update")
                .expect("post-bitrate frame output");
            let unit = AccessUnit::from_annex_b(codec, step, bytes.into())
                .expect("parse post-bitrate frame");
            assert!(
                !unit.is_random_access(),
                "{codec:?} live bitrate update to {bps} bps must not force IDR"
            );
        }

        // Explicit keyframe request emits IDR immediately, followed again by P-frames.
        let forced = encoder
            .encode(&surface, 93 * 1_500, true)
            .expect("encode forced keyframe")
            .expect("forced keyframe output");
        let forced_unit =
            AccessUnit::from_annex_b(codec, 93, forced.into()).expect("parse forced keyframe");
        assert!(
            forced_unit.is_random_access(),
            "{codec:?} explicit keyframe request must emit random-access IDR"
        );

        let after_forced = encoder
            .encode(&surface, 94 * 1_500, false)
            .expect("encode frame after forced IDR")
            .expect("post-IDR frame output");
        let after_unit =
            AccessUnit::from_annex_b(codec, 94, after_forced.into()).expect("parse post-IDR frame");
        assert!(
            !after_unit.is_random_access(),
            "{codec:?} frame after forced IDR should return to P-frame"
        );

        drop(encoder);
    }
}
