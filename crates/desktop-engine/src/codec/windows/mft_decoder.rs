//! Hardware/fallback H.264, HEVC & AV1 decoder using Windows Media Foundation
//! MFT + D3D11 VideoProcessor (including 10-bit P010 HDR10 -> BGRA8 tone-mapping).

use std::mem::ManuallyDrop;

use anyhow::{Context, Result, anyhow, ensure};
use remoters_core::video::{Codec, Format, ReceivedFrame};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::{
    Foundation::{RECT, TRUE},
    Graphics::{
        Direct3D11::{
            D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC,
            D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_ALPHA_FILL_MODE_OPAQUE,
            D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
            D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
            D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11VideoContext1,
            ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
            ID3D11VideoProcessorOutputView,
        },
        Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC},
    },
    Media::MediaFoundation::{
        CMSH264DecoderMFT, IMF2DBuffer, IMFDXGIBuffer, IMFMediaBuffer, IMFMediaType, IMFSample,
        IMFShutdown, IMFTransform, MF_E_INVALIDMEDIATYPE, MF_E_NOTACCEPTING,
        MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_E_UNSUPPORTED_D3D_TYPE,
        MF_LOW_LATENCY, MF_MT_FRAME_SIZE, MF_MT_GEOMETRIC_APERTURE, MF_MT_MAJOR_TYPE,
        MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC,
        MFCreateAlignedMemoryBuffer, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
        MFMediaType_Video, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_HARDWARE,
        MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_FLUSH,
        MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
        MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
        MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
        MFT_REGISTER_TYPE_INFO, MFVideoArea, MFVideoFormat_H264, MFVideoFormat_HEVC,
        MFVideoFormat_NV12,
    },
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
};
use windows_core::{GUID, Interface};

use crate::{
    codec::{VideoCropRect, resolve_decoded_crop_rect},
    platform::VideoFrame,
};

use super::common::{
    BT709_FULL_RANGE, DXGI_CS_RGB_FULL_G22_NONE_P709, DXGI_CS_YCBCR_STUDIO_G2084_LEFT_P2020,
    DXGI_FORMAT_P010, MF_VIDEO_FORMAT_AV1, MF_VIDEO_FORMAT_P010, VideoDevice, enumerate_mfts,
    pack_u64, unpack_u64,
};

const OUTPUT_RING_SIZE: usize = 4;
const MAX_CACHED_INPUT_VIEWS: usize = 32;

struct DecodedOutputSlot {
    texture: ID3D11Texture2D,
    output_view: ID3D11VideoProcessorOutputView,
}

struct CachedInputView {
    resource: ID3D11Texture2D,
    array_slice: u32,
    mip_slice: u32,
    view: ID3D11VideoProcessorInputView,
}

struct NativeDecoder {
    output_ring: Vec<DecodedOutputSlot>,
    output_ring_index: usize,
    input_views: Vec<CachedInputView>,
    processor: Option<ID3D11VideoProcessor>,
    enumerator: Option<ID3D11VideoProcessorEnumerator>,
    upload_surface: Option<(ID3D11Texture2D, u32, u32, bool)>,
    upload_scratch: Vec<u8>,
    transform: IMFTransform,
    gpu: VideoDevice,
    output_subtype: GUID,
    hdr: bool,
    input_is_p010: bool,
    frame_width: u32,
    frame_height: u32,
    display_crop: Option<VideoCropRect>,
    expected_size: Option<(u32, u32)>,
    input_width: u32,
    input_height: u32,
    target_width: u32,
    target_height: u32,
}

impl Drop for NativeDecoder {
    fn drop(&mut self) {
        // Release cached views and output ring before flushing/shutting down the MFT
        // so the decoder does not observe lingering external references to its DXGI surfaces.
        self.input_views.clear();
        self.output_ring.clear();
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
        }
        self.upload_surface = None;
        self.processor = None;
        self.enumerator = None;
    }
}

