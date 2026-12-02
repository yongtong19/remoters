use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Result;
use socket2::Socket;
use tokio::time::timeout;

#[cfg(unix)]
use super::aux_types::create_safe_destination;
use super::{
    aux_stream::{
        AUX_AUDIO, AUX_CLIPBOARD_LZ4, AUX_CLIPBOARD_LZ4_THRESHOLD_BYTES, AUX_FILE_BATCH,
        AUX_FILE_BATCH_LZ4, AUX_FILE_CHUNK_SIZE, AUX_MIC_AUDIO, AUX_MIC_STATE, AUX_STATIC_FRAME,
        AUX_UI_TREE, AdaptiveFileChunkEncoder, ClipboardWirePayload, EncodedFileChunk,
        FILE_CHUNK_FLAG_LZ4, encode_clipboard_text_wire, has_already_compressed_extension,
    },
    aux_types::{AudioSendQueue, FileBatchTracker, MicFrameQueue},
    protocol::{
        BITRATE_REQUEST, FecFeedbackReport, decode_bitrate_mbps, decode_fec_feedback,
        encode_bitrate_mbps, encode_fec_feedback, format_packet, parse_format,
    },
    transport::{
        DATAGRAM_SEND_BUFFER_SIZE, MAX_DATAGRAM_BACKLOG_LIMIT, MIN_DATAGRAM_BACKLOG_LIMIT,
        MinRttTracker, PacketPacer, bind_udp_socket, datagram_backlog_limit_bytes, write_control,
    },
    *,
};
use crate::{
    network::Pairing,
    session::{
        fec,
        udp_video::{LAN_LOSS_COOLDOWN, LanPathTracker},
    },
    video::{AccessUnit, Codec, Format},
};

#[test]
fn display_preference_validation_and_normalization() {
    assert!(DisplayPreference::new(1920, 1080, 60).is_ok());
    assert!(DisplayPreference::new(3840, 2160, 160).is_ok());
    assert!(DisplayPreference::new(2560, 1440, 240).is_ok());
    assert!(DisplayPreference::new(1920, 1080, 320).is_ok());
    assert!(DisplayPreference::new(1920, 1080, 360).is_ok());
    assert!(DisplayPreference::new(1921, 1080, 60).is_err());
    assert!(DisplayPreference::new(1920, 1080, 0).is_err());
    assert!(DisplayPreference::new(1920, 1080, 361).is_err());
    assert!(DisplayPreference::new(0, 0, 60).is_err());

    assert!(DisplayPreference::normalized(1, 1080, 60).is_err());
    let scaled_landscape = DisplayPreference::normalized(5120, 2880, 160).unwrap();
    assert_eq!(
        scaled_landscape,
        DisplayPreference {
            width: 3840,
            height: 2160,
            frames_per_second: 160,
        }
    );

    let clamped_high_fps = DisplayPreference::normalized(5120, 2880, 480).unwrap();
    assert_eq!(
        clamped_high_fps,
        DisplayPreference {
            width: 3840,
            height: 2160,
            frames_per_second: 360,
        }
    );

    let scaled_portrait = DisplayPreference::normalized(2400, 4800, 0).unwrap();
    assert_eq!(
        scaled_portrait,
        DisplayPreference {
            width: 1920,
            height: 3840,
            frames_per_second: 1,
        }
    );

    let odd = DisplayPreference::normalized(2559, 1439, 60).unwrap();
    assert_eq!(
        odd,
        DisplayPreference {
            width: 2558,
            height: 1438,
            frames_per_second: 60,
        }
    );
}

#[test]
fn display_preference_wire_round_trip() {
    let none_bytes = DisplayPreference::encode(None).unwrap();
    assert_eq!(none_bytes, [0; 6]);
    assert_eq!(DisplayPreference::decode(none_bytes).unwrap(), None);

    let pref = DisplayPreference::new(2560, 1600, 90).unwrap();
    let bytes = DisplayPreference::encode(Some(pref)).unwrap();
    assert_eq!(DisplayPreference::decode(bytes).unwrap(), Some(pref));

    // Partial zeros must fail validation rather than decoding as None.
    assert!(DisplayPreference::decode([0, 0, 4, 56, 0, 60]).is_err());
}

#[test]
fn sanitize_relative_path_validates_and_rejects_unsafe_paths() {
    assert_eq!(
        sanitize_relative_path("report.pdf").unwrap(),
        PathBuf::from("report.pdf")
    );
    assert_eq!(
        sanitize_relative_path("folder/sub\\clip.png").unwrap(),
        PathBuf::from("folder").join("sub").join("clip.png")
    );
    for bad in [
        "",
        "/etc/passwd",
        "\\Windows\\System32",
        "../secret",
        "a/../b",
        "./a",
        "C:\\Users\\a.txt",
        "a//b",
        "bad*name.txt",
        "bad\0.txt",
    ] {
        assert!(
            sanitize_relative_path(bad).is_err(),
            "expected err for {bad:?}"
        );
    }
}