fn read_media_type_aperture(media: &IMFMediaType) -> Option<VideoCropRect> {
    for key in [&MF_MT_MINIMUM_DISPLAY_APERTURE, &MF_MT_GEOMETRIC_APERTURE] {
        let mut bytes = [0u8; std::mem::size_of::<MFVideoArea>()];
        let mut blob_size = 0u32;
        if unsafe { media.GetBlob(key, &mut bytes, Some(&mut blob_size)) }.is_ok()
            && blob_size as usize == bytes.len()
        {
            // SAFETY: `bytes` has the exact byte size of `MFVideoArea` and was fully populated by `GetBlob`.
            let area: MFVideoArea = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast()) };
            if area.OffsetX.value >= 0
                && area.OffsetY.value >= 0
                && area.Area.cx > 0
                && area.Area.cy > 0
            {
                return Some(VideoCropRect {
                    x: area.OffsetX.value as u32,
                    y: area.OffsetY.value as u32,
                    width: area.Area.cx as u32,
                    height: area.Area.cy as u32,
                });
            }
        }
    }
    None
}

fn select_decoder_output_type(
    transform: &IMFTransform,
    prefer_p010: bool,
) -> Result<(u32, u32, Option<VideoCropRect>, GUID)> {
    let mut nv12_type = None;
    let mut p010_type = None;
    for index in 0u32.. {
        let Ok(output) = (unsafe { transform.GetOutputAvailableType(0, index) }) else {
            break;
        };
        let Ok(out_subtype) = (unsafe { output.GetGUID(&MF_MT_SUBTYPE) }) else {
            continue;
        };
        if out_subtype == MF_VIDEO_FORMAT_P010 && p010_type.is_none() {
            p010_type = Some(output);
        } else if out_subtype == MFVideoFormat_NV12 && nv12_type.is_none() {
            nv12_type = Some(output);
        }
    }
    let candidates = if prefer_p010 {
        [
            (p010_type, MF_VIDEO_FORMAT_P010),
            (nv12_type, MFVideoFormat_NV12),
        ]
    } else {
        [
            (nv12_type, MFVideoFormat_NV12),
            (p010_type, MF_VIDEO_FORMAT_P010),
        ]
    };
    let mut last_error: Option<windows_core::Error> = None;
    for (maybe_type, candidate_subtype) in candidates {
        let Some(chosen) = maybe_type else {
            continue;
        };
        match unsafe { transform.SetOutputType(0, &chosen, 0) } {
            Ok(()) => {
                let mut frame_width = 0;
                let mut frame_height = 0;
                if let Ok(size) = unsafe { chosen.GetUINT64(&MF_MT_FRAME_SIZE) } {
                    (frame_width, frame_height) = unpack_u64(size);
                }
                let display_crop = read_media_type_aperture(&chosen);
                return Ok((frame_width, frame_height, display_crop, candidate_subtype));
            }
            Err(err) => {
                last_error = Some(err);
            }
        }
    }
    if let Some(err) = last_error {
        return Err(err.into());
    }
    if prefer_p010 {
        anyhow::bail!("Windows video decoder offers no P010 or NV12 output.");
    } else {
        anyhow::bail!("Windows video decoder offers no NV12 or P010 output.");
    }
}

fn build_decoder_input_type(subtype: &GUID, frame_size: Option<(u32, u32)>) -> Result<IMFMediaType> {
    let input = unsafe { MFCreateMediaType() }?;
    unsafe {
        input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        input.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        if let Some((w, h)) = frame_size
            && w > 0
            && h > 0
        {
            input.SetUINT64(&MF_MT_FRAME_SIZE, pack_u64(w, h))?;
        }
    }
    Ok(input)
}