#[test]
fn unique_destination_deduplicates_without_overwriting() {
    let base = std::env::temp_dir().join(format!(
        "remoters-unique-dest-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&base).unwrap();
    let rel = Path::new("note.txt");
    let first = unique_destination(&base, rel).unwrap();
    assert_eq!(first, base.join("note.txt"));
    std::fs::write(&first, b"1").unwrap();

    let second = unique_destination(&base, rel).unwrap();
    assert_eq!(second, base.join("note (1).txt"));
    std::fs::write(&second, b"2").unwrap();

    let third = unique_destination(&base, rel).unwrap();
    assert_eq!(third, base.join("note (2).txt"));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn cursor_shape_and_image_validation() {
    for byte in 0..=21u8 {
        let shape = CursorShape::from_byte(byte).unwrap();
        assert_eq!(u8::from(shape), byte);
    }
    assert!(CursorShape::from_byte(22).is_none());
    assert!(CursorShape::try_from(255).is_err());

    let standard = CursorUpdate::new(CursorShape::IBeam);
    assert_eq!(
        standard.encode().unwrap(),
        vec![CursorShape::IBeam as u8, 0]
    );

    assert!(CursorImage::new(0, 16, 0, 0, vec![]).is_err());
    assert!(CursorImage::new(16, 0, 0, 0, vec![]).is_err());
    assert!(CursorImage::new(129, 1, 0, 0, vec![0; 129 * 4]).is_err());
    assert!(CursorImage::new(1, 129, 0, 0, vec![0; 129 * 4]).is_err());
    assert!(CursorImage::new(4, 4, 0, 0, vec![0; 15]).is_err());

    let valid = CursorImage::new(128, 128, 64, 64, vec![0xff; 128 * 128 * 4]).unwrap();
    let encoded = CursorUpdate::with_custom(CursorShape::Crosshair, valid)
        .unwrap()
        .encode()
        .unwrap();
    assert_eq!(encoded[0], CursorShape::Crosshair as u8);
    assert_eq!(encoded[1], 1);
    assert_eq!(encoded.len(), 10 + 128 * 128 * 4);
}

#[test]
fn audio_frame_validation_and_wire_encoding() {
    let valid_stereo = AudioFrame::new(
        AUDIO_SAMPLE_RATE,
        AUDIO_CHANNELS,
        vec![i16::MIN, -1, 0, i16::MAX],
    )
    .unwrap();
    let encoded = valid_stereo.encode().unwrap();
    assert_eq!(&encoded[0..4], &48_000u32.to_be_bytes());
    assert_eq!(encoded[4], 2);
    assert_eq!(encoded[5], 0);
    assert_eq!(&encoded[6..8], &4u16.to_be_bytes());
    assert_eq!(&encoded[8..10], &i16::MIN.to_le_bytes());
    assert_eq!(&encoded[10..12], &(-1i16).to_le_bytes());
    assert_eq!(&encoded[12..14], &0i16.to_le_bytes());
    assert_eq!(&encoded[14..16], &i16::MAX.to_le_bytes());

    assert!(AudioFrame::new(8_000, 1, vec![42; 80]).is_ok());
    assert!(AudioFrame::new(96_000, 2, vec![1; MAX_AUDIO_SAMPLES]).is_ok());

    assert!(AudioFrame::new(7_999, 2, vec![0, 0]).is_err());
    assert!(AudioFrame::new(96_001, 2, vec![0, 0]).is_err());
    assert!(AudioFrame::new(48_000, 0, vec![0, 0]).is_err());
    assert!(AudioFrame::new(48_000, 3, vec![0, 0, 0]).is_err());
    assert!(AudioFrame::new(48_000, 2, vec![]).is_err());
    assert!(AudioFrame::new(48_000, 2, vec![1, 2, 3]).is_err());
    assert!(AudioFrame::new(48_000, 2, vec![0; MAX_AUDIO_SAMPLES + 2]).is_err());
}

#[test]
fn audio_send_queue_drops_oldest_when_full() {
    let queue = AudioSendQueue::new();
    for seq in 0..6i16 {
        queue
            .push(AudioFrame::new(AUDIO_SAMPLE_RATE, AUDIO_CHANNELS, vec![seq, -seq]).unwrap())
            .unwrap();
    }
    let mut drained = Vec::new();
    while let Some(frame) = queue.pop() {
        drained.push(frame.pcm[0]);
    }
    assert_eq!(drained, vec![2, 3, 4, 5]);

    queue.close();
    assert!(
        queue
            .push(AudioFrame::new(AUDIO_SAMPLE_RATE, AUDIO_CHANNELS, vec![9, 9]).unwrap())
            .is_err()
    );
}

#[tokio::test]
async fn host_rejects_incoming_aux_audio_stream_from_viewer() -> Result<()> {
    let format = Format {
        codec: Codec::H264,
        width: 1920,
        height: 1080,
        frames_per_second: 60,
        hdr: false,
    };
    let host = SessionHost::bind_dynamic("127.0.0.1:0".parse()?, false)?;
    let address = host.address()?;
    let ticket = Pairing::parse(&host.pairing_code())?;
    let (mut _sender, receiver) = tokio::try_join!(
        async {
            let pending = host.accept_pending().await?;
            pending.start(format).await
        },
        ViewerSession::connect(address, ticket)
    )?;

    let (mut send, mut recv) = receiver.connection.open_bi().await?;
    send.write_all(&[AUX_AUDIO]).await?;
    let encoded = AudioFrame::new(AUDIO_SAMPLE_RATE, AUDIO_CHANNELS, vec![10, -10])?.encode()?;
    send.write_all(&encoded).await?;
    send.finish()?;

    let mut ack = [0u8; 1];
    recv.read_exact(&mut ack).await?;
    assert_eq!(ack[0], 1);

    receiver.disconnect().await;
    Ok(())
}

#[test]
fn mic_frame_codec_validation_and_roundtrip() {
    let mono = MicFrame::new(
        7,
        140,
        MIC_SAMPLE_RATE,
        MIC_CHANNELS,
        vec![i16::MIN, -123, 0, 456, i16::MAX],
    )
    .unwrap();
    let encoded = mono.encode().unwrap();
    assert_eq!(encoded.len(), MIC_FRAME_HEADER_BYTES + 10);
    assert_eq!(&encoded[0..4], &7u32.to_be_bytes());
    assert_eq!(&encoded[4..8], &140u32.to_be_bytes());
    assert_eq!(&encoded[8..12], &48_000u32.to_be_bytes());
    assert_eq!(encoded[12], 1);
    assert_eq!(encoded[13], 0);
    assert_eq!(&encoded[14..16], &5u16.to_be_bytes());
    let decoded = MicFrame::decode(&encoded).unwrap();
    assert_eq!(decoded, mono);

    let stereo = MicFrame::new(99, 1_980, 48_000, 2, vec![100, -100, 200, -200]).unwrap();
    let decoded_stereo = MicFrame::decode(&stereo.encode().unwrap()).unwrap();
    assert_eq!(decoded_stereo, stereo);

    // Reject invalid params, truncated buffers, and trailing bytes.
    assert!(MicFrame::new(0, 0, 7_999, 1, vec![1]).is_err());
    assert!(MicFrame::new(0, 0, 48_000, 0, vec![1]).is_err());
    assert!(MicFrame::new(0, 0, 48_000, 3, vec![1, 2, 3]).is_err());
    assert!(MicFrame::new(0, 0, 48_000, 1, vec![]).is_err());
    assert!(MicFrame::new(0, 0, 48_000, 2, vec![1, 2, 3]).is_err());
    assert!(MicFrame::new(0, 0, 48_000, 1, vec![0; MAX_MIC_SAMPLES + 1]).is_err());
    assert!(MicFrame::decode(&encoded[..MIC_FRAME_HEADER_BYTES - 1]).is_err());
    assert!(MicFrame::decode(&encoded[..encoded.len() - 2]).is_err());
    let mut with_extra = encoded.clone();
    with_extra.push(0);
    assert!(MicFrame::decode(&with_extra).is_err());
}

#[test]
fn mic_jitter_queue_drops_oldest_and_tracks_drops() {
    let mut jitter = MicJitterQueue::new(3);
    for seq in 0..6u32 {
        let frame = MicFrame::new(
            seq,
            seq * 20,
            MIC_SAMPLE_RATE,
            MIC_CHANNELS,
            vec![seq as i16],
        )
        .unwrap();
        let dropped = jitter.push(frame).unwrap();
        assert_eq!(dropped, usize::from(seq >= 3));
    }
    assert_eq!(jitter.len(), 3);
    assert_eq!(jitter.dropped_frames(), 3);

    let mut seqs = Vec::new();
    while let Some(frame) = jitter.pop() {
        seqs.push(frame.sequence);
    }
    assert_eq!(seqs, vec![3, 4, 5]);
    assert!(jitter.is_empty());

    let async_queue = MicFrameQueue::new(2);
    for seq in 0..4u32 {
        async_queue
            .push(
                MicFrame::new(
                    seq,
                    seq * 20,
                    MIC_SAMPLE_RATE,
                    MIC_CHANNELS,
                    vec![seq as i16],
                )
                .unwrap(),
            )
            .unwrap();
    }
    assert_eq!(async_queue.dropped_frames(), 2);
    assert_eq!(async_queue.pop().unwrap().sequence, 2);
    async_queue.clear();
    assert!(async_queue.pop().is_none());
    async_queue.close();
    assert!(
        async_queue
            .push(MicFrame::new(10, 200, MIC_SAMPLE_RATE, MIC_CHANNELS, vec![1]).unwrap())
            .is_err()
    );
}

#[tokio::test]
async fn viewer_to_host_mic_audio_and_state_roundtrip() -> Result<()> {
    let format = Format {
        codec: Codec::H264,
        width: 1920,
        height: 1080,
        frames_per_second: 60,
        hdr: false,
    };
    let host = SessionHost::bind_dynamic("127.0.0.1:0".parse()?, false)?;
    let address = host.address()?;
    let ticket = Pairing::parse(&host.pairing_code())?;
    let (mut host_session, viewer) = tokio::try_join!(
        async {
            let pending = host.accept_pending().await?;
            pending.start(format).await
        },
        ViewerSession::connect(address, ticket)
    )?;

    let mut mic_rx = host_session
        .take_mic_receiver()
        .expect("interactive host should expose mic receiver");

    viewer.send_mic_state(true).await?;
    let state_on = timeout(Duration::from_secs(2), host_session.next_input()).await??;
    assert!(matches!(state_on, Some(HostInput::MicState(true))));

    let expected = MicFrame::new(
        1,
        20,
        MIC_SAMPLE_RATE,
        MIC_CHANNELS,
        vec![120, -240, 360, -480],
    )?;
    viewer.send_mic_audio(expected.clone())?;

    let received = timeout(Duration::from_secs(2), mic_rx.recv())
        .await?
        .expect("host should receive mic frame");
    assert_eq!(received, expected);

    viewer.send_mic_state(false).await?;
    let state_off = timeout(Duration::from_secs(2), host_session.next_input()).await??;
    assert!(matches!(state_off, Some(HostInput::MicState(false))));

    viewer.disconnect().await;
    // Host mic receiver terminates cleanly on viewer disconnect.
    let closed = timeout(Duration::from_secs(2), mic_rx.recv()).await?;
    assert!(closed.is_none());
    Ok(())
}

#[tokio::test]
async fn view_only_host_rejects_viewer_mic_audio_and_state() -> Result<()> {
    let format = Format {
        codec: Codec::H264,
        width: 1920,
        height: 1080,
        frames_per_second: 60,
        hdr: false,
    };
    let host = SessionHost::bind_dynamic("127.0.0.1:0".parse()?, true)?;
    let address = host.address()?;
    let ticket = Pairing::parse(&host.pairing_code())?;
    let (mut host_session, viewer) = tokio::try_join!(
        async {
            let pending = host.accept_pending().await?;
            pending.start(format).await
        },
        ViewerSession::connect(address, ticket)
    )?;

    assert!(!viewer.can_control());
    assert!(host_session.take_mic_receiver().is_none());
    let sample = MicFrame::new(0, 0, MIC_SAMPLE_RATE, MIC_CHANNELS, vec![10, -10])?;
    assert!(viewer.send_mic_audio(sample.clone()).is_err());
    assert!(viewer.send_mic_state(true).await.is_err());

    // Even if a peer injects raw AUX_MIC_AUDIO or AUX_MIC_STATE directly over QUIC,
    // the view-only host must reject both streams with NACK [1].
    let (mut send_audio, mut recv_audio) = viewer.connection.open_bi().await?;
    send_audio.write_all(&[AUX_MIC_AUDIO]).await?;
    send_audio.write_all(&sample.encode()?).await?;
    send_audio.finish()?;
    let mut ack = [0u8; 1];
    timeout(Duration::from_secs(2), recv_audio.read_exact(&mut ack)).await??;
    assert_eq!(ack[0], 1);

    let (mut send_state, mut recv_state) = viewer.connection.open_bi().await?;
    send_state.write_all(&[AUX_MIC_STATE, 1]).await?;
    send_state.finish()?;
    let mut state_ack = [0u8; 1];
    timeout(
        Duration::from_secs(2),
        recv_state.read_exact(&mut state_ack),
    )
    .await??;
    assert_eq!(state_ack[0], 1);

    viewer.disconnect().await;
    Ok(())
}

#[test]
fn codec_preference_and_stream_preference_validation_and_wire_round_trip() {
    assert_eq!(CodecPreference::default(), CodecPreference::Auto);
    for (byte, expected) in [
        (0u8, CodecPreference::Auto),
        (1u8, CodecPreference::H264),
        (2u8, CodecPreference::Hevc),
        (3u8, CodecPreference::Av1),
    ] {
        assert_eq!(CodecPreference::from_byte(byte), Some(expected));
        assert_eq!(CodecPreference::try_from(byte).unwrap(), expected);
        assert_eq!(u8::from(expected), byte);
    }
    assert!(CodecPreference::from_byte(4).is_none());
    assert!(CodecPreference::try_from(255).is_err());

    let default_pref = StreamPreference::default();
    assert_eq!(
        default_pref,
        StreamPreference {
            display: None,
            codec: CodecPreference::Auto,
            max_fps: None,
            target_bitrate_mbps: None,
            supported_codecs: 0,
            hdr: false,
            input_only: false,
        }
    );
    let default_bytes = default_pref.encode().unwrap();
    assert_eq!(default_bytes, [0; 13]);
    assert_eq!(
        StreamPreference::decode(default_bytes).unwrap(),
        default_pref
    );

    let disp = DisplayPreference::new(2560, 1440, 90).unwrap();
    let hevc =
        StreamPreference::new(Some(disp), CodecPreference::Hevc, Some(90), Some(80)).unwrap();
    let encoded = hevc.encode().unwrap();
    assert_eq!(encoded[6], 2);
    assert_eq!(u16::from_be_bytes([encoded[7], encoded[8]]), 90);
    assert_eq!(u16::from_be_bytes([encoded[9], encoded[10]]), 80);
    assert_eq!(encoded[11], 0);
    assert_eq!(encoded[12], 0);
    assert_eq!(StreamPreference::decode(encoded).unwrap(), hevc);

    let av1_hdr = StreamPreference::new(Some(disp), CodecPreference::Av1, Some(120), Some(100))
        .unwrap()
        .with_supported_codecs(CODEC_BIT_H264 | CODEC_BIT_HEVC | CODEC_BIT_AV1)
        .with_hdr(true);
    let av1_encoded = av1_hdr.encode().unwrap();
    assert_eq!(av1_encoded[6], 3);
    assert_eq!(av1_encoded[11], 7);
    assert_eq!(av1_encoded[12], 1);
    assert_eq!(StreamPreference::decode(av1_encoded).unwrap(), av1_hdr);

    let bounds_min = StreamPreference::new(None, CodecPreference::H264, Some(30), Some(5)).unwrap();
    assert_eq!(
        StreamPreference::decode(bounds_min.encode().unwrap()).unwrap(),
        bounds_min
    );
    let bounds_max =
        StreamPreference::new(None, CodecPreference::Auto, Some(360), Some(150)).unwrap();
    assert_eq!(
        StreamPreference::decode(bounds_max.encode().unwrap()).unwrap(),
        bounds_max
    );
    for high_fps in [160, 240, 320, 360] {
        let high_pref = StreamPreference::new(
            Some(DisplayPreference::new(1920, 1080, high_fps).unwrap()),
            CodecPreference::Hevc,
            Some(high_fps),
            Some(150),
        )
        .unwrap();
        assert_eq!(
            StreamPreference::decode(high_pref.encode().unwrap()).unwrap(),
            high_pref
        );
    }

    for invalid_fps in [0, 29, 361] {
        assert!(
            StreamPreference::new(None, CodecPreference::Auto, Some(invalid_fps), None).is_err()
        );
    }
    for invalid_bitrate in [0, 4, 151] {
        assert!(
            StreamPreference::new(None, CodecPreference::Auto, None, Some(invalid_bitrate))
                .is_err()
        );
    }
    assert!(
        StreamPreference {
            display: Some(DisplayPreference {
                width: 1921,
                height: 1080,
                frames_per_second: 60,
            }),
            codec: CodecPreference::Auto,
            max_fps: None,
            target_bitrate_mbps: None,
            supported_codecs: 0,
            hdr: false,
            input_only: false,
        }
        .validate()
        .is_err()
    );

    let input_only_pref = StreamPreference::input_only();
    let input_only_encoded = input_only_pref.encode().unwrap();
    assert_eq!(input_only_encoded[12], 0x02);
    assert_eq!(
        StreamPreference::decode(input_only_encoded).unwrap(),
        input_only_pref
    );
    let mut bad_flags = input_only_encoded;
    bad_flags[12] = 0x04;
    assert!(StreamPreference::decode(bad_flags).is_err());
    assert!(
        StreamPreference::default()
            .with_supported_codecs(8)
            .validate()
            .is_err()
    );

    // Invalid wire bytes must fail decode.
    let mut bad_codec = [0u8; 13];
    bad_codec[6] = 4;
    assert!(StreamPreference::decode(bad_codec).is_err());

    let mut bad_fps = [0u8; 13];
    bad_fps[7..9].copy_from_slice(&29u16.to_be_bytes());
    assert!(StreamPreference::decode(bad_fps).is_err());

    let mut bad_bitrate = [0u8; 13];
    bad_bitrate[9..11].copy_from_slice(&151u16.to_be_bytes());
    assert!(StreamPreference::decode(bad_bitrate).is_err());

    let mut bad_mask = [0u8; 13];
    bad_mask[11] = 0b1000;
    assert!(StreamPreference::decode(bad_mask).is_err());

    let mut bad_flags = [0u8; 13];
    bad_flags[12] = 0b100;
    assert!(StreamPreference::decode(bad_flags).is_err());
}

#[test]
fn negotiate_codec_enforces_av1_gt_hevc_gt_h264_priority() {
    let all = CODEC_BIT_H264 | CODEC_BIT_HEVC | CODEC_BIT_AV1;
    let hevc_h264 = CODEC_BIT_H264 | CODEC_BIT_HEVC;

    // Auto selects AV1 > HEVC > H264 over common capabilities.
    assert_eq!(negotiate_codec(CodecPreference::Auto, all, all), Codec::Av1);
    assert_eq!(
        negotiate_codec(CodecPreference::Auto, all, hevc_h264),
        Codec::Hevc
    );
    assert_eq!(
        negotiate_codec(CodecPreference::Auto, hevc_h264, all),
        Codec::Hevc
    );
    assert_eq!(
        negotiate_codec(CodecPreference::Auto, CODEC_BIT_H264, all),
        Codec::H264
    );

    // Legacy viewer mask 0 allows full host priority.
    assert_eq!(negotiate_codec(CodecPreference::Auto, 0, all), Codec::Av1);
    assert_eq!(
        negotiate_codec(CodecPreference::Auto, 0, hevc_h264),
        Codec::Hevc
    );
    assert_eq!(negotiate_codec(CodecPreference::Auto, 0, 0), Codec::H264);

    // Explicit preference honored if common, otherwise falls back by AV1 > HEVC > H264.
    assert_eq!(
        negotiate_codec(CodecPreference::Hevc, all, all),
        Codec::Hevc
    );
    assert_eq!(
        negotiate_codec(CodecPreference::H264, all, all),
        Codec::H264
    );
    assert_eq!(
        negotiate_codec(CodecPreference::Av1, all, hevc_h264),
        Codec::Hevc
    );
    assert_eq!(
        negotiate_codec(CodecPreference::Av1, all, CODEC_BIT_H264),
        Codec::H264
    );
    assert_eq!(
        negotiate_codec(CodecPreference::Hevc, CODEC_BIT_AV1, all),
        Codec::Av1
    );
}

#[test]
fn bitrate_mbps_validation() {
    assert_eq!(encode_bitrate_mbps(None).unwrap(), 0);
    assert_eq!(decode_bitrate_mbps(0).unwrap(), None);
    for mbps in [5, 25, 80, 150] {
        assert_eq!(encode_bitrate_mbps(Some(mbps)).unwrap(), mbps);
        assert_eq!(decode_bitrate_mbps(mbps).unwrap(), Some(mbps));
    }
    for bad in [0, 4, 151] {
        assert!(encode_bitrate_mbps(Some(bad)).is_err());
    }
    for bad in [1, 4, 151] {
        assert!(decode_bitrate_mbps(bad).is_err());
    }
}

#[test]
fn format_packet_round_trips_av1_and_hdr() {
    let fmt = Format {
        codec: Codec::Av1,
        width: 3840,
        height: 2160,
        frames_per_second: 120,
        hdr: true,
    };
    let packet = format_packet(fmt, true);
    let (parsed, can_control) = parse_format(packet).unwrap();
    assert_eq!(parsed, fmt);
    assert!(can_control);

    let input_only_pkt = super::protocol::format_packet_with_mode(fmt, true, true);
    let (parsed_io, can_control_io, input_only) =
        super::protocol::parse_format_with_mode(input_only_pkt).unwrap();
    assert_eq!(parsed_io, fmt);
    assert!(can_control_io);
    assert!(input_only);

    let mut bad_flags = packet;
    bad_flags[8] = 0b100;
    assert!(parse_format(bad_flags).is_err());
}

#[tokio::test]
async fn host_rejects_invalid_bitrate_control_wire_packet() -> Result<()> {
    let format = Format {
        codec: Codec::H264,
        width: 1920,
        height: 1080,
        frames_per_second: 60,
        hdr: false,
    };
    let host = SessionHost::bind_dynamic("127.0.0.1:0".parse()?, true)?;
    let address = host.address()?;
    let ticket = Pairing::parse(&host.pairing_code())?;
    let (mut sender, receiver) = tokio::try_join!(
        async {
            let pending = host.accept_pending().await?;
            pending.start(format).await
        },
        ViewerSession::connect(address, ticket)
    )?;

    let [hi, lo] = 4u16.to_be_bytes();
    write_control(&receiver.control, &[BITRATE_REQUEST, hi, lo]).await?;
    assert!(sender.next_input().await.is_err());
    receiver.disconnect().await;
    Ok(())
}

fn synthetic_h264_frame(keyframe: bool, total_len: usize, seed: u8) -> Vec<u8> {
    let prefix: &[u8] = if keyframe {
        &[
            0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 3,
        ]
    } else {
        &[0, 0, 0, 1, 0x41, 4]
    };
    let mut out = Vec::with_capacity(total_len.max(prefix.len()));
    out.extend_from_slice(prefix);
    while out.len() < total_len {
        // Avoid accidental 0x000001 start codes inside synthetic slice body.
        let b = (((out.len() as u32).wrapping_mul(31) + u32::from(seed) * 17) & 0x7f) as u8 | 0x80;
        out.push(b);
    }
    out
}

#[test]
fn bind_udp_socket_configures_buffers_and_binds_loopback() {
    let std_sock = bind_udp_socket("127.0.0.1:0".parse().unwrap()).unwrap();
    assert!(std_sock.local_addr().unwrap().port() != 0);
    let sock = Socket::from(std_sock);
    assert!(sock.send_buffer_size().unwrap() > 0);
    assert!(sock.recv_buffer_size().unwrap() > 0);
}

#[tokio::test]
async fn quic_delivers_normal_frames_over_fec_datagrams() -> Result<()> {
    timeout(Duration::from_secs(6), async {
        let format = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };
        let host = SessionHost::bind("127.0.0.1:0".parse()?, format, false)?;
        let address = host.address()?;
        let ticket = Pairing::parse(&host.pairing_code())?;
        let (mut sender, mut receiver) =
            tokio::try_join!(host.accept(), ViewerSession::connect(address, ticket))?;

        assert!(sender.video.connection.max_datagram_size().is_some());
        let dgrams_before =
            sender.video.connection.stats().frame_tx.datagram + sender.udp_video_packets_sent();

        let frames: Vec<(u64, u64, u32, Vec<u8>)> = vec![
            (0, 1_500, 1_100, synthetic_h264_frame(true, 42_000, 1)),
            (1, 3_000, 1_200, synthetic_h264_frame(false, 18_500, 2)),
            (2, 4_500, 1_300, synthetic_h264_frame(false, 9_123, 3)),
        ];
        for (seq, ts, lat, bytes) in &frames {
            let unit = AccessUnit::from_annex_b(Codec::H264, *seq, bytes.clone().into())?
                .with_rtp_timestamp(*ts)
                .with_host_latency_us(*lat);
            assert!(sender.send(&unit).await?);
            let got = receiver.recv().await?.expect("expected frame");
            assert_eq!(got.rtp_timestamp, *ts);
            assert_eq!(got.host_latency_us, *lat);
            assert_eq!(&*got.bytes, bytes.as_slice());
        }

        let dgrams_after =
            sender.video.connection.stats().frame_tx.datagram + sender.udp_video_packets_sent();
        assert!(
            dgrams_after > dgrams_before + 50,
            "expected multi-shard video frames to transmit over FEC datagrams (before={dgrams_before}, after={dgrams_after})"
        );

        receiver.disconnect().await;
        assert!(sender.next_input().await?.is_none());
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn quic_falls_back_to_uni_stream_for_oversized_frame() -> Result<()> {
    timeout(Duration::from_secs(6), async {
        let format = Format {
            codec: Codec::H264,
            width: 3840,
            height: 2160,
            frames_per_second: 60,
            hdr: false,
        };
        let host = SessionHost::bind("127.0.0.1:0".parse()?, format, false)?;
        let address = host.address()?;
        let ticket = Pairing::parse(&host.pairing_code())?;
        let (mut sender, mut receiver) =
            tokio::try_join!(host.accept(), ViewerSession::connect(address, ticket))?;

        // 900 KiB pathological frame exceeds MAX_FEC_BLOCKS (~750 KiB at 1200 B MTU) and
        // must fall back seamlessly to a unidirectional QUIC stream.
        let giant_idr = synthetic_h264_frame(true, 900 * 1024, 11);
        let unit0 = AccessUnit::from_annex_b(Codec::H264, 0, giant_idr.clone().into())?
            .with_rtp_timestamp(90_000)
            .with_host_latency_us(2_500);
        let dgrams_before =
            sender.video.connection.stats().frame_tx.datagram + sender.udp_video_packets_sent();
        assert!(sender.send(&unit0).await?);
        let got0 = receiver.recv().await?.expect("oversized keyframe");
        assert_eq!(got0.rtp_timestamp, 90_000);
        assert_eq!(got0.host_latency_us, 2_500);
        assert_eq!(&*got0.bytes, giant_idr.as_slice());
        assert_eq!(
            sender.video.connection.stats().frame_tx.datagram + sender.udp_video_packets_sent(),
            dgrams_before,
            "oversized frame should use uni-stream without sending video datagrams"
        );

        // Follow immediately with a normal delta frame over FEC datagrams to confirm
        // hybrid uni-stream + datagram continuity in the viewer reorderer.
        let delta = synthetic_h264_frame(false, 12_000, 12);
        let unit1 = AccessUnit::from_annex_b(Codec::H264, 1, delta.clone().into())?
            .with_rtp_timestamp(91_500)
            .with_host_latency_us(900);
        assert!(sender.send(&unit1).await?);
        let got1 = receiver.recv().await?.expect("delta frame after giant IDR");
        assert_eq!(got1.rtp_timestamp, 91_500);
        assert_eq!(&*got1.bytes, delta.as_slice());
        assert!(
            sender.video.connection.stats().frame_tx.datagram + sender.udp_video_packets_sent()
                > dgrams_before
        );

        receiver.disconnect().await;
        assert!(sender.next_input().await?.is_none());
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn quic_recovers_simulated_fec_shard_loss_in_0rtt_without_keyframe_request() -> Result<()> {
    timeout(Duration::from_secs(6), async {
        let format = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };
        let host = SessionHost::bind("127.0.0.1:0".parse()?, format, false)?;
        let address = host.address()?;
        let ticket = Pairing::parse(&host.pairing_code())?;
        let (mut sender, mut receiver) =
            tokio::try_join!(host.accept(), ViewerSession::connect(address, ticket))?;

        let max_dgram = sender
            .video
            .connection
            .max_datagram_size()
            .expect("datagrams enabled");

        // Frame 0 (keyframe, ~30 KiB): drop ALL m first data shards; RS recovers in 0-RTT!
        let frame0 = synthetic_h264_frame(true, 30_000, 21);
        let pkts0 = fec::encode_frame_datagrams(0, 10_000, 800, &frame0, max_dgram)?
            .expect("frame0 fits in FEC datagrams");
        let k0 = pkts0[0][25] as usize;
        let m0 = pkts0[0][26] as usize;
        assert!(k0 >= 20 && m0 >= 4);
        for pkt in pkts0.into_iter().skip(m0) {
            sender.video.connection.send_datagram(pkt)?;
        }
        let got0 = receiver.recv().await?.expect("recovered keyframe");
        assert_eq!(got0.rtp_timestamp, 10_000);
        assert_eq!(got0.host_latency_us, 800);
        assert_eq!(&*got0.bytes, frame0.as_slice());

        // Frame 1 (delta, ~30 KiB): drop m scattered data shards and reverse shard order.
        let frame1 = synthetic_h264_frame(false, 30_000, 22);
        let pkts1 = fec::encode_frame_datagrams(1, 11_500, 900, &frame1, max_dgram)?
            .expect("frame1 fits in FEC datagrams");
        let m1 = pkts1[0][26] as usize;
        let mut kept1: Vec<_> = pkts1
            .into_iter()
            .enumerate()
            .filter(|(idx, _)| !(*idx < m1 * 2 && idx % 2 == 0))
            .map(|(_, p)| p)
            .collect();
        kept1.reverse();
        for pkt in kept1 {
            sender.video.connection.send_datagram(pkt)?;
        }
        let got1 = receiver.recv().await?.expect("recovered delta frame");
        assert_eq!(got1.rtp_timestamp, 11_500);
        assert_eq!(got1.host_latency_us, 900);
        assert_eq!(&*got1.bytes, frame1.as_slice());

        // Neither recoverable loss should have triggered a KEYFRAME_REQUEST.
        assert!(
            timeout(Duration::from_millis(140), sender.next_input())
                .await
                .is_err(),
            "0-RTT RS FEC recovery must not trigger a keyframe request"
        );

        // Frame 2: drop m + 1 shards (genuinely unrecoverable) -> MUST trigger keyframe request
        // once the FEC reassembler expires the incomplete frame.
        let frame2 = synthetic_h264_frame(false, 20_000, 23);
        let pkts2 = fec::encode_frame_datagrams(2, 13_000, 950, &frame2, max_dgram)?
            .expect("frame2 fits in FEC datagrams");
        let k2 = pkts2[0][25] as usize;
        for pkt in pkts2.into_iter().take(k2 - 1) {
            sender.video.connection.send_datagram(pkt)?;
        }
        assert!(
            matches!(
                timeout(Duration::from_millis(400), sender.next_input()).await?,
                Ok(Some(HostInput::Keyframe))
            ),
            "unrecoverable FEC frame must trigger a keyframe request"
        );

        receiver.disconnect().await;
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn quic_host_supports_concurrent_viewers_with_per_viewer_control_override() -> Result<()> {
    timeout(Duration::from_secs(6), async {
        let format = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };
        let host = SessionHost::bind_dynamic("127.0.0.1:0".parse()?, false)?;
        let address = host.address()?;
        let ticket1 = Pairing::parse(&host.pairing_code())?;
        let ticket2 = Pairing::parse(&host.pairing_code())?;

        let (mut host1, mut viewer1) = tokio::try_join!(
            async {
                host.accept_pending()
                    .await?
                    .start_with_options(format, Some(false), None)
                    .await
            },
            ViewerSession::connect(address, ticket1)
        )?;
        assert!(viewer1.can_control());

        let (mut host2, mut viewer2) = tokio::try_join!(
            async {
                host.accept_pending()
                    .await?
                    .start_with_options(format, Some(true), None)
                    .await
            },
            ViewerSession::connect(address, ticket2)
        )?;
        assert!(!viewer2.can_control());

        let keyframe = synthetic_h264_frame(true, 16_000, 31);
        let unit = AccessUnit::from_annex_b(Codec::H264, 0, keyframe.clone().into())?
            .with_rtp_timestamp(90_000)
            .with_host_latency_us(500);
        assert!(host1.video.send(&unit).await?);
        assert!(host2.video.send(&unit).await?);

        let (got1, got2) = tokio::try_join!(viewer1.recv(), viewer2.recv())?;
        assert_eq!(&*got1.expect("viewer1 frame").bytes, keyframe.as_slice());
        assert_eq!(&*got2.expect("viewer2 frame").bytes, keyframe.as_slice());

        viewer1.disconnect().await;
        viewer2.disconnect().await;
        assert!(host1.next_input().await?.is_none());
        assert!(host2.next_input().await?.is_none());
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[test]
fn packet_pacer_paces_in_micro_bursts_at_target_gain() {
    let t0 = std::time::Instant::now();
    // 72.5 Mbps * 2.5 = 181.25 Mbps pacing rate -> ~13.6 KiB per 0.6 ms -> clamped to 12 KiB ceiling.
    let mut pacer = PacketPacer::new(72_500_000, t0);
    assert_eq!(pacer.pacing_rate_bps(), 181_250_000);
    let burst = pacer.burst_bytes();
    assert_eq!(burst, 12 * 1024);

    // 10 packets (12,000 B <= 12,288 B) fit inside the initial micro-burst with zero delay.
    let mut now = t0;
    for _ in 0..10 {
        assert_eq!(pacer.take_or_delay(1200, now), Duration::ZERO);
    }

    // Next packet triggers a ~0.53 ms delay to accumulate a fresh 12 KiB micro-burst.
    let delay = pacer.take_or_delay(1200, now);
    assert!(
        delay >= Duration::from_micros(450) && delay <= Duration::from_micros(700),
        "expected ~530 us micro-burst delay, got {delay:?}"
    );
    now += delay;
    pacer.consume_after_sleep(1200, now);
    // Remaining micro-burst tokens allow subsequent packets to ship immediately.
    assert_eq!(pacer.take_or_delay(1200, now), Duration::ZERO);

    // Lower bitrates clamp burst to the 6 KiB floor so small P-frames ship immediately.
    pacer.set_target_bitrate_bps(20_000_000, now);
    assert_eq!(pacer.pacing_rate_bps(), 50_000_000);
    assert_eq!(pacer.burst_bytes(), 6 * 1024);

    // Mid bitrates (40 Mbps -> 100 Mbps paced = 12.5 MB/s) produce a ~7,500 B 0.6 ms micro-burst.
    pacer.set_target_bitrate_bps(40_000_000, now);
    assert_eq!(pacer.pacing_rate_bps(), 100_000_000);
    assert!((7_499..=7_500).contains(&pacer.burst_bytes()));
}

#[test]
fn packet_pacer_credits_oversleeps_while_capping_idle_and_stall_bursts() {
    let t0 = std::time::Instant::now();
    // 4K60 default target bitrate (80 Mbps -> 200 Mbps paced = 25 MB/s, 12 KiB micro-burst).
    let mut pacer = PacketPacer::new(80_000_000, t0);
    let burst = pacer.burst_bytes();
    assert_eq!(burst, 12 * 1024);

    // Simulate sending a 385 KiB multi-block keyframe in 1200 B datagrams with 1 ms timer wakes
    // (Windows CREATE_WAITABLE_TIMER_HIGH_RESOLUTION) and 10 us per send.
    let total_bytes = 385 * 1024;
    let pkt_size = 1200;
    let sleep_step = Duration::from_millis(1);
    let send_step = Duration::from_micros(10);
    let mut now = t0;
    let mut sent = 0usize;
    while sent < total_bytes {
        let chunk = (total_bytes - sent).min(pkt_size);
        let delay = pacer.take_or_delay(chunk, now);
        if !delay.is_zero() {
            now += delay.max(sleep_step);
            pacer.consume_after_sleep(chunk, now);
        }
        now += send_step;
        sent += chunk;
    }
    let elapsed = now.duration_since(t0);
    assert!(
        elapsed < Duration::from_millis(35),
        "385 KiB keyframe should drain smoothly in < 35 ms (elapsed={elapsed:?})"
    );

    // After an idle gap, waking up remains strictly capped to the 12 KiB micro-burst.
    now += Duration::from_millis(100);
    let mut idle_burst_sent = 0usize;
    while pacer.take_or_delay(pkt_size, now).is_zero() {
        idle_burst_sent += pkt_size;
    }
    assert!(
        idle_burst_sent <= burst,
        "waking from idle must stay capped to 12 KiB micro-burst ({burst} B), sent {idle_burst_sent} B"
    );

    // A very long scheduler stall (500 ms) during pacing remains strictly bounded to 2x micro-burst (24 KiB).
    let delay = pacer.take_or_delay(pkt_size, now);
    assert!(!delay.is_zero());
    now += Duration::from_millis(500);
    pacer.consume_after_sleep(pkt_size, now);
    let mut stall_burst_sent = pkt_size;
    while pacer.take_or_delay(pkt_size, now).is_zero() {
        stall_burst_sent += pkt_size;
    }
    assert!(
        stall_burst_sent <= 24 * 1024,
        "post-stall catch-up burst must be bounded by 24 KiB, sent {stall_burst_sent} B"
    );
}

#[test]
fn packet_pacer_relaxes_gain_and_burst_in_lan_mode_and_gates_on_rtt_and_loss() {
    let t0 = std::time::Instant::now();
    let mut pacer = PacketPacer::new(80_000_000, t0);
    assert!(!pacer.is_lan_mode());
    assert_eq!(pacer.pacing_rate_bps(), 200_000_000);
    assert_eq!(pacer.burst_bytes(), 12 * 1024);

    // Enabling LAN mode relaxes gain to 5x (400 Mbps) and burst to 50,000 B (within 32–64 KiB).
    let mut now = t0 + Duration::from_millis(5);
    pacer.set_lan_mode(true, now);
    assert!(pacer.is_lan_mode());
    assert_eq!(pacer.pacing_rate_bps(), 400_000_000);
    let lan_burst = pacer.burst_bytes();
    assert!(
        (32 * 1024..=64 * 1024).contains(&lan_burst),
        "expected LAN burst in 32..=64 KiB, got {lan_burst}"
    );
    assert_eq!(lan_burst, 50_000);

    // Higher bitrate clamps LAN burst at 64 KiB; lower bitrate clamps at 32 KiB.
    pacer.set_target_bitrate_bps(120_000_000, now);
    assert_eq!(pacer.pacing_rate_bps(), 600_000_000);
    assert_eq!(pacer.burst_bytes(), 64 * 1024);

    pacer.set_target_bitrate_bps(30_000_000, now);
    assert_eq!(pacer.pacing_rate_bps(), 150_000_000);
    assert_eq!(pacer.burst_bytes(), 32 * 1024);

    // At 80 Mbps, a 48 KiB VBR drag P-frame drains with ZERO pacing sleep in LAN mode
    // (whereas WAN mode would stretch it across 4 separate micro-burst sleeps).
    pacer.set_target_bitrate_bps(80_000_000, now);
    now += Duration::from_millis(2);
    for _ in 0..40 {
        assert_eq!(pacer.take_or_delay(1200, now), Duration::ZERO);
    }

    // Disabling LAN mode restores conservative 2.5x / 12 KiB WAN pacing immediately.
    pacer.set_lan_mode(false, now);
    assert!(!pacer.is_lan_mode());
    assert_eq!(pacer.pacing_rate_bps(), 200_000_000);
    assert_eq!(pacer.burst_bytes(), 12 * 1024);

    // Verify LanPathTracker requires min_rtt < 2ms && loss == 0 (and cools down on loss).
    let mut tracker = LanPathTracker::default();
    let mut t = t0;
    assert!(!tracker.observe(None, Some(0), 0, 0, false, t));
    assert!(!tracker.observe(Some(Duration::from_millis(2)), Some(0), 0, 0, false, t));
    assert!(!tracker.observe(Some(Duration::from_millis(5)), Some(0), 0, 0, false, t));
    assert!(tracker.observe(Some(Duration::from_micros(600)), Some(0), 0, 0, false, t));

    // Any QUIC loss, FEC erasure/recovery, or delay congestion drops LAN mode immediately.
    t += Duration::from_millis(10);
    assert!(!tracker.observe(Some(Duration::from_micros(600)), Some(1), 0, 0, false, t));
    t += Duration::from_secs(1);
    assert!(!tracker.observe(Some(Duration::from_micros(600)), Some(1), 0, 0, false, t));

    // Recovers after LAN_LOSS_COOLDOWN with zero new loss.
    t += LAN_LOSS_COOLDOWN;
    assert!(tracker.observe(Some(Duration::from_micros(600)), Some(1), 0, 0, false, t));

    // FEC erasure or delay congestion also drops LAN mode immediately.
    t += Duration::from_millis(10);
    assert!(!tracker.observe(Some(Duration::from_micros(600)), Some(1), 1, 0, false, t));
    t += LAN_LOSS_COOLDOWN;
    assert!(tracker.observe(Some(Duration::from_micros(600)), Some(1), 1, 0, false, t));
    t += Duration::from_millis(10);
    assert!(!tracker.observe(Some(Duration::from_micros(600)), Some(1), 1, 0, true, t));
}

#[test]
fn min_rtt_tracker_backlog_limit_and_fec_feedback_wire_round_trip() {
    let tracker = MinRttTracker::default();
    assert_eq!(tracker.get(), None);
    tracker.observe(Duration::ZERO);
    assert_eq!(tracker.get(), None);
    tracker.observe(Duration::from_millis(12));
    tracker.observe(Duration::from_millis(5));
    tracker.observe(Duration::from_millis(9));
    assert_eq!(tracker.get(), Some(Duration::from_millis(5)));

    assert_eq!(
        datagram_backlog_limit_bytes(10_000_000, 60),
        MIN_DATAGRAM_BACKLOG_LIMIT
    );
    // 4K 120 Hz at 72.5 Mbps (2 * 75.5 KiB = 151 KiB) stays at 256 KiB floor so
    // normal frames and keyframes never self-drop mid-flush.
    assert_eq!(
        datagram_backlog_limit_bytes(72_500_000, 120),
        MIN_DATAGRAM_BACKLOG_LIMIT
    );
    assert_eq!(
        datagram_backlog_limit_bytes(150_000_000, 60),
        MAX_DATAGRAM_BACKLOG_LIMIT
    );
    // 80 Mbps at 60 fps -> 2 * 166,666 = 333,332 B (between 256 KiB and 384 KiB).
    let mid = datagram_backlog_limit_bytes(80_000_000, 60);
    assert_eq!(mid, 333_332);
    assert!(mid > MIN_DATAGRAM_BACKLOG_LIMIT && mid < MAX_DATAGRAM_BACKLOG_LIMIT);

    let report = FecFeedbackReport {
        recovered_frames: 3,
        erased_frames: 1,
        recovered_shards: 14,
        total_data_shards: 220,
    };
    let encoded = encode_fec_feedback(report);
    assert_eq!(decode_fec_feedback(&encoded[1..]).unwrap(), report);
    assert!(decode_fec_feedback(&encoded[1..5]).is_err());
}

#[test]
fn default_target_bitrate_scales_for_high_refresh_while_preserving_existing_tiers() {
    let fmt = |w, h, fps| Format {
        codec: Codec::Hevc,
        width: w,
        height: h,
        frames_per_second: fps,
        hdr: false,
    };
    assert_eq!(
        super::transport::default_target_bitrate_bps(fmt(1920, 1080, 60)),
        30_000_000
    );
    assert_eq!(
        super::transport::default_target_bitrate_bps(fmt(2560, 1440, 60)),
        50_000_000
    );
    assert_eq!(
        super::transport::default_target_bitrate_bps(fmt(3840, 2160, 60)),
        80_000_000
    );
    assert_eq!(
        super::transport::default_target_bitrate_bps(fmt(3840, 2160, 120)),
        120_000_000
    );
    assert_eq!(
        super::transport::default_target_bitrate_bps(fmt(1920, 1080, 320)),
        120_000_000
    );
    assert_eq!(
        super::transport::default_target_bitrate_bps(fmt(2560, 1440, 240)),
        120_000_000
    );
    assert_eq!(
        super::transport::default_target_bitrate_bps(fmt(3840, 2160, 160)),
        160_000_000
    );
    assert_eq!(
        super::transport::default_target_bitrate_bps(fmt(3840, 2160, 240)),
        200_000_000
    );
}

#[tokio::test]
async fn quic_delivers_large_keyframe_over_multiblock_fec_datagrams() -> Result<()> {
    timeout(Duration::from_secs(6), async {
        let format = Format {
            codec: Codec::H264,
            width: 3840,
            height: 2160,
            frames_per_second: 60,
            hdr: false,
        };
        let host = SessionHost::bind("127.0.0.1:0".parse()?, format, false)?;
        let address = host.address()?;
        let ticket = Pairing::parse(&host.pairing_code())?;
        let (mut sender, mut receiver) =
            tokio::try_join!(host.accept(), ViewerSession::connect(address, ticket))?;

        // 350 KiB 4K keyframe previously fell back to a HoL-blocking uni stream; with
        // multi-block FEC it stays entirely on paced QUIC datagrams.
        let large_idr = synthetic_h264_frame(true, 350 * 1024, 41);
        let unit = AccessUnit::from_annex_b(Codec::H264, 0, large_idr.clone().into())?
            .with_rtp_timestamp(90_000)
            .with_host_latency_us(1_800);
        let dgrams_before =
            sender.video.connection.stats().frame_tx.datagram + sender.udp_video_packets_sent();
        assert!(
            timeout(Duration::from_secs(2), sender.send(&unit))
                .await
                .expect("send timed out")?
        );

        let got = timeout(Duration::from_secs(2), receiver.recv())
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "recv timed out: tx_dgrams={}, rx_dgrams={}, lost={}, fec_erased={}, fec_recovered={}, dropped={}",
                    (sender.video.connection.stats().frame_tx.datagram + sender.udp_video_packets_sent())
                        .saturating_sub(dgrams_before),
                    receiver.connection.stats().frame_rx.datagram + receiver.udp_video_packets_received(),
                    sender.video.connection.stats().path.lost_packets,
                    receiver.fec_erased_frames(),
                    receiver.fec_recovered_frames(),
                    sender.dropped_frames(),
                )
            })?
            .expect("multi-block FEC keyframe");
        assert_eq!(got.rtp_timestamp, 90_000);
        assert_eq!(got.host_latency_us, 1_800);
        assert_eq!(&*got.bytes, large_idr.as_slice());

        let dgrams_after =
            sender.video.connection.stats().frame_tx.datagram + sender.udp_video_packets_sent();
        assert!(
            dgrams_after >= dgrams_before + 300,
            "350 KiB keyframe should transmit via multi-block FEC datagrams (delta={})",
            dgrams_after.saturating_sub(dgrams_before)
        );
        assert!(sender.min_rtt().is_some());
        assert!(sender.datagram_backlog_bytes() <= DATAGRAM_SEND_BUFFER_SIZE);
        assert!(sender.congestion_window_bytes() > 0);
        assert_eq!(sender.dropped_frames(), 0);

        receiver.disconnect().await;
        assert!(sender.next_input().await?.is_none());
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn quic_fec_feedback_updates_host_telemetry_and_adaptive_ratio() -> Result<()> {
    timeout(Duration::from_secs(6), async {
        let format = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };
        let host = SessionHost::bind("127.0.0.1:0".parse()?, format, false)?;
        let address = host.address()?;
        let ticket = Pairing::parse(&host.pairing_code())?;
        let (sender, mut receiver) =
            tokio::try_join!(host.accept(), ViewerSession::connect(address, ticket))?;

        let initial_ratio = sender.fec_parity_ratio();
        let max_dgram = sender
            .video
            .connection
            .max_datagram_size()
            .expect("datagrams enabled");

        // Send frame 0 missing m0 data shards -> viewer recovers via RS and sends FEC feedback.
        let frame0 = synthetic_h264_frame(true, 30_000, 51);
        let pkts0 =
            fec::encode_frame_datagrams(0, 10_000, 600, &frame0, max_dgram)?.expect("frame0 fits");
        let m0 = pkts0[0][26] as usize;
        for pkt in pkts0.into_iter().skip(m0) {
            sender.video.connection.send_datagram(pkt)?;
        }
        let got0 = receiver.recv().await?.expect("recovered frame 0");
        assert_eq!(&*got0.bytes, frame0.as_slice());
        assert_eq!(receiver.fec_recovered_frames(), 1);

        // Wait briefly for the viewer's async FEC feedback message to reach the host.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while sender.fec_recovered_frames() < 1 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(sender.fec_recovered_frames(), 1);
        assert!(
            sender.fec_parity_ratio() > initial_ratio,
            "host adaptive FEC ratio should ramp up after shard recovery ({initial_ratio} -> {})",
            sender.fec_parity_ratio()
        );

        receiver.disconnect().await;
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn quic_host_input_loop_stays_nonblocking_under_move_flood() -> Result<()> {
    timeout(Duration::from_secs(6), async {
        let format = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };
        let host = SessionHost::bind("127.0.0.1:0".parse()?, format, false)?;
        let address = host.address()?;
        let ticket = Pairing::parse(&host.pairing_code())?;
        let (mut sender, mut receiver) =
            tokio::try_join!(host.accept(), ViewerSession::connect(address, ticket))?;

        // Flood 200 move datagrams while the host is not draining next_input().
        for i in 0..200u16 {
            receiver
                .input(crate::Input::Move(crate::Point { x: i, y: i }))
                .await?;
        }
        // Immediately follow with reliable input and a bitrate update; reserved queue
        // headroom + non-blocking try_send must deliver them without deadlocking read_input.
        receiver.input(crate::Input::Release).await?;
        receiver.set_bitrate_mbps(Some(60)).await?;

        let mut saw_release = false;
        let mut saw_bitrate = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !(saw_release && saw_bitrate) && tokio::time::Instant::now() < deadline {
            match timeout(Duration::from_millis(200), sender.next_input()).await {
                Ok(Ok(Some(HostInput::Remote(crate::Input::Release)))) => saw_release = true,
                Ok(Ok(Some(HostInput::Bitrate(Some(60))))) => saw_bitrate = true,
                Ok(Ok(Some(_))) => {}
                other => panic!("unexpected input result: {other:?}"),
            }
        }
        assert!(
            saw_release,
            "reliable Input::Release must not be starved by move flood"
        );
        assert!(
            saw_bitrate,
            "Bitrate control message must not be starved by move flood"
        );

        receiver.disconnect().await;
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn quic_host_coalesces_move_bursts_around_clicks_and_keys() -> Result<()> {
    timeout(Duration::from_secs(6), async {
        let format = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };
        let host = SessionHost::bind("127.0.0.1:0".parse()?, format, false)?;
        let address = host.address()?;
        let ticket = Pairing::parse(&host.pairing_code())?;
        let (mut sender, mut receiver) =
            tokio::try_join!(host.accept(), ViewerSession::connect(address, ticket))?;

        // Send a burst of moves, then a reliable click, then another burst of moves, then a key.
        for i in 1..=25u16 {
            receiver
                .input(crate::Input::Move(crate::Point { x: i, y: i }))
                .await?;
        }
        // Give UDP datagrams a brief moment to arrive before reliable ordered click so the
        // click epoch advances after the first move burst.
        tokio::time::sleep(Duration::from_millis(25)).await;
        let down = crate::Input::Button {
            at: crate::Point { x: 25, y: 25 },
            button: crate::Button::Left,
            down: true,
        };
        receiver.input(down).await?;
        for i in 100..=125u16 {
            receiver
                .input(crate::Input::Move(crate::Point { x: i, y: i }))
                .await?;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
        let key = crate::Input::Key {
            code: 65,
            down: true,
        };
        receiver.input(key).await?;
        tokio::time::sleep(Duration::from_millis(25)).await;

        let mut remote_events = Vec::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            match timeout(Duration::from_millis(60), sender.next_input()).await {
                Ok(Ok(Some(HostInput::Remote(ev)))) => {
                    let done = ev == key;
                    remote_events.push(ev);
                    if done {
                        break;
                    }
                }
                Ok(Ok(Some(_))) => {}
                Ok(Ok(None)) => break,
                Err(_) => {
                    if remote_events.contains(&key) {
                        break;
                    }
                }
                Ok(Err(err)) => return Err(err),
            }
        }

        let click_idx = remote_events
            .iter()
            .position(|ev| *ev == down)
            .expect("reliable click must be delivered");
        let key_idx = remote_events
            .iter()
            .position(|ev| *ev == key)
            .expect("reliable key must be delivered");
        assert!(click_idx < key_idx);
        // Coalescing must collapse the 50 moves into at most a few events instead of 50.
        let move_count = remote_events
            .iter()
            .filter(|ev| matches!(ev, crate::Input::Move(_)))
            .count();
        assert!(
            move_count <= 4,
            "expected coalesced moves <= 4, got {move_count} ({remote_events:?})"
        );
        // Any move before click must have coordinates <= 25; any move between click and key must be >= 100.
        for ev in &remote_events[..click_idx] {
            if let crate::Input::Move(p) = ev {
                assert!(p.x <= 25 && p.y <= 25, "move reordered across click: {p:?}");
            }
        }
        for ev in &remote_events[click_idx + 1..key_idx] {
            if let crate::Input::Move(p) = ev {
                assert!(
                    p.x >= 100 && p.y >= 100,
                    "stale pre-click move after click: {p:?}"
                );
            }
        }

        receiver.disconnect().await;
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn quic_loss_recovery_requires_idr_and_resyncs_promptly() -> Result<()> {
    timeout(Duration::from_secs(6), async {
        let format = Format {
            codec: Codec::H264,
            width: 3840,
            height: 2160,
            frames_per_second: 120,
            hdr: false,
        };
        let host = SessionHost::bind("127.0.0.1:0".parse()?, format, false)?;
        let address = host.address()?;
        let ticket = Pairing::parse(&host.pairing_code())?;
        let (mut sender, mut receiver) =
            tokio::try_join!(host.accept(), ViewerSession::connect(address, ticket))?;
        let video_conn = sender.video.connection.clone();
        let max_dgram = video_conn.max_datagram_size().expect("datagrams enabled");

        let send_raw = |seq: u64, payload: &[u8]| -> Result<()> {
            let pkts =
                fec::encode_frame_datagrams(seq, 90_000 + seq * 750, 500, payload, max_dgram)?
                    .expect("frame fits in FEC datagrams");
            for pkt in pkts {
                video_conn.send_datagram(pkt)?;
            }
            Ok(())
        };

        // Seq 0 (IDR) and Seq 1 (P): clean initial sync.
        let f0 = synthetic_h264_frame(true, 16_000, 1);
        let f1 = synthetic_h264_frame(false, 8_000, 2);
        send_raw(0, &f0)?;
        send_raw(1, &f1)?;
        assert_eq!(
            &*receiver.recv().await?.expect("seq 0 IDR").bytes,
            f0.as_slice()
        );
        assert_eq!(
            &*receiver.recv().await?.expect("seq 1 P").bytes,
            f1.as_slice()
        );

        // Skip seq 2 completely and transmit seq 3 (P) -> viewer hits reorder timeout,
        // enters desync (`synchronized = false`), discards seq 3, and requests Keyframe.
        let f3 = synthetic_h264_frame(false, 8_000, 4);
        send_raw(3, &f3)?;
        assert!(
            matches!(
                timeout(Duration::from_millis(400), sender.next_input()).await?,
                Ok(Some(HostInput::Keyframe))
            ),
            "viewer must request a keyframe on sequence gap"
        );

        // Transmit another non-IDR P-frame (seq 4): viewer keeps discarding non-IDR frames
        // until an IDR arrives (confirming soft non-IDR recovery causes freeze).
        let f4 = synthetic_h264_frame(false, 8_000, 5);
        send_raw(4, &f4)?;
        assert!(
            timeout(Duration::from_millis(40), receiver.recv())
                .await
                .is_err(),
            "desynchronized viewer must not emit non-IDR frames"
        );

        // Transmit an immediate IDR (seq 5) followed by P (seq 6): viewer resyncs promptly.
        let resync_start = std::time::Instant::now();
        let f5_idr = synthetic_h264_frame(true, 24_000, 6);
        let f6 = synthetic_h264_frame(false, 8_000, 7);
        send_raw(5, &f5_idr)?;
        send_raw(6, &f6)?;

        let got_idr = timeout(Duration::from_millis(200), receiver.recv())
            .await
            .expect("IDR resync timed out")?
            .expect("resynced IDR frame");
        assert!(
            resync_start.elapsed() < Duration::from_millis(200),
            "IDR recovery took too long: {:?}",
            resync_start.elapsed()
        );
        assert_eq!(&*got_idr.bytes, f5_idr.as_slice());
        let got_p = timeout(Duration::from_millis(200), receiver.recv())
            .await
            .expect("post-IDR P-frame timed out")?
            .expect("post-IDR P-frame");
        assert_eq!(&*got_p.bytes, f6.as_slice());

        receiver.disconnect().await;
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn quic_high_rate_4k_frames_and_concurrent_input_latency_slo() -> Result<()> {
    timeout(Duration::from_secs(10), async {
        let format = Format {
            codec: Codec::H264,
            width: 3840,
            height: 2160,
            frames_per_second: 120,
            hdr: false,
        };
        let host = SessionHost::bind("127.0.0.1:0".parse()?, format, false)?;
        let address = host.address()?;
        let ticket = Pairing::parse(&host.pairing_code())?;
        let (sender, mut receiver) =
            tokio::try_join!(host.accept(), ViewerSession::connect(address, ticket))?;
        let (mut video_tx, mut input_rx) = sender.split();
        video_tx.set_target_bitrate_bps(72_500_000);

        const FRAME_COUNT: u64 = 60;
        const INPUT_COUNT: usize = 100;
        let (idr_size, p_size) = if cfg!(debug_assertions) {
            (180_000, 32_000)
        } else {
            (250_000, 48_000)
        };
        let units: Vec<AccessUnit> = (0..FRAME_COUNT)
            .map(|seq| {
                let idr = seq == 0 || seq == 30;
                let size = if idr { idr_size } else { p_size };
                let payload = synthetic_h264_frame(idr, size, seq as u8);
                AccessUnit::from_annex_b(Codec::H264, seq, payload.into())
                    .unwrap()
                    .with_rtp_timestamp(seq * 750)
                    .with_host_latency_us(1_000)
            })
            .collect();

        let sent_times = std::sync::Arc::new(std::sync::Mutex::new(vec![None; INPUT_COUNT]));
        let sent_times_tx = sent_times.clone();
        let input_conn = receiver.connection.clone();

        let video_send_task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_micros(8_333));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            for unit in &units {
                ticker.tick().await;
                if !video_tx.send(unit).await? {
                    anyhow::bail!("unexpected drop on seq {}", unit.sequence);
                }
            }
            Ok::<_, anyhow::Error>(video_tx)
        });

        let video_recv_task = tokio::spawn(async move {
            let mut arrivals = Vec::with_capacity(FRAME_COUNT as usize);
            for seq in 0..FRAME_COUNT {
                let frame = timeout(Duration::from_secs(2), receiver.recv())
                    .await
                    .unwrap_or_else(|_| panic!("timed out waiting for frame {seq}"))?
                    .unwrap_or_else(|| panic!("stream ended early at frame {seq}"));
                assert_eq!(
                    frame.rtp_timestamp,
                    seq * 750,
                    "unexpected frame gap at expected seq {seq} (got seq {}): rx_fec_erased={}, rx_fec_recov={}, rx_lost={}",
                    frame.rtp_timestamp / 750,
                    receiver.fec_erased_frames(),
                    receiver.fec_recovered_frames(),
                    receiver.transport_stats().lost_packets,
                );
                arrivals.push(std::time::Instant::now());
            }
            Ok::<_, anyhow::Error>((receiver, arrivals))
        });

        let input_send_task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(5));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            for i in 0..INPUT_COUNT {
                ticker.tick().await;
                let input_body = crate::Input::Move(crate::Point {
                    x: i as u16,
                    y: i as u16,
                })
                .encode();
                let mut packet = Vec::with_capacity(16 + input_body.len());
                packet.extend_from_slice(&0u64.to_be_bytes());
                packet.extend_from_slice(&((i + 1) as u64).to_be_bytes());
                packet.extend_from_slice(&input_body);
                sent_times_tx.lock().unwrap()[i] = Some(std::time::Instant::now());
                input_conn.send_datagram(packet.into())?;
            }
            Ok::<_, anyhow::Error>(())
        });

        let input_recv_task = tokio::spawn(async move {
            let mut latencies_us = Vec::with_capacity(INPUT_COUNT);
            let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
            while latencies_us.len() < INPUT_COUNT && tokio::time::Instant::now() < deadline {
                match timeout(Duration::from_millis(120), input_rx.next_input()).await {
                    Ok(Ok(Some(HostInput::Remote(crate::Input::Move(pt))))) => {
                        let idx = usize::from(pt.x);
                        if idx < INPUT_COUNT
                            && let Some(sent_at) = sent_times.lock().unwrap()[idx]
                        {
                            latencies_us.push(sent_at.elapsed().as_micros() as u64);
                        }
                    }
                    Ok(Ok(Some(_))) => {}
                    Ok(Ok(None)) => break,
                    Ok(Err(e)) => return Err(e),
                    Err(_) => break,
                }
            }
            Ok::<_, anyhow::Error>(latencies_us)
        });

        let (send_res, recv_res, input_send_res, input_recv_res) =
            tokio::try_join!(video_send_task, video_recv_task, input_send_task, input_recv_task)?;
        let video_tx = send_res?;
        let (receiver, arrivals) = recv_res?;
        input_send_res?;
        let mut latencies_us = input_recv_res?;

        assert_eq!(
            video_tx.dropped_frames(),
            0,
            "4K 120 Hz stream should not drop frames"
        );
        let max_gap = arrivals
            .windows(2)
            .map(|w| w[1].duration_since(w[0]))
            .max()
            .unwrap_or_default();
        assert!(
            max_gap < Duration::from_millis(150),
            "max inter-frame delivery gap {max_gap:?} exceeded 150 ms SLO"
        );
        assert!(
            latencies_us.len() >= 95,
            "expected >= 95 delivered move inputs, got {}",
            latencies_us.len()
        );
        latencies_us.sort_unstable();
        let p95_idx = (latencies_us.len() * 95)
            .div_ceil(100)
            .saturating_sub(1)
            .min(latencies_us.len() - 1);
        let p95_latency = Duration::from_micros(latencies_us[p95_idx]);
        assert!(
            p95_latency < Duration::from_millis(50),
            "input delivery p95 latency {p95_latency:?} exceeded 50 ms SLO"
        );

        receiver.disconnect().await;
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[test]
fn delay_feedback_and_rfi_request_wire_round_trips() {
    use super::protocol::{
        decode_delay_feedback, decode_rfi_request, encode_delay_feedback, encode_rfi_request,
    };
    use crate::session::DelayFeedback;

    let report = DelayFeedback {
        queuing_delay_us: 14_250,
        gradient_us_per_sec: -12_500,
        rx_bps: 72_500_000,
        udp_active: true,
    };
    let encoded = encode_delay_feedback(report);
    assert_eq!(decode_delay_feedback(&encoded[1..]).unwrap(), report);
    let mut bad_flag = encoded;
    bad_flag[13] = 2;
    assert!(decode_delay_feedback(&bad_flag[1..]).is_err());
    assert!(decode_delay_feedback(&encoded[1..6]).is_err());

    let rfi = encode_rfi_request(42, 43);
    assert_eq!(decode_rfi_request(&rfi[1..]).unwrap(), (42, 43));
    assert!(decode_rfi_request(&rfi[1..10]).is_err());
}

#[tokio::test]
async fn raw_udp_video_auto_upgrades_with_zero_quic_video_datagrams_and_reports_delay_feedback()
-> Result<()> {
    timeout(Duration::from_secs(6), async {
        let format = Format {
            codec: Codec::H264,
            width: 3840,
            height: 2160,
            frames_per_second: 60,
            hdr: false,
        };
        let host = SessionHost::bind("127.0.0.1:0".parse()?, format, false)?;
        let address = host.address()?;
        let ticket = Pairing::parse(&host.pairing_code())?;
        let (mut sender, mut receiver) =
            tokio::try_join!(host.accept(), ViewerSession::connect(address, ticket))?;

        // Wait for the viewer's authenticated UDP_HELLO probe to reach the host.
        let upgrade_deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while !sender.udp_video_active() && tokio::time::Instant::now() < upgrade_deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            sender.udp_video_active(),
            "host must auto-upgrade to raw UDP video after UDP_HELLO"
        );

        let quic_dgrams_before = sender.video.connection.stats().frame_tx.datagram;
        assert_eq!(sender.quic_video_datagrams_sent(), 0);

        // Send a 160 KiB multi-block IDR followed by 7 P-frames over raw UDP.
        for seq in 0..8u64 {
            let is_idr = seq == 0;
            let size = if is_idr { 160 * 1024 } else { 24 * 1024 };
            let payload = synthetic_h264_frame(is_idr, size, seq as u8 + 1);
            let ts = (seq + 1) * 1_500;
            let lat = 900 + seq as u32;
            let unit = AccessUnit::from_annex_b(Codec::H264, seq, payload.clone().into())?
                .with_rtp_timestamp(ts)
                .with_host_latency_us(lat);
            assert!(sender.send(&unit).await?);
            let got = receiver
                .recv()
                .await?
                .expect("expected raw UDP video frame");
            assert_eq!(got.rtp_timestamp, ts);
            assert_eq!(got.host_latency_us, lat);
            assert!(!got.rfi_recovery);
            assert_eq!(&*got.bytes, payload.as_slice());
        }

        assert!(receiver.udp_video_active());
        assert!(sender.udp_video_packets_sent() > 150);
        assert!(receiver.udp_video_packets_received() > 150);
        assert_eq!(
            sender.quic_video_datagrams_sent(),
            0,
            "raw UDP video must send 0 QUIC video datagrams once upgraded"
        );
        assert_eq!(
            receiver.quic_video_datagrams_received(),
            0,
            "viewer must receive 0 QUIC video datagrams when raw UDP is active"
        );
        assert_eq!(
            sender.video.connection.stats().frame_tx.datagram,
            quic_dgrams_before,
            "QUIC datagram tx counter must not advance for raw UDP video"
        );

        // Wait briefly for DELAY_FEEDBACK to arrive on the host over the QUIC control stream.
        let fb_deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while sender.estimated_bandwidth_bps() == 0 && tokio::time::Instant::now() < fb_deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            sender.estimated_bandwidth_bps() > 0,
            "expected positive estimated_bandwidth_bps from DELAY_FEEDBACK"
        );
        assert!(!sender.delay_congested());
        assert!(sender.queuing_delay_ms() < 20.0);

        receiver.disconnect().await;
        assert!(sender.next_input().await?.is_none());
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn rfi_request_and_recovery_p_frame_resyncs_viewer_without_idr() -> Result<()> {
    timeout(Duration::from_secs(6), async {
        let format = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };
        let host = SessionHost::bind("127.0.0.1:0".parse()?, format, false)?.with_rfi_support(true);
        let address = host.address()?;
        let ticket = Pairing::parse(&host.pairing_code())?;
        let (mut sender, mut receiver) =
            tokio::try_join!(host.accept(), ViewerSession::connect(address, ticket))?;

        assert!(sender.supports_rfi());
        assert!(receiver.supports_rfi());

        let upgrade_deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while !sender.udp_video_active() && tokio::time::Instant::now() < upgrade_deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(sender.udp_video_active());

        // Deliver seq 0 (IDR) and seq 1 (P-frame) normally so viewer's DPB has seq 1.
        let idr0 = synthetic_h264_frame(true, 16_000, 1);
        let p1 = synthetic_h264_frame(false, 8_000, 2);
        assert!(
            sender
                .send(
                    &AccessUnit::from_annex_b(Codec::H264, 0, idr0.clone().into())?
                        .with_rtp_timestamp(1_500)
                )
                .await?
        );
        assert_eq!(&*receiver.recv().await?.unwrap().bytes, idr0.as_slice());

        assert!(
            sender
                .send(
                    &AccessUnit::from_annex_b(Codec::H264, 1, p1.clone().into())?
                        .with_rtp_timestamp(3_000)
                )
                .await?
        );
        assert_eq!(&*receiver.recv().await?.unwrap().bytes, p1.as_slice());

        // Simulate unrecoverable erasure of seq 2 by transmitting seq 3 (P-frame) directly
        // over the raw UDP channel without sending seq 2.
        let p3 = synthetic_h264_frame(false, 8_000, 3);
        let peer = sender
            .video
            .udp_video
            .as_ref()
            .and_then(|u| u.active_peer())
            .expect("active UDP peer");
        let encoder =
            fec::FecFrameEncoder::new(3, 6_000, 500, &p3, 1200, 0.10)?.expect("seq 3 fits in FEC");
        let mut scratch = Vec::with_capacity(1300);
        for pkt in encoder.data_shards().chain(encoder.parity_shards()) {
            sender
                .video
                .udp_video
                .as_ref()
                .unwrap()
                .send_shard(peer, &pkt, false, &mut scratch)
                .await?;
        }

        // Viewer waits REORDER_TIMEOUT (22 ms), drops seq 3, and sends RFI_REQUEST(1, 2).
        let rfi_deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        let mut got_recovery = None;
        while tokio::time::Instant::now() < rfi_deadline {
            if let Some(req) = sender.take_recovery_request() {
                got_recovery = Some(req);
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            got_recovery,
            Some(RecoveryRequest::InvalidateRefFrames {
                last_good_seq: 1,
                first_lost_seq: 2,
            })
        );
        assert!(!sender.keyframe_requested());

        // Host responds with an RFI recovery P-frame (NOT an IDR!) at seq 4.
        let p4_rfi = synthetic_h264_frame(false, 10_000, 4);
        let unit4 = AccessUnit::from_annex_b(Codec::H264, 4, p4_rfi.clone().into())?
            .with_rtp_timestamp(7_500)
            .with_host_latency_us(777)
            .with_rfi_recovery(true);
        assert!(!unit4.is_random_access());
        assert!(unit4.is_rfi_recovery());
        assert!(sender.send(&unit4).await?);

        let got4 = receiver.recv().await?.expect("RFI recovery P-frame");
        assert!(got4.rfi_recovery);
        assert_eq!(got4.rtp_timestamp, 7_500);
        assert_eq!(got4.host_latency_us, 777);
        assert_eq!(&*got4.bytes, p4_rfi.as_slice());

        // Subsequent normal P-frame seq 5 flows contiguously with zero IDR ever requested!
        let p5 = synthetic_h264_frame(false, 6_000, 5);
        let unit5 =
            AccessUnit::from_annex_b(Codec::H264, 5, p5.clone().into())?.with_rtp_timestamp(9_000);
        assert!(sender.send(&unit5).await?);
        let got5 = receiver.recv().await?.expect("post-RFI normal P-frame");
        assert!(!got5.rfi_recovery);
        assert_eq!(got5.rtp_timestamp, 9_000);
        assert_eq!(&*got5.bytes, p5.as_slice());

        assert!(
            timeout(Duration::from_millis(160), sender.next_input())
                .await
                .is_err(),
            "successful RFI recovery must not fall back to KEYFRAME_REQUEST"
        );

        receiver.disconnect().await;
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn rfi_falls_back_to_keyframe_request_after_120ms_if_unanswered() -> Result<()> {
    timeout(Duration::from_secs(6), async {
        let format = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };
        let host = SessionHost::bind("127.0.0.1:0".parse()?, format, false)?.with_rfi_support(true);
        let address = host.address()?;
        let ticket = Pairing::parse(&host.pairing_code())?;
        let (mut sender, mut receiver) =
            tokio::try_join!(host.accept(), ViewerSession::connect(address, ticket))?;

        let idr0 = synthetic_h264_frame(true, 10_000, 1);
        let p1 = synthetic_h264_frame(false, 6_000, 2);
        assert!(
            sender
                .send(&AccessUnit::from_annex_b(Codec::H264, 0, idr0.into())?)
                .await?
        );
        assert!(receiver.recv().await?.is_some());
        assert!(
            sender
                .send(&AccessUnit::from_annex_b(Codec::H264, 1, p1.into())?)
                .await?
        );
        assert!(receiver.recv().await?.is_some());

        // Inject seq 3 (skipping seq 2) over QUIC datagrams to trigger RFI_REQUEST.
        let p3 = synthetic_h264_frame(false, 6_000, 3);
        let max_dgram = sender.video.connection.max_datagram_size().unwrap();
        for pkt in fec::encode_frame_datagrams(3, 6_000, 0, &p3, max_dgram)?.unwrap() {
            sender.video.connection.send_datagram(pkt)?;
        }

        // First we receive the RFI_REQUEST...
        let rfi_deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        let mut rfi = None;
        while tokio::time::Instant::now() < rfi_deadline {
            if let Some(req) = sender.take_recovery_request() {
                rfi = Some(req);
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            rfi,
            Some(RecoveryRequest::InvalidateRefFrames {
                last_good_seq: 1,
                first_lost_seq: 2,
            })
        );

        // ...intentionally do NOT reply with an rfi_recovery frame. After ~120 ms, the
        // viewer must automatically fall back to a standard KEYFRAME_REQUEST.
        assert!(matches!(
            timeout(Duration::from_millis(500), sender.next_input()).await?,
            Ok(Some(HostInput::Keyframe))
        ));
        assert!(sender.keyframe_requested());
        assert_eq!(
            sender.take_recovery_request(),
            Some(RecoveryRequest::Keyframe)
        );

        receiver.disconnect().await;
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn blocked_udp_port_falls_back_transparently_to_quic_datagrams() -> Result<()> {
    timeout(Duration::from_secs(6), async {
        let format = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };
        // Bind a sinkhole UDP socket that never reads or forwards UDP_HELLO, simulating a
        // firewall dropping the raw UDP video port.
        let sinkhole = std::net::UdpSocket::bind("127.0.0.1:0")?;
        let blocked_port = sinkhole.local_addr()?.port();

        let host = SessionHost::bind_dynamic("127.0.0.1:0".parse()?, false)?;
        let address = host.address()?;
        let ticket = Pairing::parse(&host.pairing_code())?;
        let (mut sender, mut receiver) = tokio::try_join!(
            async {
                host.accept_pending()
                    .await?
                    .with_udp_offer_port_override(blocked_port)
                    .start(format)
                    .await
            },
            ViewerSession::connect(address, ticket)
        )?;

        // Wait past all 3 spaced UDP_HELLO probes (0 ms, 25 ms, 75 ms).
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(
            !sender.udp_video_active(),
            "host must stay on QUIC when UDP_HELLO is blocked"
        );

        let idr = synthetic_h264_frame(true, 24_000, 1);
        let delta = synthetic_h264_frame(false, 12_000, 2);
        assert!(
            sender
                .send(
                    &AccessUnit::from_annex_b(Codec::H264, 0, idr.clone().into())?
                        .with_rtp_timestamp(1_500)
                )
                .await?
        );
        assert_eq!(&*receiver.recv().await?.unwrap().bytes, idr.as_slice());

        assert!(
            sender
                .send(
                    &AccessUnit::from_annex_b(Codec::H264, 1, delta.clone().into())?
                        .with_rtp_timestamp(3_000)
                )
                .await?
        );
        assert_eq!(&*receiver.recv().await?.unwrap().bytes, delta.as_slice());

        assert!(!sender.udp_video_active());
        assert!(!receiver.udp_video_active());
        assert_eq!(sender.udp_video_packets_sent(), 0);
        assert_eq!(receiver.udp_video_packets_received(), 0);
        assert!(sender.quic_video_datagrams_sent() > 20);
        assert!(receiver.quic_video_datagrams_received() > 20);

        drop(sinkhole);
        receiver.disconnect().await;
        assert!(sender.next_input().await?.is_none());
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn dedicated_udp_pacer_delivers_high_rate_bursts_and_shuts_down_cleanly() -> Result<()> {
    timeout(Duration::from_secs(8), async {
        let format = Format {
            codec: Codec::H264,
            width: 3840,
            height: 2160,
            frames_per_second: 120,
            hdr: false,
        };
        let host = SessionHost::bind("127.0.0.1:0".parse()?, format, false)?;
        let address = host.address()?;
        let ticket = Pairing::parse(&host.pairing_code())?;
        let (mut sender, mut receiver) =
            tokio::try_join!(host.accept(), ViewerSession::connect(address, ticket))?;

        let upgrade_deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while !sender.udp_video_active() && tokio::time::Instant::now() < upgrade_deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(sender.udp_video_active());
        sender.set_target_bitrate_bps(120_000_000);

        // Send a keyframe + 19 rapid P-frames back-to-back without awaiting receiver in between,
        // verifying the dedicated OS pacer thread handles high-rate bursts with accurate counts.
        let mut expected_frames = Vec::with_capacity(20);
        for seq in 0..20u64 {
            let is_idr = seq == 0;
            let size = if is_idr { 120 * 1024 } else { 18 * 1024 };
            let payload = synthetic_h264_frame(is_idr, size, (seq as u8).wrapping_add(10));
            let unit = AccessUnit::from_annex_b(Codec::H264, seq, payload.clone().into())?
                .with_rtp_timestamp((seq + 1) * 750);
            assert!(sender.send(&unit).await?);
            expected_frames.push(payload);
        }

        for (seq, expected) in expected_frames.iter().enumerate() {
            let got = timeout(Duration::from_secs(3), receiver.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for frame {seq}"))?
                .expect("expected burst frame");
            assert_eq!(&*got.bytes, expected.as_slice());
        }

        // Wait briefly for any trailing parity shards of the final frame to drain.
        let count_deadline = tokio::time::Instant::now() + Duration::from_millis(250);
        while sender.udp_video_packets_sent() < receiver.udp_video_packets_received()
            && tokio::time::Instant::now() < count_deadline
        {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let sent_pkts = sender.udp_video_packets_sent();
        let recv_pkts = receiver.udp_video_packets_received();
        assert!(
            sent_pkts >= 400,
            "expected >= 400 encrypted shards, got {sent_pkts}"
        );
        assert!(
            recv_pkts <= sent_pkts,
            "received ({recv_pkts}) must not exceed sent ({sent_pkts})"
        );
        assert_eq!(sender.quic_video_datagrams_sent(), 0);
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        assert_eq!(sender.gso_batches_sent(), 0);

        // Dropping HostSession / HostVideoSender must signal, wake, and join the OS pacer
        // thread cleanly without hanging.
        let drop_start = std::time::Instant::now();
        drop(sender);
        assert!(
            drop_start.elapsed() < Duration::from_millis(500),
            "HostSession drop took {:?} (expected clean OS pacer join)",
            drop_start.elapsed()
        );
        receiver.disconnect().await;
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

fn unique_test_dir(prefix: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "{prefix}-{}-{}",
        std::process::id(),
        next_file_batch_id()
    ))
}

#[test]
fn file_transfer_purpose_and_metadata_validation() {
    assert!(FileTransferPurpose::Drop { point: None }.validate().is_ok());
    assert!(
        FileTransferPurpose::Drop {
            point: Some((0.0, 0.0))
        }
        .validate()
        .is_ok()
    );
    assert!(
        FileTransferPurpose::Drop {
            point: Some((1.0, 1.0))
        }
        .validate()
        .is_ok()
    );
    assert!(
        FileTransferPurpose::Drop {
            point: Some((0.25, 0.75))
        }
        .validate()
        .is_ok()
    );
    assert!(FileTransferPurpose::Clipboard.validate().is_ok());

    for bad_point in [
        (-0.001, 0.5),
        (0.5, -0.001),
        (1.001, 0.5),
        (0.5, 1.001),
        (f32::NAN, 0.5),
        (0.5, f32::NAN),
        (f32::INFINITY, 0.5),
        (0.5, f32::NEG_INFINITY),
    ] {
        assert!(
            FileTransferPurpose::Drop {
                point: Some(bad_point)
            }
            .validate()
            .is_err(),
            "expected error for drop point {bad_point:?}"
        );
    }

    assert!(
        FileTransferMetadata {
            purpose: FileTransferPurpose::Clipboard,
            batch_id: 1,
            batch_index: 0,
            batch_total: 1,
        }
        .validate()
        .is_ok()
    );
    assert!(
        FileTransferMetadata {
            purpose: FileTransferPurpose::Clipboard,
            batch_id: 1,
            batch_index: 0,
            batch_total: 0,
        }
        .validate()
        .is_err()
    );
    assert!(
        FileTransferMetadata {
            purpose: FileTransferPurpose::Clipboard,
            batch_id: 1,
            batch_index: 2,
            batch_total: 2,
        }
        .validate()
        .is_err()
    );
    assert!(
        FileTransferMetadata {
            purpose: FileTransferPurpose::Clipboard,
            batch_id: 1,
            batch_index: 0,
            batch_total: (MAX_CLIPBOARD_FILES_COUNT as u32) + 1,
        }
        .validate()
        .is_err()
    );
    assert!(
        FileTransferMetadata {
            purpose: FileTransferPurpose::Drop { point: None },
            batch_id: 1,
            batch_index: 0,
            batch_total: (MAX_DROP_FILES_COUNT as u32) + 1,
        }
        .validate()
        .is_err()
    );
}

#[test]
fn received_file_batch_top_level_paths_preserves_folders() {
    let staging = PathBuf::from("/tmp/remoters-test-staging/clipboard/42");
    let batch = ReceivedFileBatch {
        purpose: FileTransferPurpose::Clipboard,
        batch_id: 42,
        staging_dir: staging.clone(),
        files: vec![
            ReceivedFile {
                relative_path: "Photos/1.jpg".into(),
                saved_path: staging.join("Photos").join("1.jpg"),
                bytes: 100,
            },
            ReceivedFile {
                relative_path: "Photos/sub/2.jpg".into(),
                saved_path: staging.join("Photos").join("sub").join("2.jpg"),
                bytes: 200,
            },
            ReceivedFile {
                relative_path: "readme.txt".into(),
                saved_path: staging.join("readme.txt"),
                bytes: 50,
            },
        ],
        paths: vec![
            staging.join("Photos").join("1.jpg"),
            staging.join("Photos").join("sub").join("2.jpg"),
            staging.join("readme.txt"),
        ],
        total_bytes: 350,
    };

    assert_eq!(
        batch.top_level_paths(),
        vec![staging.join("Photos"), staging.join("readme.txt")]
    );
}

#[test]
fn file_batch_tracker_reassembles_out_of_order_and_enforces_limits() -> Result<()> {
    let root = unique_test_dir("remoters-tracker");
    let mut tracker = FileBatchTracker::default();
    let purpose = FileTransferPurpose::Drop {
        point: Some((0.4, 0.6)),
    };

    // Reserve and complete out-of-order: index 2, index 0, index 1.
    let m2 = FileTransferMetadata {
        purpose,
        batch_id: 77,
        batch_index: 2,
        batch_total: 3,
    };
    let dir2 = tracker.reserve_slot(m2, 30, &root)?;
    assert_eq!(dir2, root.join("drop").join("77"));

    // Duplicate index must be rejected.
    assert!(tracker.reserve_slot(m2, 30, &root).is_err());

    // Mismatched purpose or total for same batch_id must be rejected.
    assert!(
        tracker
            .reserve_slot(
                FileTransferMetadata {
                    purpose: FileTransferPurpose::Clipboard,
                    batch_id: 77,
                    batch_index: 0,
                    batch_total: 3,
                },
                10,
                &root,
            )
            .is_err()
    );
    assert!(
        tracker
            .reserve_slot(
                FileTransferMetadata {
                    purpose,
                    batch_id: 77,
                    batch_index: 0,
                    batch_total: 4,
                },
                10,
                &root,
            )
            .is_err()
    );

    assert!(
        tracker
            .complete_slot(
                77,
                2,
                ReceivedFile {
                    relative_path: "c.txt".into(),
                    saved_path: dir2.join("c.txt"),
                    bytes: 30,
                },
            )?
            .is_none()
    );

    let m0 = FileTransferMetadata {
        purpose,
        batch_id: 77,
        batch_index: 0,
        batch_total: 3,
    };
    let dir0 = tracker.reserve_slot(m0, 10, &root)?;
    assert!(
        tracker
            .complete_slot(
                77,
                0,
                ReceivedFile {
                    relative_path: "a.txt".into(),
                    saved_path: dir0.join("a.txt"),
                    bytes: 10,
                },
            )?
            .is_none()
    );

    let m1 = FileTransferMetadata {
        purpose,
        batch_id: 77,
        batch_index: 1,
        batch_total: 3,
    };
    let dir1 = tracker.reserve_slot(m1, 20, &root)?;
    let completed = tracker
        .complete_slot(
            77,
            1,
            ReceivedFile {
                relative_path: "b.txt".into(),
                saved_path: dir1.join("b.txt"),
                bytes: 20,
            },
        )?
        .expect("final file should complete batch");

    assert_eq!(completed.purpose, purpose);
    assert_eq!(completed.batch_id, 77);
    assert_eq!(completed.total_bytes, 60);
    assert_eq!(
        completed.paths,
        vec![dir0.join("a.txt"), dir0.join("b.txt"), dir0.join("c.txt")]
    );

    // Clipboard cumulative byte cap enforcement + abort_slot rollback.
    let cb0 = FileTransferMetadata {
        purpose: FileTransferPurpose::Clipboard,
        batch_id: 88,
        batch_index: 0,
        batch_total: 2,
    };
    let cb1 = FileTransferMetadata {
        purpose: FileTransferPurpose::Clipboard,
        batch_id: 88,
        batch_index: 1,
        batch_total: 2,
    };
    tracker.reserve_slot(cb0, MAX_CLIPBOARD_FILES_TOTAL_BYTES - 10, &root)?;
    assert!(tracker.reserve_slot(cb1, 11, &root).is_err());
    tracker.abort_slot(88, 0, MAX_CLIPBOARD_FILES_TOTAL_BYTES - 10);
    tracker.reserve_slot(cb0, 100, &root)?;
    tracker.reserve_slot(cb1, 200, &root)?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn create_safe_destination_rejects_symlink_escape() -> Result<()> {
    use std::os::unix::fs::symlink;

    let base = unique_test_dir("remoters-symlink-escape");
    let root = base.join("root");
    let outside = base.join("outside");
    std::fs::create_dir_all(&root)?;
    std::fs::create_dir_all(&outside)?;
    symlink(&outside, root.join("escape"))?;

    let err = create_safe_destination(&root, Path::new("escape/pwn.txt"));
    assert!(err.is_err(), "symlink traversal must be rejected");
    assert!(!outside.join("pwn.txt").exists());

    let _ = std::fs::remove_dir_all(&base);
    Ok(())
}

#[tokio::test]
async fn drop_batch_with_coordinates_stages_and_emits_single_batch_event() -> Result<()> {
    timeout(Duration::from_secs(8), async {
        let base = unique_test_dir("remoters-drop-batch");
        let src_dir = base.join("src");
        let receive_dir = base.join("downloads");
        let staging_dir = base.join("staging");
        std::fs::create_dir_all(&src_dir)?;
        let f1 = src_dir.join("one.txt");
        let f2 = src_dir.join("two.bin");
        let p1 = b"first dropped file".to_vec();
        let p2 = vec![0xABu8; 200_000];
        std::fs::write(&f1, &p1)?;
        std::fs::write(&f2, &p2)?;

        let format = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };
        let host = SessionHost::bind_dynamic("127.0.0.1:0".parse()?, false)?;
        let address = host.address()?;
        let ticket = Pairing::parse(&host.pairing_code())?;
        let rx_dir = receive_dir.clone();
        let st_dir = staging_dir.clone();

        let (mut host_session, viewer) = tokio::try_join!(
            async {
                let pending = host.accept_pending().await?;
                pending
                    .with_file_staging_dir(Some(st_dir))
                    .start_with_receive_dir(format, Some(rx_dir))
                    .await
            },
            ViewerSession::connect(address, ticket)
        )?;

        let purpose = FileTransferPurpose::Drop {
            point: Some((0.35, 0.65)),
        };
        let files = vec![
            ("folder/one.txt".to_string(), f1.clone()),
            ("folder/two.bin".to_string(), f2.clone()),
        ];
        let mut progress_log = Vec::new();
        let total_sent = viewer
            .aux_sender()
            .send_file_batch(purpose, &files, |idx, total, sent, size| {
                progress_log.push((idx, total, sent, size));
            })
            .await?;
        assert_eq!(total_sent, (p1.len() + p2.len()) as u64);
        assert!(
            progress_log
                .iter()
                .any(|&(i, t, s, sz)| i == 0 && t == 2 && s == sz)
        );
        assert!(
            progress_log
                .iter()
                .any(|&(i, t, s, sz)| i == 1 && t == 2 && s == sz)
        );

        let batch = match timeout(Duration::from_secs(3), host_session.next_input()).await?? {
            Some(HostInput::FileBatchReceived(batch)) => batch,
            other => panic!("expected HostInput::FileBatchReceived, got {other:?}"),
        };
        assert_eq!(batch.purpose, purpose);
        assert_eq!(batch.total_bytes, (p1.len() + p2.len()) as u64);
        assert_eq!(batch.files.len(), 2);
        assert_eq!(batch.paths.len(), 2);
        assert!(batch.staging_dir.starts_with(staging_dir.join("drop")));
        assert_eq!(
            batch.top_level_paths(),
            vec![batch.staging_dir.join("folder")]
        );
        assert_eq!(std::fs::read(&batch.paths[0])?, p1);
        assert_eq!(std::fs::read(&batch.paths[1])?, p2);
        // Downloads dir was kept untouched because separate staging dir was configured.
        assert!(!receive_dir.exists());

        // Legacy AUX_FILE = 2 still saves directly into receive_dir and emits FileReceived.
        viewer
            .aux_sender()
            .send_file("legacy.txt", &f1, |_, _| {})
            .await?;
        let legacy = match timeout(Duration::from_secs(3), host_session.next_input()).await?? {
            Some(HostInput::FileReceived(file)) => file,
            other => panic!("expected legacy HostInput::FileReceived, got {other:?}"),
        };
        assert_eq!(legacy.saved_path, receive_dir.join("legacy.txt"));
        assert_eq!(std::fs::read(&legacy.saved_path)?, p1);

        viewer.disconnect().await;
        let _ = std::fs::remove_dir_all(&base);
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn bidirectional_clipboard_file_batch_roundtrip() -> Result<()> {
    timeout(Duration::from_secs(8), async {
        let base = unique_test_dir("remoters-bidir-clipboard");
        let src_dir = base.join("src");
        let host_staging = base.join("host-staging");
        let viewer_staging = base.join("viewer-staging");
        std::fs::create_dir_all(&src_dir)?;
        let v_file = src_dir.join("from-viewer.txt");
        let h_file_a = src_dir.join("from-host-a.txt");
        let h_file_b = src_dir.join("from-host-b.txt");
        std::fs::write(&v_file, b"viewer clipboard payload")?;
        std::fs::write(&h_file_a, b"host clipboard alpha")?;
        std::fs::write(&h_file_b, b"host clipboard beta")?;

        let format = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };
        let host = SessionHost::bind_dynamic("127.0.0.1:0".parse()?, false)?;
        let address = host.address()?;
        let ticket = Pairing::parse(&host.pairing_code())?;
        let hs = host_staging.clone();

        let (mut host_session, mut viewer) = tokio::try_join!(
            async {
                let pending = host.accept_pending().await?;
                pending.start_with_receive_dir(format, Some(hs)).await
            },
            ViewerSession::connect(address, ticket)
        )?;
        viewer.set_file_staging_dir(viewer_staging.clone());
        assert_eq!(viewer.file_staging_dir(), viewer_staging);

        // 1. Viewer -> Host clipboard batch
        let v_entries = vec![("from-viewer.txt".to_string(), v_file.clone())];
        viewer
            .aux_sender()
            .send_file_batch(FileTransferPurpose::Clipboard, &v_entries, |_, _, _, _| {})
            .await?;
        let host_got = match timeout(Duration::from_secs(3), host_session.next_input()).await?? {
            Some(HostInput::FileBatchReceived(batch)) => batch,
            other => panic!("expected host clipboard FileBatchReceived, got {other:?}"),
        };
        assert_eq!(host_got.purpose, FileTransferPurpose::Clipboard);
        assert!(
            host_got
                .staging_dir
                .starts_with(host_staging.join("clipboard"))
        );
        assert_eq!(
            std::fs::read(&host_got.paths[0])?,
            b"viewer clipboard payload"
        );

        // 2. Host -> Viewer multi-file clipboard batch
        let h_entries = vec![
            ("clip/a.txt".to_string(), h_file_a.clone()),
            ("clip/b.txt".to_string(), h_file_b.clone()),
        ];
        host_session
            .aux_sender()
            .send_file_batch(FileTransferPurpose::Clipboard, &h_entries, |_, _, _, _| {})
            .await?;
        let viewer_got = match timeout(Duration::from_secs(3), viewer.recv_aux()).await? {
            Some(SessionAuxiliary::FileBatchReceived(batch)) => batch,
            other => panic!("expected viewer clipboard FileBatchReceived, got {other:?}"),
        };
        assert_eq!(viewer_got.purpose, FileTransferPurpose::Clipboard);
        assert!(
            viewer_got
                .staging_dir
                .starts_with(viewer_staging.join("clipboard"))
        );
        assert_eq!(viewer_got.files.len(), 2);
        assert_eq!(
            viewer_got.top_level_paths(),
            vec![viewer_got.staging_dir.join("clip")]
        );
        assert_eq!(
            std::fs::read(&viewer_got.paths[0])?,
            b"host clipboard alpha"
        );
        assert_eq!(std::fs::read(&viewer_got.paths[1])?, b"host clipboard beta");

        // 3. Host -> Viewer Drop batch must be rejected by viewer.
        assert!(
            host_session
                .aux_sender()
                .send_file_batch(
                    FileTransferPurpose::Drop {
                        point: Some((0.5, 0.5))
                    },
                    &[("a.txt".to_string(), h_file_a.clone())],
                    |_, _, _, _| {},
                )
                .await
                .is_err()
        );

        viewer.disconnect().await;
        let _ = std::fs::remove_dir_all(&base);
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn view_only_and_raw_aux_file_batch_security_checks() -> Result<()> {
    timeout(Duration::from_secs(8), async {
        let base = unique_test_dir("remoters-batch-sec");
        let src_file = base.join("small.txt");
        let host_dir = base.join("host");
        let viewer_dir = base.join("viewer");
        std::fs::create_dir_all(&base)?;
        std::fs::write(&src_file, b"hello")?;

        let format = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };

        // Part A: View-only host rejects Viewer -> Host drop & clipboard batches,
        // while Host -> Viewer clipboard batch still succeeds.
        let ro_host = SessionHost::bind_dynamic("127.0.0.1:0".parse()?, true)?;
        let ro_addr = ro_host.address()?;
        let ro_ticket = Pairing::parse(&ro_host.pairing_code())?;
        let hd = host_dir.clone();
        let (ro_session, mut ro_viewer) = tokio::try_join!(
            async {
                let pending = ro_host.accept_pending().await?;
                pending.start_with_receive_dir(format, Some(hd)).await
            },
            ViewerSession::connect(ro_addr, ro_ticket)
        )?;
        ro_viewer.set_file_staging_dir(viewer_dir.clone());
        assert!(!ro_viewer.can_control());

        let one = vec![("small.txt".to_string(), src_file.clone())];
        assert!(
            ro_viewer
                .aux_sender()
                .send_file_batch(
                    FileTransferPurpose::Drop {
                        point: Some((0.5, 0.5))
                    },
                    &one,
                    |_, _, _, _| {}
                )
                .await
                .is_err()
        );
        assert!(
            ro_viewer
                .aux_sender()
                .send_file_batch(FileTransferPurpose::Clipboard, &one, |_, _, _, _| {})
                .await
                .is_err()
        );

        // Host -> Viewer clipboard files still work in view-only sessions (matching AUX_CLIPBOARD).
        ro_session
            .aux_sender()
            .send_file_batch(FileTransferPurpose::Clipboard, &one, |_, _, _, _| {})
            .await?;
        let got_cb = match timeout(Duration::from_secs(3), ro_viewer.recv_aux()).await? {
            Some(SessionAuxiliary::FileBatchReceived(batch)) => batch,
            other => panic!("expected viewer clipboard batch in view-only session, got {other:?}"),
        };
        assert_eq!(std::fs::read(&got_cb.paths[0])?, b"hello");
        ro_viewer.disconnect().await;

        // Part B: Interactive host rejects malformed raw AUX_FILE_BATCH streams with NACK [1].
        let rw_host = SessionHost::bind_dynamic("127.0.0.1:0".parse()?, false)?;
        let rw_addr = rw_host.address()?;
        let rw_ticket = Pairing::parse(&rw_host.pairing_code())?;
        let hd2 = host_dir.clone();
        let (_rw_session, rw_viewer) = tokio::try_join!(
            async {
                let pending = rw_host.accept_pending().await?;
                pending.start_with_receive_dir(format, Some(hd2)).await
            },
            ViewerSession::connect(rw_addr, rw_ticket)
        )?;

        // 1. Path traversal attempt ("../escape.txt")
        {
            let (mut send, mut recv) = rw_viewer.connection.open_bi().await?;
            let path = b"../escape.txt";
            let mut hdr = Vec::new();
            hdr.push(AUX_FILE_BATCH);
            hdr.push(2); // Clipboard
            hdr.extend_from_slice(&1001u64.to_be_bytes());
            hdr.extend_from_slice(&0u32.to_be_bytes());
            hdr.extend_from_slice(&1u32.to_be_bytes());
            hdr.extend_from_slice(&(path.len() as u16).to_be_bytes());
            hdr.extend_from_slice(path);
            hdr.extend_from_slice(&5u64.to_be_bytes());
            send.write_all(&hdr).await?;
            send.write_all(b"hello").await?;
            send.finish()?;
            let mut ack = [0u8; 1];
            timeout(Duration::from_secs(2), recv.read_exact(&mut ack)).await??;
            assert_eq!(ack[0], 1, "path traversal must NACK");
        }

        // 2. Out-of-range drop coordinate (1.5, 0.5)
        {
            let (mut send, mut recv) = rw_viewer.connection.open_bi().await?;
            let path = b"ok.txt";
            let mut hdr = Vec::new();
            hdr.push(AUX_FILE_BATCH);
            hdr.push(1); // Drop with coords
            hdr.extend_from_slice(&1002u64.to_be_bytes());
            hdr.extend_from_slice(&0u32.to_be_bytes());
            hdr.extend_from_slice(&1u32.to_be_bytes());
            hdr.extend_from_slice(&1.5f32.to_be_bytes());
            hdr.extend_from_slice(&0.5f32.to_be_bytes());
            hdr.extend_from_slice(&(path.len() as u16).to_be_bytes());
            hdr.extend_from_slice(path);
            hdr.extend_from_slice(&5u64.to_be_bytes());
            send.write_all(&hdr).await?;
            send.write_all(b"hello").await?;
            send.finish()?;
            let mut ack = [0u8; 1];
            timeout(Duration::from_secs(2), recv.read_exact(&mut ack)).await??;
            assert_eq!(ack[0], 1, "out-of-range drop coords must NACK");
        }

        // 3. Clipboard file claiming size > MAX_CLIPBOARD_FILES_TOTAL_BYTES
        {
            let (mut send, mut recv) = rw_viewer.connection.open_bi().await?;
            let path = b"huge.bin";
            let mut hdr = Vec::new();
            hdr.push(AUX_FILE_BATCH);
            hdr.push(2); // Clipboard
            hdr.extend_from_slice(&1003u64.to_be_bytes());
            hdr.extend_from_slice(&0u32.to_be_bytes());
            hdr.extend_from_slice(&1u32.to_be_bytes());
            hdr.extend_from_slice(&(path.len() as u16).to_be_bytes());
            hdr.extend_from_slice(path);
            hdr.extend_from_slice(&(MAX_CLIPBOARD_FILES_TOTAL_BYTES + 1).to_be_bytes());
            send.write_all(&hdr).await?;
            send.finish()?;
            let mut ack = [0u8; 1];
            timeout(Duration::from_secs(2), recv.read_exact(&mut ack)).await??;
            assert_eq!(ack[0], 1, "over-limit clipboard file must NACK");
        }

        // 4. Client-side send_file_batch rejects empty batch & over-count clipboard batch.
        assert!(
            rw_viewer
                .aux_sender()
                .send_file_batch(FileTransferPurpose::Clipboard, &[], |_, _, _, _| {})
                .await
                .is_err()
        );
        let too_many: Vec<(String, PathBuf)> = (0..=MAX_CLIPBOARD_FILES_COUNT)
            .map(|i| (format!("f{i}.txt"), src_file.clone()))
            .collect();
        assert!(
            rw_viewer
                .aux_sender()
                .send_file_batch(FileTransferPurpose::Clipboard, &too_many, |_, _, _, _| {})
                .await
                .is_err()
        );

        rw_viewer.disconnect().await;
        let _ = std::fs::remove_dir_all(&base);
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn quic_aux_static_frame_round_trips_and_rejects_viewer_to_host() -> Result<()> {
    assert_eq!(AUX_STATIC_FRAME, 10);
    let format = Format {
        codec: Codec::H264,
        width: 1920,
        height: 1080,
        frames_per_second: 60,
        hdr: false,
    };
    let host = SessionHost::bind_dynamic("127.0.0.1:0".parse()?, false)?;
    let address = host.address()?;
    let ticket = Pairing::parse(&host.pairing_code())?;
    let (host_session, mut viewer) = tokio::try_join!(
        async {
            let pending = host.accept_pending().await?;
            pending.start(format).await
        },
        ViewerSession::connect(address, ticket)
    )?;

    // Build a 128x64 RGB pattern and transmit as a generation-1 full patch over AUX_STATIC_FRAME=10.
    let mut rgb = Vec::with_capacity(128 * 64 * 3);
    for y in 0..64u8 {
        for x in 0..128u8 {
            rgb.extend_from_slice(&[x.wrapping_mul(2), y.wrapping_mul(4), x ^ y]);
        }
    }
    let qoi_rgb = crate::static_frame::encode_qoi_rgb(&rgb, 128, 64)?;
    let batch1 = StaticFrameBatch {
        generation: 1,
        frame_width: 128,
        frame_height: 64,
        patches: vec![StaticFramePatch {
            frame_width: 128,
            frame_height: 64,
            x: 0,
            y: 0,
            width: 128,
            height: 64,
            qoi_rgb,
        }],
    };
    host_session.send_static_frame(batch1.clone())?;

    let received1 = match timeout(Duration::from_secs(3), viewer.recv_aux()).await? {
        Some(SessionAuxiliary::StaticFrame(batch)) => batch,
        other => anyhow::bail!("Expected SessionAuxiliary::StaticFrame, got {other:?}"),
    };
    assert_eq!(received1, batch1);
    let decoded1 = crate::static_frame::decode_qoi_rgb(&received1.patches[0].qoi_rgb)?;
    assert_eq!(decoded1.pixels, rgb);

    // Send a second dirty-rect patch batch (generation 2) over the same persistent AUX_STATIC_FRAME stream.
    let dirty_rgb = vec![0x11, 0xEE, 0x77].repeat(32 * 16);
    let dirty_qoi = crate::static_frame::encode_qoi_rgb(&dirty_rgb, 32, 16)?;
    let batch2 = StaticFrameBatch {
        generation: 2,
        frame_width: 128,
        frame_height: 64,
        patches: vec![StaticFramePatch {
            frame_width: 128,
            frame_height: 64,
            x: 64,
            y: 32,
            width: 32,
            height: 16,
            qoi_rgb: dirty_qoi,
        }],
    };
    host_session
        .aux_sender()
        .send_static_frame(batch2.clone())?;
    let received2 = match timeout(Duration::from_secs(3), viewer.recv_aux()).await? {
        Some(SessionAuxiliary::StaticFrame(batch)) => batch,
        other => anyhow::bail!("Expected second SessionAuxiliary::StaticFrame, got {other:?}"),
    };
    assert_eq!(received2, batch2);

    // Viewer must not be allowed to inject AUX_STATIC_FRAME back to the host.
    assert!(
        viewer
            .aux_sender()
            .send_static_frame(batch2.clone())
            .is_err()
    );
    let (mut send, mut recv) = viewer.connection.open_bi().await?;
    let wire = batch2.encode()?;
    send.write_all(&[AUX_STATIC_FRAME]).await?;
    send.write_all(&(wire.len() as u32).to_be_bytes()).await?;
    send.write_all(&wire).await?;
    send.finish()?;
    let mut ack = [0u8; 1];
    timeout(Duration::from_secs(2), recv.read_exact(&mut ack)).await??;
    assert_eq!(
        ack[0], 1,
        "host must reject incoming AUX_STATIC_FRAME from viewer"
    );

    viewer.disconnect().await;
    Ok(())
}

#[tokio::test]
async fn quic_aux_ui_tree_roundtrip_and_rejection_paths() -> Result<()> {
    use std::sync::Arc;

    use crate::ui_tree::{
        MAX_UI_TREE_REQUEST_BYTES, UiNode, UiRect, UiTreeHandler, UiTreeRequest, UiTreeScope,
        UiTreeSnapshot,
    };

    assert_eq!(AUX_UI_TREE, 11);

    timeout(Duration::from_secs(15), async {
        let format = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };

        // 1. Happy path with installed handler + malformed/oversized wire rejection.
        let handler: UiTreeHandler = Arc::new(|req: UiTreeRequest| {
            Box::pin(async move {
                Ok(UiTreeSnapshot {
                    window_title: format!("Window ({:?})", req.scope),
                    process_name: "TestApp".into(),
                    screen_width: 1920,
                    screen_height: 1080,
                    supported: true,
                    error: None,
                    nodes: vec![UiNode {
                        id: 1,
                        role: "button".into(),
                        name: "Continue".into(),
                        value: None,
                        bounds: UiRect {
                            x: 100.0,
                            y: 200.0,
                            width: 120.0,
                            height: 40.0,
                        },
                        enabled: true,
                        focused: true,
                        interactive: true,
                    }],
                })
            })
        });

        let host = SessionHost::bind(
            std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 0),
            format,
            false,
        )?
        .with_ui_tree_handler(Some(handler));
        let addr = host.address()?;
        let pairing = Pairing::parse(&host.pairing_code())?;

        let (host_res, viewer_res) =
            tokio::join!(host.accept(), ViewerSession::connect(addr, pairing));
        let host_session = host_res?;
        let viewer = viewer_res?;

        let snap = viewer
            .request_ui_tree(UiTreeRequest {
                scope: UiTreeScope::FocusedWindow,
                interactive_only: true,
                max_depth: 8,
                max_nodes: 64,
            })
            .await?;
        assert_eq!(snap.window_title, "Window (FocusedWindow)");
        assert_eq!(snap.process_name, "TestApp");
        assert_eq!(snap.nodes.len(), 1);
        assert_eq!(snap.nodes[0].name, "Continue");

        // Malformed JSON payload over AUX_UI_TREE must receive status=1 error.
        {
            let (mut send, mut recv) = viewer.connection.open_bi().await?;
            let bad_json = b"{not-json";
            let mut hdr = [0u8; 5];
            hdr[0] = AUX_UI_TREE;
            hdr[1..5].copy_from_slice(&(bad_json.len() as u32).to_be_bytes());
            send.write_all(&hdr).await?;
            send.write_all(bad_json).await?;
            send.finish()?;
            let mut resp = [0u8; 5];
            timeout(Duration::from_secs(2), recv.read_exact(&mut resp)).await??;
            assert_eq!(
                resp[0], 1,
                "malformed UI tree JSON must return error status"
            );
        }

        // Oversized request length over AUX_UI_TREE must receive status=1 error without hanging.
        {
            let (mut send, mut recv) = viewer.connection.open_bi().await?;
            let mut hdr = [0u8; 5];
            hdr[0] = AUX_UI_TREE;
            hdr[1..5].copy_from_slice(&((MAX_UI_TREE_REQUEST_BYTES + 1) as u32).to_be_bytes());
            send.write_all(&hdr).await?;
            send.finish()?;
            let mut resp = [0u8; 5];
            timeout(Duration::from_secs(2), recv.read_exact(&mut resp)).await??;
            assert_eq!(
                resp[0], 1,
                "oversized UI tree request must return error status"
            );
        }

        // Disconnecting host makes subsequent request_ui_tree fail cleanly.
        drop(host_session);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            viewer
                .request_ui_tree(UiTreeRequest::default())
                .await
                .is_err(),
            "request_ui_tree must fail when host is disconnected"
        );
        viewer.disconnect().await;

        // 2. Host without UI tree handler cleanly returns error.
        let host_no_handler = SessionHost::bind(
            std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 0),
            format,
            true,
        )?;
        let addr2 = host_no_handler.address()?;
        let pairing2 = Pairing::parse(&host_no_handler.pairing_code())?;
        let (host2_res, viewer2_res) = tokio::join!(
            host_no_handler.accept(),
            ViewerSession::connect(addr2, pairing2)
        );
        let _host2 = host2_res?;
        let viewer2 = viewer2_res?;
        let err = viewer2
            .request_ui_tree(UiTreeRequest::default())
            .await
            .expect_err("host without handler must return error");
        assert!(
            err.to_string().contains("not supported"),
            "unexpected error: {err}"
        );
        viewer2.disconnect().await;

        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[test]
fn aux_lz4_clipboard_and_file_chunk_adaptive_policies() {
    assert_eq!(AUX_CLIPBOARD_LZ4, 14);
    assert_eq!(AUX_FILE_BATCH_LZ4, 15);
    assert_eq!(CAP_AUX_LZ4, 1);

    // 1) Clipboard text adaptive policy.
    let small_text = "a".repeat(AUX_CLIPBOARD_LZ4_THRESHOLD_BYTES);
    assert!(matches!(
        encode_clipboard_text_wire(&small_text, true),
        ClipboardWirePayload::Raw(_)
    ));

    let large_text =
        "fn remote_desktop_frame_pipeline() { /* lossless adaptive lz4 */ }\n".repeat(1024);
    assert!(large_text.len() > AUX_CLIPBOARD_LZ4_THRESHOLD_BYTES);
    match encode_clipboard_text_wire(&large_text, true) {
        ClipboardWirePayload::Lz4 {
            compressed,
            uncompressed_len,
        } => {
            assert_eq!(uncompressed_len, large_text.len());
            assert!(
                4 + compressed.len() < large_text.len(),
                "LZ4 clipboard must strictly shrink wire size"
            );
            let round_trip = lz4_flex::block::decompress(&compressed, uncompressed_len).unwrap();
            assert_eq!(round_trip, large_text.as_bytes());
        }
        ClipboardWirePayload::Raw(_) => {
            panic!("expected large compressible clipboard text to use LZ4");
        }
    }
    // Legacy peer (peer_supports_aux_lz4 == false) always uses Raw.
    assert!(matches!(
        encode_clipboard_text_wire(&large_text, false),
        ClipboardWirePayload::Raw(_)
    ));

    // Large high-entropy ASCII text must bypass LZ4 (ZFS-style zero bloat).
    let mut seed = 0x517c_c1b7_2722_0a95u64;
    let mut next_u8 = || -> u8 {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as u8
    };
    let random_ascii: String = (0..16 * 1024)
        .map(|_| (33u8 + (next_u8() % 94)) as char)
        .collect();
    assert!(matches!(
        encode_clipboard_text_wire(&random_ascii, true),
        ClipboardWirePayload::Raw(_)
    ));

    // 2) Already-compressed extension skip list (case-insensitive).
    for ext in [
        "bundle.zip",
        "ARCHIVE.ZIP",
        "data.7z",
        "pack.rar",
        "logs.tar.gz",
        "a.bz2",
        "b.xz",
        "c.zst",
        "app.dmg",
        "app.apk",
        "app.ipa",
        "pkg.deb",
        "clip.mp4",
        "CLIP.MP4",
        "movie.mkv",
        "cap.mov",
        "vid.webm",
        "song.mp3",
        "track.aac",
        "voice.opus",
        "lossless.flac",
        "photo.jpg",
        "photo.jpeg",
        "shot.png",
        "img.webp",
        "hdr.avif",
        "anim.gif",
        "ios.heic",
        "doc.pdf",
        "font.woff2",
    ] {
        assert!(
            has_already_compressed_extension(ext),
            "expected {ext} to skip LZ4"
        );
    }
    for plain in [
        "main.rs",
        "config.json",
        "notes.txt",
        "payload.bin",
        "Makefile",
    ] {
        assert!(
            !has_already_compressed_extension(plain),
            "expected {plain} to be eligible for LZ4"
        );
    }

    // 3) AdaptiveFileChunkEncoder: compressible source vs known-compressed vs early-abort binary.
    let text_chunk = b"pub struct StaticFrameBatch { pub generation: u64 }\n"
        .repeat(AUX_FILE_CHUNK_SIZE / 52 + 1)[..AUX_FILE_CHUNK_SIZE]
        .to_vec();
    let mut text_enc = AdaptiveFileChunkEncoder::new("src/static_frame.rs");
    for _ in 0..4 {
        assert!(matches!(
            text_enc.encode_chunk(&text_chunk),
            EncodedFileChunk::Lz4 { .. }
        ));
    }
    assert!(!text_enc.is_bypassed());
    assert_eq!(text_enc.lz4_attempts, 4);
    assert_eq!(text_enc.lz4_emitted, 4);
    assert_eq!(text_enc.raw_emitted, 0);

    // Known-compressed extension (.zip / .mp4): 0 calls to lz4_flex::block::compress.
    for path in ["backup.zip", "recording.MP4"] {
        let mut skip_enc = AdaptiveFileChunkEncoder::new(path);
        assert!(skip_enc.is_bypassed());
        for _ in 0..4 {
            assert!(matches!(
                skip_enc.encode_chunk(&text_chunk),
                EncodedFileChunk::Raw {
                    len
                } if len == AUX_FILE_CHUNK_SIZE
            ));
        }
        assert_eq!(skip_enc.lz4_attempts, 0);
        assert_eq!(skip_enc.lz4_emitted, 0);
        assert_eq!(skip_enc.raw_emitted, 4);
    }

    // Unknown random binary: first 2 chunks fail >=5% compression -> ZFS early-abort marks rest raw.
    let mut bin_enc = AdaptiveFileChunkEncoder::new("encrypted.bin");
    for _ in 0..5 {
        let random_chunk: Vec<u8> = (0..AUX_FILE_CHUNK_SIZE).map(|_| next_u8()).collect();
        assert!(matches!(
            bin_enc.encode_chunk(&random_chunk),
            EncodedFileChunk::Raw {
                len
            } if len == AUX_FILE_CHUNK_SIZE
        ));
    }
    assert!(bin_enc.is_bypassed());
    assert_eq!(
        bin_enc.lz4_attempts, 2,
        "early abort must stop calling LZ4 after 2 consecutive incompressible chunks"
    );
    assert_eq!(bin_enc.lz4_emitted, 0);
    assert_eq!(bin_enc.raw_emitted, 5);
}

#[tokio::test]
async fn quic_aux_lz4_clipboard_and_file_batch_round_trips_and_zip_bomb_guards() -> Result<()> {
    let format = Format {
        codec: Codec::H264,
        width: 1280,
        height: 720,
        frames_per_second: 60,
        hdr: false,
    };
    let nonce = next_file_batch_id();
    let root = std::env::temp_dir().join(format!("remoters-aux-lz4-test-{nonce}"));
    let src_dir = root.join("src");
    let host_stage = root.join("host_stage");
    let viewer_stage = root.join("viewer_stage");
    std::fs::create_dir_all(&src_dir)?;
    std::fs::create_dir_all(&host_stage)?;
    std::fs::create_dir_all(&viewer_stage)?;

    let result = async {
        let host = SessionHost::bind_dynamic("127.0.0.1:0".parse()?, false)?;
        let address = host.address()?;
        let ticket = Pairing::parse(&host.pairing_code())?;
        let host_stage_clone = host_stage.clone();
        let (mut host_session, mut viewer) = tokio::try_join!(
            async {
                let pending = host.accept_pending().await?;
                pending
                    .with_file_staging_dir(Some(host_stage_clone))
                    .start(format)
                    .await
            },
            ViewerSession::connect(address, ticket)
        )?;
        viewer.set_file_staging_dir(viewer_stage.clone());

        assert!(
            viewer.peer_supports_aux_lz4(),
            "v0.4 viewer must negotiate CAP_AUX_LZ4 with v0.4 host"
        );
        assert!(
            host_session.peer_supports_aux_lz4(),
            "v0.4 host must negotiate CAP_AUX_LZ4 with v0.4 viewer"
        );

        // 1) Large (>4 KiB) compressible clipboard text round-trips in both directions via LZ4.
        let large_text =
            "const REMOTERS_LZ4_CLIPBOARD_LINE: &str = \"fast lossless sync\";\n".repeat(1024);
        viewer
            .aux_sender()
            .send_clipboard(&ClipboardData::Text(large_text.clone()))
            .await?;
        let host_clip = timeout(Duration::from_secs(3), host_session.next_input()).await??;
        assert!(matches!(
            host_clip,
            Some(HostInput::Clipboard(ClipboardData::Text(ref t))) if t == &large_text
        ));

        host_session
            .aux_sender()
            .send_clipboard(&ClipboardData::Text(large_text.clone()))
            .await?;
        let viewer_clip = timeout(Duration::from_secs(3), viewer.recv_aux()).await?;
        assert!(matches!(
            viewer_clip,
            Some(SessionAuxiliary::Clipboard(ClipboardData::Text(ref t))) if t == &large_text
        ));

        // Small clipboard text bypasses LZ4 cleanly.
        viewer
            .aux_sender()
            .send_clipboard(&ClipboardData::Text("short".into()))
            .await?;
        let host_short = timeout(Duration::from_secs(3), host_session.next_input()).await??;
        assert!(matches!(
            host_short,
            Some(HostInput::Clipboard(ClipboardData::Text(ref t))) if t == "short"
        ));

        // 2) Clipboard zip-bomb rejection (uncompressed_len > MAX_CLIPBOARD_TEXT_BYTES & u32::MAX).
        for bomb_len in [(MAX_CLIPBOARD_TEXT_BYTES + 1) as u32, u32::MAX] {
            let (mut send, mut recv) = viewer.connection.open_bi().await?;
            let mut hdr = [0u8; 10];
            hdr[0] = AUX_CLIPBOARD_LZ4;
            hdr[1] = 0;
            hdr[2..6].copy_from_slice(&4u32.to_be_bytes());
            hdr[6..10].copy_from_slice(&bomb_len.to_be_bytes());
            send.write_all(&hdr).await?;
            send.write_all(&[0u8; 4]).await?;
            send.finish()?;
            let mut ack = [0u8; 1];
            timeout(Duration::from_secs(2), recv.read_exact(&mut ack)).await??;
            assert_eq!(
                ack[0], 1,
                "clipboard zip-bomb uncompressed_len={bomb_len} must be rejected with NACK"
            );
        }

        // 3) AUX_FILE_BATCH_LZ4 end-to-end with compressible source, .zip skip, and random early-abort.
        let src_text_bytes =
            b"// Remoters v0.4.0 adaptive LZ4 file batch transfer test payload\n".repeat(6200); // ~403 KiB (> 3 chunks)
        let zip_bytes = b"PK\x03\x04fake-zip-stream-compressible-pattern".repeat(7500); // ~300 KiB (.zip skips LZ4)
        let mut seed = 0xdead_beef_1234_5678u64;
        let random_bytes: Vec<u8> = (0..AUX_FILE_CHUNK_SIZE * 4 + 1234)
            .map(|_| {
                seed = seed
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (seed >> 33) as u8
            })
            .collect();

        let text_path = src_dir.join("large.rs");
        let zip_path = src_dir.join("archive.zip");
        let bin_path = src_dir.join("random.bin");
        std::fs::write(&text_path, &src_text_bytes)?;
        std::fs::write(&zip_path, &zip_bytes)?;
        std::fs::write(&bin_path, &random_bytes)?;

        let batch_files = vec![
            ("nested/large.rs".to_owned(), text_path),
            ("archive.zip".to_owned(), zip_path),
            ("random.bin".to_owned(), bin_path),
        ];
        viewer
            .aux_sender()
            .send_file_batch(
                FileTransferPurpose::Drop {
                    point: Some((0.5, 0.25)),
                },
                &batch_files,
                |_, _, _, _| {},
            )
            .await?;

        let received_batch =
            match timeout(Duration::from_secs(5), host_session.next_input()).await?? {
                Some(HostInput::FileBatchReceived(batch)) => batch,
                other => anyhow::bail!("Expected FileBatchReceived, got {other:?}"),
            };
        assert_eq!(received_batch.files.len(), 3);
        assert_eq!(
            std::fs::read(&received_batch.files[0].saved_path)?,
            src_text_bytes
        );
        assert_eq!(
            std::fs::read(&received_batch.files[1].saved_path)?,
            zip_bytes
        );
        assert_eq!(
            std::fs::read(&received_batch.files[2].saved_path)?,
            random_bytes
        );

        // 4) AUX_FILE_BATCH_LZ4 zip-bomb guard: uncompressed_len > AUX_FILE_CHUNK_SIZE & u32::MAX.
        for bomb_chunk_len in [(AUX_FILE_CHUNK_SIZE + 1) as u32, u32::MAX] {
            let (mut send, mut recv) = viewer.connection.open_bi().await?;
            let path = b"bomb.txt";
            let mut hdr = Vec::new();
            hdr.push(AUX_FILE_BATCH_LZ4);
            hdr.push(0); // Drop no point
            hdr.extend_from_slice(&next_file_batch_id().to_be_bytes());
            hdr.extend_from_slice(&0u32.to_be_bytes());
            hdr.extend_from_slice(&1u32.to_be_bytes());
            hdr.extend_from_slice(&(path.len() as u16).to_be_bytes());
            hdr.extend_from_slice(path);
            hdr.extend_from_slice(&(AUX_FILE_CHUNK_SIZE as u64 * 2).to_be_bytes());
            // Malicious LZ4 chunk header claiming oversized uncompressed_len
            hdr.push(FILE_CHUNK_FLAG_LZ4);
            hdr.extend_from_slice(&4u32.to_be_bytes()); // wire_len = 4
            hdr.extend_from_slice(&bomb_chunk_len.to_be_bytes());
            hdr.extend_from_slice(&[0u8; 4]);
            send.write_all(&hdr).await?;
            send.finish()?;
            let mut ack = [0u8; 1];
            timeout(Duration::from_secs(2), recv.read_exact(&mut ack)).await??;
            assert_eq!(
                ack[0], 1,
                "file chunk zip-bomb uncompressed_len={bomb_chunk_len} must be rejected with NACK"
            );
        }

        viewer.disconnect().await;
        Ok::<_, anyhow::Error>(())
    }
    .await;

    let _ = std::fs::remove_dir_all(&root);
    result
}

#[tokio::test]
async fn quic_aux_lz4_legacy_v03_peer_fallback() -> Result<()> {
    let format = Format {
        codec: Codec::H264,
        width: 1280,
        height: 720,
        frames_per_second: 60,
        hdr: false,
    };
    let nonce = next_file_batch_id();
    let root = std::env::temp_dir().join(format!("remoters-aux-lz4-legacy-{nonce}"));
    let src_dir = root.join("src");
    let host_stage = root.join("host_stage");
    std::fs::create_dir_all(&src_dir)?;
    std::fs::create_dir_all(&host_stage)?;

    let result = async {
        // Simulate a legacy v0.3.0 host that omits HANDSHAKE_CAPS_MAGIC on reply.
        let host = SessionHost::bind_dynamic("127.0.0.1:0".parse()?, false)?;
        let address = host.address()?;
        let ticket = Pairing::parse(&host.pairing_code())?;
        let host_stage_clone = host_stage.clone();
        let (mut host_session, mut viewer) = tokio::try_join!(
            async {
                let pending = host.accept_pending().await?;
                pending
                    .with_skip_handshake_caps_for_test(true)
                    .with_file_staging_dir(Some(host_stage_clone))
                    .start(format)
                    .await
            },
            ViewerSession::connect(address, ticket)
        )?;

        assert!(
            !viewer.peer_supports_aux_lz4(),
            "viewer connected to legacy v0.3.0 host must disable CAP_AUX_LZ4"
        );
        assert!(
            !host_session.peer_supports_aux_lz4(),
            "legacy host simulation must stay at peer_supports_aux_lz4 == false"
        );

        // Large clipboard (>4 KiB) still round-trips via legacy uncompressed AUX_CLIPBOARD = 1.
        let large_text = "legacy-v030-clipboard-fallback-text\n".repeat(400);
        viewer
            .aux_sender()
            .send_clipboard(&ClipboardData::Text(large_text.clone()))
            .await?;
        let host_clip = timeout(Duration::from_secs(3), host_session.next_input()).await??;
        assert!(matches!(
            host_clip,
            Some(HostInput::Clipboard(ClipboardData::Text(ref t))) if t == &large_text
        ));

        host_session
            .aux_sender()
            .send_clipboard(&ClipboardData::Text(large_text.clone()))
            .await?;
        let viewer_clip = timeout(Duration::from_secs(3), viewer.recv_aux()).await?;
        assert!(matches!(
            viewer_clip,
            Some(SessionAuxiliary::Clipboard(ClipboardData::Text(ref t))) if t == &large_text
        ));

        // File batch still round-trips via legacy uncompressed AUX_FILE_BATCH = 9.
        let src_bytes = b"legacy v0.3.0 file batch fallback content\n".repeat(5000);
        let src_path = src_dir.join("legacy.txt");
        std::fs::write(&src_path, &src_bytes)?;
        viewer
            .aux_sender()
            .send_file_batch(
                FileTransferPurpose::Drop { point: None },
                &[("legacy.txt".to_owned(), src_path)],
                |_, _, _, _| {},
            )
            .await?;
        let received = match timeout(Duration::from_secs(5), host_session.next_input()).await?? {
            Some(HostInput::FileBatchReceived(batch)) => batch,
            other => anyhow::bail!("Expected FileBatchReceived, got {other:?}"),
        };
        assert_eq!(received.files.len(), 1);
        assert_eq!(std::fs::read(&received.files[0].saved_path)?, src_bytes);

        // Also test dynamic peer_supports_aux_lz4 == false override via AuxSender.
        viewer.aux_sender().set_peer_aux_caps_for_test(0);
        assert!(!viewer.aux_sender().peer_supports_aux_lz4());

        viewer.disconnect().await;
        Ok::<_, anyhow::Error>(())
    }
    .await;

    let _ = std::fs::remove_dir_all(&root);
    result
}

#[tokio::test]
async fn quic_aux_coherence_roundtrip_and_view_only_enforcement() -> Result<()> {
    use super::aux_stream::{AUX_COHERENCE, COHERENCE_DIR_VIEWER_CMD};
    use crate::coherence::{
        CoherenceAppEntry, CoherenceHostEvent, CoherenceViewerCommand, CoherenceWindowDescriptor,
        CoherenceWindowRect, CoherenceWindowState, MAX_COHERENCE_MSG_BYTES,
    };

    timeout(Duration::from_secs(10), async {
        let format = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };

        // 1. Full-control session: bidirectional viewer commands + host events round-trip cleanly.
        let host = SessionHost::bind(
            std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 0),
            format,
            false,
        )?;
        let addr = host.address()?;
        let pairing = Pairing::parse(&host.pairing_code())?;
        let (host_res, viewer_res) =
            tokio::join!(host.accept(), ViewerSession::connect(addr, pairing));
        let mut host_session = host_res?;
        let mut viewer = viewer_res?;

        let commands = vec![
            CoherenceViewerCommand::SetMode { enabled: true },
            CoherenceViewerCommand::ListApps,
            CoherenceViewerCommand::FocusWindow { window_id: 101 },
            CoherenceViewerCommand::MoveResizeWindow {
                window_id: 101,
                bounds: CoherenceWindowRect {
                    x: 100,
                    y: 60,
                    width: 1200,
                    height: 800,
                },
            },
            CoherenceViewerCommand::SetWindowState {
                window_id: 101,
                state: CoherenceWindowState::Maximized,
            },
            CoherenceViewerCommand::CloseWindow { window_id: 101 },
            CoherenceViewerCommand::LaunchApp {
                app_id: "app:terminal".into(),
            },
        ];

        for expected in commands {
            viewer.send_coherence_command(&expected).await?;
            let got = timeout(Duration::from_secs(2), host_session.next_input())
                .await??
                .expect("host input");
            match got {
                HostInput::Coherence(cmd) => assert_eq!(cmd, expected),
                other => panic!("expected HostInput::Coherence, got {other:?}"),
            }
        }

        let host_events = vec![
            CoherenceHostEvent::ModeChanged { enabled: true },
            CoherenceHostEvent::Snapshot {
                generation: 1,
                screen_width: 1920,
                screen_height: 1080,
                atlas_width: None,
                atlas_height: None,
                windows: vec![CoherenceWindowDescriptor {
                    window_id: 101,
                    owner_id: None,
                    pid: 4242,
                    title: "Editor".into(),
                    app_name: "Code".into(),
                    bounds: CoherenceWindowRect {
                        x: 100,
                        y: 60,
                        width: 1200,
                        height: 800,
                    },
                    atlas_rect: None,
                    z_order: 0,
                    state: CoherenceWindowState::Normal,
                    is_popup: false,
                    is_focused: true,
                }],
            },
            CoherenceHostEvent::AppsList {
                apps: vec![CoherenceAppEntry {
                    id: "app:terminal".into(),
                    name: "Terminal".into(),
                    exec_hint: "wt.exe".into(),
                }],
            },
        ];

        for expected in host_events {
            host_session.send_coherence_event(&expected).await?;
            let got = timeout(Duration::from_secs(2), viewer.recv_aux())
                .await?
                .expect("viewer aux");
            match got {
                SessionAuxiliary::CoherenceEvent(ev) => assert_eq!(ev, expected),
                other => panic!("expected SessionAuxiliary::CoherenceEvent, got {other:?}"),
            }
        }

        // Oversized payload length on AUX_COHERENCE = 12 must be rejected cleanly with ack=1.
        {
            let (mut send, mut recv) = viewer.connection.open_bi().await?;
            let mut hdr = [0u8; 6];
            hdr[0] = AUX_COHERENCE;
            hdr[1] = COHERENCE_DIR_VIEWER_CMD;
            hdr[2..6].copy_from_slice(&((MAX_COHERENCE_MSG_BYTES + 1) as u32).to_be_bytes());
            send.write_all(&hdr).await?;
            send.finish()?;
            let mut ack = [0u8; 1];
            timeout(Duration::from_secs(2), recv.read_exact(&mut ack)).await??;
            assert_eq!(ack[0], 1, "oversized coherence message must return ack=1");
        }

        viewer.disconnect().await;

        // 2. View-only session: non-mutating SetMode/ListApps allowed; all 5 mutating commands rejected!
        let vo_host = SessionHost::bind(
            std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 0),
            format,
            true,
        )?;
        let vo_addr = vo_host.address()?;
        let vo_pairing = Pairing::parse(&vo_host.pairing_code())?;
        let (vo_host_res, vo_viewer_res) = tokio::join!(
            vo_host.accept(),
            ViewerSession::connect(vo_addr, vo_pairing)
        );
        let mut vo_host_session = vo_host_res?;
        let vo_viewer = vo_viewer_res?;
        assert!(!vo_viewer.can_control());

        // Non-mutating commands succeed on view-only session.
        vo_viewer
            .send_coherence_command(&CoherenceViewerCommand::SetMode { enabled: true })
            .await?;
        let got_mode = timeout(Duration::from_secs(2), vo_host_session.next_input())
            .await??
            .expect("SetMode in view-only");
        assert!(matches!(
            got_mode,
            HostInput::Coherence(CoherenceViewerCommand::SetMode { enabled: true })
        ));

        vo_viewer
            .send_coherence_command(&CoherenceViewerCommand::ListApps)
            .await?;
        let got_apps = timeout(Duration::from_secs(2), vo_host_session.next_input())
            .await??
            .expect("ListApps in view-only");
        assert!(matches!(
            got_apps,
            HostInput::Coherence(CoherenceViewerCommand::ListApps)
        ));

        // All 5 mutating commands must be rejected over AUX_COHERENCE = 12.
        let forbidden = [
            CoherenceViewerCommand::FocusWindow { window_id: 1 },
            CoherenceViewerCommand::MoveResizeWindow {
                window_id: 1,
                bounds: CoherenceWindowRect {
                    x: 10,
                    y: 20,
                    width: 640,
                    height: 480,
                },
            },
            CoherenceViewerCommand::SetWindowState {
                window_id: 1,
                state: CoherenceWindowState::Minimized,
            },
            CoherenceViewerCommand::CloseWindow { window_id: 1 },
            CoherenceViewerCommand::LaunchApp {
                app_id: "app:calc".into(),
            },
        ];
        for cmd in &forbidden {
            assert!(
                vo_viewer.send_coherence_command(cmd).await.is_err(),
                "view-only peer must be rejected for {cmd:?}"
            );
        }

        vo_viewer.disconnect().await;
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn quic_aux_kvm_roundtrip_and_view_only_rejection() -> Result<()> {
    use crate::kvm::{KvmControlMessage, ScreenEdge, SidecarDisplaySpec};
    use crate::session::quic::aux_stream::AUX_KVM;

    assert_eq!(AUX_KVM, 13);

    timeout(Duration::from_secs(15), async {
        let format = Format {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: false,
        };

        // 1. Full-control session: bidirectional AUX_KVM round-trip succeeds.
        let host = SessionHost::bind(
            std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 0),
            format,
            false,
        )?;
        let addr = host.address()?;
        let pairing = Pairing::parse(&host.pairing_code())?;
        let (host_res, viewer_res) =
            tokio::join!(host.accept(), ViewerSession::connect(addr, pairing));
        let (host_video, mut host_inputs) = host_res?.split();
        let mut viewer = viewer_res?;

        let spec = SidecarDisplaySpec {
            width: 2560,
            height: 1600,
            scale_factor_x100: 200,
            refresh_hz: 60,
            placement: ScreenEdge::Right,
        };
        let req = KvmControlMessage::SidecarRequest(spec);
        viewer.send_kvm(&req).await?;
        match timeout(Duration::from_secs(3), host_inputs.next_input()).await?? {
            Some(HostInput::Kvm(actual)) => assert_eq!(actual, req),
            other => anyhow::bail!("Expected HostInput::Kvm(SidecarRequest), got {other:?}"),
        }

        let ack = KvmControlMessage::SidecarAck {
            ok: true,
            display_id: Some("sidecar-virtual-1".to_owned()),
            message: None,
        };
        host_video.send_kvm(&ack).await?;
        match timeout(Duration::from_secs(3), viewer.recv_aux()).await? {
            Some(SessionAuxiliary::Kvm(actual)) => assert_eq!(actual, ack),
            other => anyhow::bail!("Expected SessionAuxiliary::Kvm(SidecarAck), got {other:?}"),
        }

        let enter = KvmControlMessage::EnterEdge {
            entry_edge: ScreenEdge::Left,
            normalized_pos: 0.375,
        };
        viewer.send_kvm(&enter).await?;
        match timeout(Duration::from_secs(3), host_inputs.next_input()).await?? {
            Some(HostInput::Kvm(actual)) => assert_eq!(actual, enter),
            other => anyhow::bail!("Expected HostInput::Kvm(EnterEdge), got {other:?}"),
        }

        let leave = KvmControlMessage::LeaveEdge {
            exit_edge: ScreenEdge::Right,
            normalized_pos: 0.625,
        };
        viewer.send_kvm(&leave).await?;
        match timeout(Duration::from_secs(3), host_inputs.next_input()).await?? {
            Some(HostInput::Kvm(actual)) => assert_eq!(actual, leave),
            other => anyhow::bail!("Expected HostInput::Kvm(LeaveEdge), got {other:?}"),
        }

        viewer.send_kvm(&KvmControlMessage::EdgePing).await?;
        match timeout(Duration::from_secs(3), host_inputs.next_input()).await?? {
            Some(HostInput::Kvm(KvmControlMessage::EdgePing)) => {}
            other => anyhow::bail!("Expected EdgePing, got {other:?}"),
        }
        host_video.send_kvm(&KvmControlMessage::EdgePong).await?;
        match timeout(Duration::from_secs(3), viewer.recv_aux()).await? {
            Some(SessionAuxiliary::Kvm(KvmControlMessage::EdgePong)) => {}
            other => anyhow::bail!("Expected EdgePong, got {other:?}"),
        }

        viewer.disconnect().await;

        // 2. View-only host MUST reject mutating KVM/Sidecar control messages while still
        // allowing non-mutating EdgePing probes.
        let view_only_host = SessionHost::bind(
            std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 0),
            format,
            true,
        )?;
        let addr_vo = view_only_host.address()?;
        let pairing_vo = Pairing::parse(&view_only_host.pairing_code())?;
        let (vo_host_res, vo_viewer_res) = tokio::join!(
            view_only_host.accept(),
            ViewerSession::connect(addr_vo, pairing_vo)
        );
        let (_vo_video, mut vo_inputs) = vo_host_res?.split();
        let vo_viewer = vo_viewer_res?;

        assert!(
            vo_viewer.send_kvm(&req).await.is_err(),
            "view-only host must reject SidecarRequest"
        );
        assert!(
            vo_viewer.send_kvm(&enter).await.is_err(),
            "view-only host must reject EnterEdge"
        );
        assert!(
            vo_viewer.send_kvm(&leave).await.is_err(),
            "view-only host must reject LeaveEdge"
        );
        vo_viewer.send_kvm(&KvmControlMessage::EdgePing).await?;
        match timeout(Duration::from_secs(3), vo_inputs.next_input()).await?? {
            Some(HostInput::Kvm(KvmControlMessage::EdgePing)) => {}
            other => anyhow::bail!("Expected EdgePing on view-only session, got {other:?}"),
        }
        vo_viewer.disconnect().await;

        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[tokio::test]
async fn quic_input_only_zero_video_session_mode() -> Result<()> {
    use crate::kvm::{KvmControlMessage, ScreenEdge};

    timeout(Duration::from_secs(15), async {
        let host = SessionHost::bind_dynamic(
            std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 0),
            false,
        )?;
        let addr = host.address()?;
        let pairing = Pairing::parse(&host.pairing_code())?;

        let host_fut = async {
            let pending = host.accept_pending().await?;
            assert!(
                pending.is_input_only(),
                "pending session must report input_only=true"
            );
            pending.start_input_only(None, None).await
        };
        let viewer_fut = ViewerSession::connect_with_options(
            addr,
            pairing,
            StreamPreference::default(),
            ViewerConnectOptions { input_only: true },
        );
        let (host_res, viewer_res) = tokio::join!(host_fut, viewer_fut);
        let host_session = host_res?;
        let mut viewer = viewer_res?;

        assert!(host_session.is_input_only());
        assert!(viewer.is_input_only());
        assert!(viewer.can_control());
        assert!(!viewer.udp_video_active());
        assert!(viewer.take_audio_receiver().is_none());

        let (mut host_video, mut host_inputs) = host_session.split();
        assert!(!host_video.udp_video_active());

        // Sending video in input_only mode must be a zero-bandwidth no-op.
        let sample_au = AccessUnit::from_annex_b(
            Codec::H264,
            1,
            bytes::Bytes::from_static(&[0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x65, 0x88]),
        )?;
        assert!(
            !host_video.send(&sample_au).await?,
            "input_only host must not transmit video access units"
        );
        assert_eq!(host_video.quic_video_datagrams_sent(), 0);
        assert_eq!(host_video.udp_video_packets_sent(), 0);
        assert!(
            viewer.recv().await?.is_none(),
            "input_only viewer must not spawn a video receiver"
        );

        // Input, clipboard, and KVM control must all work cleanly with zero video.
        let click = crate::Input::Button {
            button: crate::Button::Left,
            down: true,
            at: crate::Point { x: 32768, y: 32768 },
        };
        viewer.input(click.clone()).await?;
        match timeout(Duration::from_secs(3), host_inputs.next_input()).await?? {
            Some(HostInput::Remote(actual)) => assert_eq!(actual, click),
            other => anyhow::bail!("Expected HostInput::Remote, got {other:?}"),
        }

        let clip = ClipboardData::Text("soft-kvm-clipboard".to_owned());
        viewer.aux_sender().send_clipboard(&clip).await?;
        match timeout(Duration::from_secs(3), host_inputs.next_input()).await?? {
            Some(HostInput::Clipboard(actual)) => assert_eq!(actual, clip),
            other => anyhow::bail!("Expected HostInput::Clipboard, got {other:?}"),
        }

        let enter = KvmControlMessage::EnterEdge {
            entry_edge: ScreenEdge::Right,
            normalized_pos: 0.5,
        };
        viewer.send_kvm(&enter).await?;
        match timeout(Duration::from_secs(3), host_inputs.next_input()).await?? {
            Some(HostInput::Kvm(actual)) => assert_eq!(actual, enter),
            other => anyhow::bail!("Expected HostInput::Kvm(EnterEdge), got {other:?}"),
        }

        viewer.disconnect().await;
        Ok::<_, anyhow::Error>(())
    })
    .await?
}
#[test]
fn frame_latency_meta_roundtrips_codec_and_hdr_with_rfi_isolation() {
    use super::protocol::{
        RFI_STREAM_LATENCY_FLAG, decode_frame_latency_meta, encode_frame_latency_meta,
    };

    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        for hdr in [false, true] {
            let word = encode_frame_latency_meta(12_345, codec, hdr, true);
            assert_eq!(word & RFI_STREAM_LATENCY_FLAG, 0);
            let (lat, dec_codec, dec_hdr) =
                decode_frame_latency_meta(word, Codec::H264, false);
            assert_eq!((lat, dec_codec, dec_hdr), (12_345, codec, hdr));
        }
    }

    // Legacy peers (`tag_format = false`) leave bits 28..30 zero and inherit defaults.
    let legacy = encode_frame_latency_meta(9_876, Codec::Hevc, true, false);
    assert_eq!(legacy, 9_876);
    assert_eq!(
        decode_frame_latency_meta(legacy, Codec::Hevc, true),
        (9_876, Codec::Hevc, true)
    );
}

#[tokio::test]
async fn quic_dynamic_format_switch_hevc_hdr_to_h264_sdr_without_disconnect() -> Result<()> {
    timeout(Duration::from_secs(10), async {
        let initial_format = Format {
            codec: Codec::Hevc,
            width: 1920,
            height: 1080,
            frames_per_second: 60,
            hdr: true,
        };
        let host = SessionHost::bind(
            std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, 0),
            initial_format,
            false,
        )?;
        let addr = host.address()?;
        let pairing = Pairing::parse(&host.pairing_code())?;

        let (mut host_session, mut viewer) = tokio::try_join!(
            host.accept(),
            ViewerSession::connect_with_stream_preference(
                addr,
                pairing,
                StreamPreference {
                    codec: CodecPreference::Auto,
                    hdr: true,
                    supported_codecs: CODEC_BIT_H264 | CODEC_BIT_HEVC,
                    ..StreamPreference::default()
                },
            )
        )?;
        assert_eq!(viewer.format(), initial_format);

        // Minimal HEVC IDR (VPS/SPS/PPS/IDR_W_RADL).
        let hevc_idr: Vec<u8> = [
            0, 0, 0, 1, 0x40, 0x01, 0, 0, 0, 1, 0x42, 0x01, 0, 0, 0, 1, 0x44, 0x01, 0, 0, 0, 1,
            0x26, 0x01, 0x80, 0x80,
        ]
        .to_vec();
        let unit0 = AccessUnit::from_annex_b(Codec::Hevc, 0, hevc_idr.into())?
            .with_rtp_timestamp(1_500)
            .with_host_latency_us(1_111);
        assert!(host_session.send(&unit0).await?);
        let got0 = viewer.recv().await?.expect("expected initial HEVC HDR frame");
        assert_eq!(got0.codec, Codec::Hevc);
        assert!(got0.hdr);
        assert_eq!(got0.host_latency_us, 1_111);

        // Downgrade live session to H.264 SDR in-place (must return true for CAP_DYNAMIC_FORMAT viewer).
        let downgraded = Format {
            codec: Codec::H264,
            hdr: false,
            ..initial_format
        };
        assert!(host_session.set_format(downgraded));

        let h264_idr = synthetic_h264_frame(true, 1024, 7);
        let unit1 = AccessUnit::from_annex_b(Codec::H264, 1, h264_idr.into())?
            .with_rtp_timestamp(3_000)
            .with_host_latency_us(2_222);
        assert!(host_session.send(&unit1).await?);
        let got1 = viewer
            .recv()
            .await?
            .expect("expected downgraded H.264 SDR frame without disconnect");
        assert_eq!(got1.codec, Codec::H264);
        assert!(!got1.hdr);
        assert_eq!(got1.host_latency_us, 2_222);

        viewer.disconnect().await;
        Ok::<_, anyhow::Error>(())
    })
    .await?
}