fn configure_decoder_transform(
    gpu: &VideoDevice,
    transform: IMFTransform,
    subtype: &GUID,
    require_d3d11: bool,
    prefer_p010: bool,
    initial_size: Option<(u32, u32)>,
) -> Result<(IMFTransform, u32, u32, Option<VideoCropRect>, GUID)> {
    let attributes =
        unsafe { transform.GetAttributes() }.context("Could not query decoder attributes.")?;
    if unsafe { attributes.GetUINT32(&MF_TRANSFORM_ASYNC) }.unwrap_or(0) != 0 {
        anyhow::bail!("Asynchronous Windows video decoder MFT is not supported.");
    }
    let aware = unsafe { attributes.GetUINT32(&MF_SA_D3D11_AWARE) }.unwrap_or(0);
    if aware == 0 {
        if require_d3d11 {
            return Err(windows_core::Error::from(MF_E_UNSUPPORTED_D3D_TYPE).into());
        }
    } else {
        let _ = unsafe { attributes.SetUINT32(&MF_LOW_LATENCY, 1) };
        unsafe {
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, gpu.manager.as_raw() as usize)
        }?;
    }

    let (input_size, used_placeholder_size) = match initial_size {
        Some((w, h)) if w > 0 && h > 0 => (Some((w, h)), false),
        _ if *subtype != MFVideoFormat_H264 => (Some((1920, 1080)), true),
        _ => (None, false),
    };

    let negotiate =
        |size: Option<(u32, u32)>| -> Result<(u32, u32, Option<VideoCropRect>, GUID)> {
            let input = build_decoder_input_type(subtype, size)?;
            unsafe { transform.SetInputType(0, &input, 0) }?;
            select_decoder_output_type(&transform, prefer_p010)
        };

    let (mut frame_width, mut frame_height, mut display_crop, output_subtype) =
        match negotiate(input_size) {
            Ok(res) => res,
            Err(first_err) if input_size.is_some() => match negotiate(None) {
                Ok(res) => res,
                Err(_) => return Err(first_err),
            },
            Err(first_err) => return Err(first_err),
        };
    if used_placeholder_size {
        frame_width = 0;
        frame_height = 0;
        display_crop = None;
    }

    unsafe {
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
    }
    Ok((
        transform,
        frame_width,
        frame_height,
        display_crop,
        output_subtype,
    ))
}

fn open_mft_decoder(
    gpu: &VideoDevice,
    subtype: GUID,
    require_d3d11: bool,
    prefer_p010: bool,
    initial_size: Option<(u32, u32)>,
    codec_label: &str,
) -> Result<(IMFTransform, u32, u32, Option<VideoCropRect>, GUID)> {
    let input_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };
    let flag_sets = [
        MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
        MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
    ];
    let mut last_error: Option<anyhow::Error> = None;
    for flags in flag_sets {
        let Ok(activations) =
            enumerate_mfts(MFT_CATEGORY_VIDEO_DECODER, flags, Some(&input_info), None)
        else {
            continue;
        };
        for activation in activations {
            let Ok(transform) = (unsafe { activation.ActivateObject::<IMFTransform>() }) else {
                let _ = unsafe { activation.ShutdownObject() };
                continue;
            };
            match configure_decoder_transform(
                gpu,
                transform,
                &subtype,
                require_d3d11,
                prefer_p010,
                initial_size,
            ) {
                Ok(configured) => return Ok(configured),
                Err(err) => {
                    let _ = unsafe { activation.ShutdownObject() };
                    last_error = Some(err);
                }
            }
        }
    }
    Err(last_error
        .unwrap_or_else(|| anyhow!("No Windows {codec_label} video decoder MFT is available.")))
}

pub(super) fn probe_decoder_support(codec: Codec) -> bool {
    let (subtype, label) = match codec {
        Codec::H264 => return true,
        Codec::Hevc => (MFVideoFormat_HEVC, "HEVC"),
        Codec::Av1 => (MF_VIDEO_FORMAT_AV1, "AV1"),
    };
    std::thread::spawn(move || {
        let Ok(gpu) = VideoDevice::new(None) else {
            return false;
        };
        let Ok((transform, _, _, _, _)) =
            open_mft_decoder(&gpu, subtype, true, false, Some((1920, 1080)), label)
        else {
            return false;
        };
        unsafe {
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            if let Ok(shutdown) = transform.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
        }
        drop(transform);
        drop(gpu);
        true
    })
    .join()
    .unwrap_or(false)
}

impl NativeDecoder {
    fn new(
        device: ID3D11Device,
        codec: Codec,
        hdr: bool,
        initial_size: Option<(u32, u32)>,
    ) -> Result<Self> {
        let gpu = VideoDevice::new(Some(device))?;
        let prefer_p010 = hdr && matches!(codec, Codec::Hevc | Codec::Av1);
        let (transform, frame_width, frame_height, display_crop, output_subtype) = match codec {
            Codec::H264 => {
                let transform: IMFTransform =
                    unsafe { CoCreateInstance(&CMSH264DecoderMFT, None, CLSCTX_INPROC_SERVER) }
                        .context("Could not create Windows H.264 hardware decoder MFT.")?;
                configure_decoder_transform(
                    &gpu,
                    transform,
                    &MFVideoFormat_H264,
                    true,
                    false,
                    initial_size,
                )?
            }
            Codec::Hevc => open_mft_decoder(
                &gpu,
                MFVideoFormat_HEVC,
                false,
                prefer_p010,
                initial_size,
                "HEVC",
            )?,
            Codec::Av1 => open_mft_decoder(
                &gpu,
                MF_VIDEO_FORMAT_AV1,
                false,
                prefer_p010,
                initial_size,
                "AV1",
            )?,
        };

        Ok(Self {
            output_ring: Vec::new(),
            output_ring_index: 0,
            input_views: Vec::new(),
            processor: None,
            enumerator: None,
            upload_surface: None,
            upload_scratch: Vec::new(),
            transform,
            gpu,
            output_subtype,
            hdr,
            input_is_p010: false,
            frame_width,
            frame_height,
            display_crop,
            expected_size: initial_size,
            input_width: 0,
            input_height: 0,
            target_width: 0,
            target_height: 0,
        })
    }

    fn set_output(&mut self) -> Result<()> {
        // Release cached input views tied to the previous MFT output surface pool.
        self.input_views.clear();
        let (w, h, crop, subtype) = select_decoder_output_type(&self.transform, self.hdr)?;
        if let Some((exp_w, exp_h)) = self.expected_size
            && w > 0
            && h > 0
            && (w.abs_diff(exp_w) >= 16 || h.abs_diff(exp_h) >= 16)
        {
            self.expected_size = None;
        }
        self.frame_width = w;
        self.frame_height = h;
        self.display_crop = crop;
        self.output_subtype = subtype;
        Ok(())
    }

    fn submit(&mut self, data: &[u8], time: i64) -> Result<Option<VideoFrame>> {
        let size = u32::try_from(data.len())?;
        let buffer = unsafe { MFCreateMemoryBuffer(size) }?;
        let mut dest = std::ptr::null_mut();
        unsafe {
            buffer.Lock(&mut dest, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), dest, data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(size)?;
        }
        let sample = unsafe { MFCreateSample() }?;
        unsafe {
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(time)?;
        }
        let mut latest = None;
        let result = unsafe { self.transform.ProcessInput(0, &sample, 0) };
        if let Err(err) = result {
            if err.code() == MF_E_NOTACCEPTING {
                if let Some(frame) = self.drain()? {
                    latest = Some(frame);
                }
                unsafe { self.transform.ProcessInput(0, &sample, 0) }?;
            } else {
                return Err(err.into());
            }
        }
        if let Some(frame) = self.drain()? {
            latest = Some(frame);
        }
        Ok(latest)
    }

    fn drain(&mut self) -> Result<Option<VideoFrame>> {
        let mut latest = None;
        for _ in 0..8 {
            let info = unsafe { self.transform.GetOutputStreamInfo(0) }?;
            let provides = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
            let mut output = [MFT_OUTPUT_DATA_BUFFER::default()];
            if (info.dwFlags & provides) == 0 {
                let align = info.cbAlignment.saturating_sub(1);
                let buffer = unsafe { MFCreateAlignedMemoryBuffer(info.cbSize.max(1), align) }?;
                let storage = unsafe { MFCreateSample() }?;
                unsafe { storage.AddBuffer(&buffer) }?;
                output[0].pSample = ManuallyDrop::new(Some(storage));
            }
            let mut status = 0u32;
            let result = unsafe { self.transform.ProcessOutput(0, &mut output, &mut status) };
            let sample = unsafe { ManuallyDrop::take(&mut output[0].pSample) };
            let _events = unsafe { ManuallyDrop::take(&mut output[0].pEvents) };
            match result {
                Ok(()) => {
                    if let Some(sample) = sample {
                        latest = Some(self.present(&sample)?);
                    }
                }
                Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.set_output()?;
                }
                Err(err) => return Err(err.into()),
            }
        }
        Ok(latest)
    }

    fn ensure_processor(
        &mut self,
        input_width: u32,
        input_height: u32,
        output_width: u32,
        output_height: u32,
        is_p010: bool,
    ) -> Result<()> {
        if self.processor.is_some()
            && self.input_width == input_width
            && self.input_height == input_height
            && self.target_width == output_width
            && self.target_height == output_height
            && self.input_is_p010 == is_p010
        {
            return Ok(());
        }
        self.input_views.clear();
        self.output_ring.clear();
        self.output_ring_index = 0;
        self.processor = None;
        self.enumerator = None;
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputWidth: input_width,
            InputHeight: input_height,
            OutputWidth: output_width,
            OutputHeight: output_height,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            ..Default::default()
        };
        let enumerator = unsafe { self.gpu.video.CreateVideoProcessorEnumerator(&content) }?;
        let processor = unsafe { self.gpu.video.CreateVideoProcessor(&enumerator, 0) }?;
        self.enumerator = Some(enumerator);
        self.processor = Some(processor);
        self.input_width = input_width;
        self.input_height = input_height;
        self.target_width = output_width;
        self.target_height = output_height;
        self.input_is_p010 = is_p010;
        Ok(())
    }

    fn ensure_output_ring(&mut self, width: u32, height: u32) -> Result<()> {
        if !self.output_ring.is_empty() {
            return Ok(());
        }
        let enumerator = self.enumerator.as_ref().unwrap();
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            ..Default::default()
        };
        let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut ring = Vec::with_capacity(OUTPUT_RING_SIZE);
        for _ in 0..OUTPUT_RING_SIZE {
            let mut target = None;
            unsafe {
                self.gpu
                    .device
                    .CreateTexture2D(&desc, None, Some(&mut target))
            }?;
            let texture = target.context("Could not allocate BGRA render target texture.")?;
            let mut output_view = None;
            unsafe {
                self.gpu.video.CreateVideoProcessorOutputView(
                    &texture,
                    enumerator,
                    &out_desc,
                    Some(&mut output_view),
                )
            }?;
            let output_view =
                output_view.context("Could not create video processor output view.")?;
            ring.push(DecodedOutputSlot {
                texture,
                output_view,
            });
        }
        self.output_ring = ring;
        self.output_ring_index = 0;
        Ok(())
    }

    fn get_or_create_input_view(
        &mut self,
        picture: &ID3D11Texture2D,
        array_slice: u32,
        mip_slice: u32,
    ) -> Result<ID3D11VideoProcessorInputView> {
        let raw = picture.as_raw();
        if let Some(entry) = self.input_views.iter().find(|entry| {
            entry.resource.as_raw() == raw
                && entry.array_slice == array_slice
                && entry.mip_slice == mip_slice
        }) {
            return Ok(entry.view.clone());
        }
        let enumerator = self.enumerator.as_ref().unwrap();
        let mut in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0::default(),
            ..Default::default()
        };
        in_desc.Anonymous.Texture2D.ArraySlice = array_slice;
        in_desc.Anonymous.Texture2D.MipSlice = mip_slice;
        let mut input_view = None;
        unsafe {
            self.gpu.video.CreateVideoProcessorInputView(
                picture,
                enumerator,
                &in_desc,
                Some(&mut input_view),
            )
        }?;
        let view = input_view.context("Could not create video processor input view.")?;
        if self.input_views.len() >= MAX_CACHED_INPUT_VIEWS {
            self.input_views.remove(0);
        }
        self.input_views.push(CachedInputView {
            resource: picture.clone(),
            array_slice,
            mip_slice,
            view: view.clone(),
        });
        Ok(view)
    }

    fn upload_cpu_surface(
        &mut self,
        buffer: &IMFMediaBuffer,
        width: u32,
        height: u32,
        is_p010: bool,
    ) -> Result<ID3D11Texture2D> {
        let valid = width > 0
            && height > 0
            && width <= 3840
            && height <= 3840
            && width.is_multiple_of(2)
            && height.is_multiple_of(2)
            && u64::from(width) * u64::from(height) <= 3840 * 2160;
        if !valid {
            return Err(windows_core::Error::from(MF_E_INVALIDMEDIATYPE).into());
        }
        let bpp = if is_p010 { 2usize } else { 1usize };
        let needed = (width as usize) * (height as usize) * 3 / 2 * bpp;
        self.upload_scratch.resize(needed, 0);
        if let Ok(buf2d) = buffer.cast::<IMF2DBuffer>() {
            unsafe { buf2d.ContiguousCopyTo(&mut self.upload_scratch) }?;
        } else {
            let mut ptr = std::ptr::null_mut();
            let mut cur_len = 0u32;
            unsafe { buffer.Lock(&mut ptr, None, Some(&mut cur_len)) }?;
            let copy_result = (|| -> Result<()> {
                ensure!(
                    !ptr.is_null() && (cur_len as usize) >= needed,
                    "Decoded video buffer is smaller than expected."
                );
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        ptr.cast_const(),
                        self.upload_scratch.as_mut_ptr(),
                        needed,
                    );
                }
                Ok(())
            })();
            unsafe { buffer.Unlock() }?;
            copy_result?;
        }
        let need_new = !matches!(
            self.upload_surface,
            Some((_, w, h, p010)) if w == width && h == height && p010 == is_p010
        );
        if need_new {
            self.input_views.clear();
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: if is_p010 {
                    DXGI_FORMAT_P010
                } else {
                    DXGI_FORMAT_NV12
                },
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                ..Default::default()
            };
            let mut tex = None;
            unsafe { self.gpu.device.CreateTexture2D(&desc, None, Some(&mut tex)) }?;
            let tex = tex.context("Could not allocate decoded video upload texture.")?;
            self.upload_surface = Some((tex, width, height, is_p010));
        }
        let tex = self.upload_surface.as_ref().unwrap().0.clone();
        let row_pitch = width * (bpp as u32);
        unsafe {
            self.gpu.context.UpdateSubresource(
                &tex,
                0,
                None,
                self.upload_scratch.as_ptr().cast(),
                row_pitch,
                0,
            );
        }
        Ok(tex)
    }

    fn present(&mut self, sample: &IMFSample) -> Result<VideoFrame> {
        let buffer = unsafe { sample.GetBufferByIndex(0) }?;
        let (picture, subresource, mip_levels, tex_w, tex_h, coded_w, coded_h, is_p010) =
            if let Ok(gpu_buffer) = buffer.cast::<IMFDXGIBuffer>() {
                let mut picture: Option<ID3D11Texture2D> = None;
                unsafe {
                    gpu_buffer.GetResource(
                        &ID3D11Texture2D::IID,
                        std::ptr::from_mut(&mut picture).cast(),
                    )
                }?;
                let picture = picture.context("Missing decoded D3D11 texture.")?;
                let subresource = unsafe { gpu_buffer.GetSubresourceIndex() }?;
                let mut layout = D3D11_TEXTURE2D_DESC::default();
                unsafe { picture.GetDesc(&mut layout) };
                if self.display_crop.is_none()
                    && let Ok(media) = unsafe { self.transform.GetOutputCurrentType(0) }
                {
                    if let Some(crop) = read_media_type_aperture(&media) {
                        self.display_crop = Some(crop);
                    }
                    if (self.frame_width == 0 || self.frame_height == 0)
                        && let Ok(size) = unsafe { media.GetUINT64(&MF_MT_FRAME_SIZE) }
                    {
                        let (w, h) = unpack_u64(size);
                        if w > 0 && h > 0 {
                            self.frame_width = w;
                            self.frame_height = h;
                        }
                    }
                }
                let coded_w = if self.frame_width != 0 {
                    self.frame_width
                } else {
                    layout.Width
                };
                let coded_h = if self.frame_height != 0 {
                    self.frame_height
                } else {
                    layout.Height
                };
                if coded_w == 0
                    || coded_h == 0
                    || coded_w > layout.Width
                    || coded_h > layout.Height
                {
                    return Err(windows_core::Error::from(MF_E_INVALIDMEDIATYPE).into());
                }
                let is_p010 = layout.Format == DXGI_FORMAT_P010
                    || self.output_subtype == MF_VIDEO_FORMAT_P010;
                (
                    picture,
                    subresource,
                    layout.MipLevels.max(1),
                    layout.Width,
                    layout.Height,
                    coded_w,
                    coded_h,
                    is_p010,
                )
            } else {
                let (mut coded_w, mut coded_h) = (self.frame_width, self.frame_height);
                if let Ok(media) = unsafe { self.transform.GetOutputCurrentType(0) } {
                    if let Ok(subtype) = unsafe { media.GetGUID(&MF_MT_SUBTYPE) } {
                        self.output_subtype = subtype;
                    }
                    if self.display_crop.is_none()
                        && let Some(crop) = read_media_type_aperture(&media)
                    {
                        self.display_crop = Some(crop);
                    }
                    if (coded_w == 0 || coded_h == 0)
                        && let Ok(size) = unsafe { media.GetUINT64(&MF_MT_FRAME_SIZE) }
                    {
                        (coded_w, coded_h) = unpack_u64(size);
                        self.frame_width = coded_w;
                        self.frame_height = coded_h;
                    }
                }
                let is_p010 = self.output_subtype == MF_VIDEO_FORMAT_P010;
                let picture = self.upload_cpu_surface(&buffer, coded_w, coded_h, is_p010)?;
                (
                    picture, 0, 1, coded_w, coded_h, coded_w, coded_h, is_p010,
                )
            };
        let crop =
            resolve_decoded_crop_rect(coded_w, coded_h, self.display_crop, self.expected_size);
        if crop.width == 0
            || crop.height == 0
            || crop.x.saturating_add(crop.width) > tex_w
            || crop.y.saturating_add(crop.height) > tex_h
            || crop.width > 3840
            || crop.height > 3840
            || u64::from(crop.width) * u64::from(crop.height) > 3840 * 2160
        {
            return Err(windows_core::Error::from(MF_E_INVALIDMEDIATYPE).into());
        }
        self.ensure_processor(tex_w, tex_h, crop.width, crop.height, is_p010)?;
        self.ensure_output_ring(crop.width, crop.height)?;
        let array_slice = subresource / mip_levels;
        let mip_slice = subresource % mip_levels;
        let input_view = self.get_or_create_input_view(&picture, array_slice, mip_slice)?;

        let slot_index = self.output_ring_index;
        self.output_ring_index = (self.output_ring_index + 1) % self.output_ring.len();
        let target = self.output_ring[slot_index].texture.clone();
        let output_view = self.output_ring[slot_index].output_view.clone();
        let processor = self.processor.as_ref().unwrap();

        let src_rect = RECT {
            left: crop.x as i32,
            top: crop.y as i32,
            right: (crop.x + crop.width) as i32,
            bottom: (crop.y + crop.height) as i32,
        };
        let dst_rect = RECT {
            left: 0,
            top: 0,
            right: crop.width as i32,
            bottom: crop.height as i32,
        };
        let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: TRUE,
            pInputSurface: ManuallyDrop::new(Some(input_view)),
            ..Default::default()
        }];
        let video_ctx1 = (is_p010 || self.hdr)
            .then(|| self.gpu.video_context.cast::<ID3D11VideoContext1>().ok())
            .flatten();
        unsafe {
            self.gpu.video_context.VideoProcessorSetStreamSourceRect(
                processor,
                0,
                true,
                Some(&src_rect),
            );
            self.gpu
                .video_context
                .VideoProcessorSetStreamDestRect(processor, 0, true, Some(&dst_rect));
            self.gpu
                .video_context
                .VideoProcessorSetStreamAutoProcessingMode(processor, 0, false);
            if let Some(ctx1) = &video_ctx1 {
                ctx1.VideoProcessorSetStreamColorSpace1(
                    processor,
                    0,
                    DXGI_CS_YCBCR_STUDIO_G2084_LEFT_P2020,
                );
                ctx1.VideoProcessorSetOutputColorSpace1(processor, DXGI_CS_RGB_FULL_G22_NONE_P709);
            } else {
                self.gpu.video_context.VideoProcessorSetStreamColorSpace(
                    processor,
                    0,
                    &BT709_FULL_RANGE,
                );
            }
            self.gpu.video_context.VideoProcessorSetOutputAlphaFillMode(
                processor,
                D3D11_VIDEO_PROCESSOR_ALPHA_FILL_MODE_OPAQUE,
                0,
            );
            let blt =
                self.gpu
                    .video_context
                    .VideoProcessorBlt(processor, &output_view, 0, &streams);
            let _ = ManuallyDrop::take(&mut streams[0].pInputSurface);
            blt?;
            self.gpu.context.Flush();
        }

        Ok(VideoFrame {
            surface: target,
            width: crop.width,
            height: crop.height,
        })
    }
}

pub struct Decoder {
    device: ID3D11Device,
    codec: Option<Codec>,
    hdr: bool,
    initial_size: Option<(u32, u32)>,
    inner: Option<NativeDecoder>,
}

impl Decoder {
    #[allow(dead_code)]
    pub fn new(device: ID3D11Device) -> Self {
        Self {
            device,
            codec: None,
            hdr: false,
            initial_size: None,
            inner: None,
        }
    }

    #[allow(dead_code)]
    pub fn with_format(device: ID3D11Device, format: Format) -> Self {
        let initial_size = (format.width > 0 && format.height > 0)
            .then_some((u32::from(format.width), u32::from(format.height)));
        Self {
            device,
            codec: None,
            hdr: format.hdr,
            initial_size,
            inner: None,
        }
    }

    pub fn decode(&mut self, frame: &ReceivedFrame) -> Result<Option<VideoFrame>> {
        if self.codec != Some(frame.codec) || self.hdr != frame.hdr {
            self.inner = None;
            self.codec = None;
            self.hdr = frame.hdr;
            self.inner = Some(NativeDecoder::new(
                self.device.clone(),
                frame.codec,
                self.hdr,
                self.initial_size,
            )?);
            self.codec = Some(frame.codec);
        }
        let decoder = self.inner.as_mut().unwrap();
        let time = i64::try_from(u128::from(frame.rtp_timestamp) * 10_000_000 / 90_000)?;
        decoder.submit(&frame.bytes, time)
    }
}
