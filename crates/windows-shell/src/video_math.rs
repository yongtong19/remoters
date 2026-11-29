pub const MAX_SWAPCHAIN_DIMENSION: u32 = 16_384;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ViewportPx {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FittedRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransferPath {
    CopyResource,
    CopySubresourceRegion,
    VideoProcessorBlt,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CoherenceRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CropSrcRect {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct NormalizedPoint {
    pub x: f32,
    pub y: f32,
}

pub fn clamp_viewport(x: i32, y: i32, width: u32, height: u32) -> Option<ViewportPx> {
    let (mut x, mut y, mut width, mut height) = (x, y, width, height);
    if width == 0 || height == 0 {
        return None;
    }
    if x < 0 {
        let shift = x.unsigned_abs();
        if shift >= width {
            return None;
        }
        width -= shift;
        x = 0;
    }
    if y < 0 {
        let shift = y.unsigned_abs();
        if shift >= height {
            return None;
        }
        height -= shift;
        y = 0;
    }
    width = width.min(MAX_SWAPCHAIN_DIMENSION);
    height = height.min(MAX_SWAPCHAIN_DIMENSION);
    if width == 0 || height == 0 {
        return None;
    }
    Some(ViewportPx {
        x,
        y,
        width,
        height,
    })
}

pub fn aspect_fit_rect(
    frame_w: u32,
    frame_h: u32,
    viewport_w: u32,
    viewport_h: u32,
) -> Option<FittedRect> {
    if frame_w == 0 || frame_h == 0 || viewport_w == 0 || viewport_h == 0 {
        return None;
    }
    let lhs = u64::from(frame_w) * u64::from(viewport_h);
    let rhs = u64::from(frame_h) * u64::from(viewport_w);
    if lhs == rhs {
        return Some(FittedRect {
            x: 0,
            y: 0,
            width: viewport_w,
            height: viewport_h,
        });
    }
    if lhs > rhs {
        let fitted_h = ((f64::from(viewport_w) * f64::from(frame_h)) / f64::from(frame_w))
            .round()
            .clamp(1.0, f64::from(viewport_h)) as u32;
        Some(FittedRect {
            x: 0,
            y: (viewport_h - fitted_h) / 2,
            width: viewport_w,
            height: fitted_h,
        })
    } else {
        let fitted_w = ((f64::from(viewport_h) * f64::from(frame_w)) / f64::from(frame_h))
            .round()
            .clamp(1.0, f64::from(viewport_w)) as u32;
        Some(FittedRect {
            x: (viewport_w - fitted_w) / 2,
            y: 0,
            width: fitted_w,
            height: viewport_h,
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub fn select_transfer_path(
    src_tex_w: u32,
    src_tex_h: u32,
    src_w: u32,
    src_h: u32,
    viewport_w: u32,
    viewport_h: u32,
    fitted: FittedRect,
    format_matches: bool,
    single_sampled: bool,
) -> TransferPath {
    let fills_viewport =
        fitted.x == 0 && fitted.y == 0 && fitted.width == viewport_w && fitted.height == viewport_h;
    if format_matches && single_sampled && fills_viewport {
        if src_tex_w == viewport_w
            && src_tex_h == viewport_h
            && src_w == viewport_w
            && src_h == viewport_h
        {
            return TransferPath::CopyResource;
        }
        if src_w == viewport_w
            && src_h == viewport_h
            && src_tex_w >= viewport_w
            && src_tex_h >= viewport_h
        {
            return TransferPath::CopySubresourceRegion;
        }
    }
    TransferPath::VideoProcessorBlt
}

pub fn dpi_scale_factor(dpi: u32) -> f32 {
    if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
}

pub fn dip_to_px(dip: f32, dpi: u32) -> i32 {
    (dip * dpi_scale_factor(dpi)).round() as i32
}

pub fn px_to_dip(px: i32, dpi: u32) -> f32 {
    px as f32 / dpi_scale_factor(dpi)
}

pub fn compute_coherence_crop_src(
    bounds: CoherenceRect,
    screen_w: u32,
    screen_h: u32,
    frame_w: u32,
    frame_h: u32,
) -> Option<CropSrcRect> {
    if screen_w == 0
        || screen_h == 0
        || frame_w == 0
        || frame_h == 0
        || bounds.width == 0
        || bounds.height == 0
    {
        return None;
    }
    let sx = f64::from(frame_w) / f64::from(screen_w);
    let sy = f64::from(frame_h) / f64::from(screen_h);
    let raw_l = (f64::from(bounds.x) * sx).floor() as i64;
    let raw_t = (f64::from(bounds.y) * sy).floor() as i64;
    let raw_r = ((f64::from(bounds.x) + f64::from(bounds.width)) * sx).ceil() as i64;
    let raw_b = ((f64::from(bounds.y) + f64::from(bounds.height)) * sy).ceil() as i64;
    let left = raw_l.clamp(0, i64::from(frame_w) - 1) as u32;
    let top = raw_t.clamp(0, i64::from(frame_h) - 1) as u32;
    let right = raw_r.clamp(i64::from(left) + 1, i64::from(frame_w)) as u32;
    let bottom = raw_b.clamp(i64::from(top) + 1, i64::from(frame_h)) as u32;
    Some(CropSrcRect {
        left,
        top,
        right,
        bottom,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn map_coherence_local_to_host_normalized(
    bounds: CoherenceRect,
    screen_w: u32,
    screen_h: u32,
    local_x: f32,
    local_y: f32,
    canvas_w: f32,
    canvas_h: f32,
    clamp: bool,
) -> Option<NormalizedPoint> {
    if screen_w == 0
        || screen_h == 0
        || canvas_w <= 0.0
        || canvas_h <= 0.0
        || bounds.width == 0
        || bounds.height == 0
    {
        return None;
    }
    let mut u = local_x / canvas_w;
    let mut v = local_y / canvas_h;
    if clamp {
        u = u.clamp(0.0, 1.0);
        v = v.clamp(0.0, 1.0);
    } else if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
        return None;
    }
    let host_x = bounds.x as f32 + u * bounds.width as f32;
    let host_y = bounds.y as f32 + v * bounds.height as f32;
    Some(NormalizedPoint {
        x: (host_x / screen_w as f32).clamp(0.0, 1.0),
        y: (host_y / screen_h as f32).clamp(0.0, 1.0),
    })
}

/// Maps a physical-pixel client point inside the main window's session viewport through
/// the active aspect-fit video rectangle (`aspect_fit_rect`) into normalized `[0..=1]`
/// remote host coordinates (avoiding offset clicks when window and host aspect ratios differ).
#[allow(clippy::too_many_arguments)]
pub fn map_session_px_to_host_normalized(
    client_x_px: f32,
    client_y_px: f32,
    viewport_x_px: f32,
    viewport_y_px: f32,
    viewport_w_px: u32,
    viewport_h_px: u32,
    frame_w: u32,
    frame_h: u32,
) -> Option<NormalizedPoint> {
    let fitted = aspect_fit_rect(frame_w, frame_h, viewport_w_px, viewport_h_px)?;
    let rel_x = client_x_px - viewport_x_px - fitted.x as f32;
    let rel_y = client_y_px - viewport_y_px - fitted.y as f32;
    Some(NormalizedPoint {
        x: (rel_x / fitted.width as f32).clamp(0.0, 1.0),
        y: (rel_y / fitted.height as f32).clamp(0.0, 1.0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_pointer_maps_through_aspect_fit_letterbox_and_pillarbox() {
        // 4:3 frame inside 1920x1080 viewport -> pillarbox x=240..1680 (width 1440)
        // Center of pillarboxed video is at client_x = 960, client_y = 40 + 540 = 580
        let center =
            map_session_px_to_host_normalized(960.0, 580.0, 0.0, 40.0, 1920, 1080, 1600, 1200)
                .unwrap();
        assert!((center.x - 0.5).abs() < 0.001);
        assert!((center.y - 0.5).abs() < 0.001);

        // Left edge of pillarboxed video at x=240 maps to 0.0 (not 240/1920 = 0.125!)
        let left_edge =
            map_session_px_to_host_normalized(240.0, 40.0, 0.0, 40.0, 1920, 1080, 1600, 1200)
                .unwrap();
        assert!(left_edge.x.abs() < 0.001);
        assert!(left_edge.y.abs() < 0.001);
    }

    #[test]
    fn viewport_clamping_and_aspect_fit_match_spec() {
        assert!(clamp_viewport(0, 0, 0, 100).is_none());
        assert!(clamp_viewport(-500, 0, 400, 300).is_none());
        assert_eq!(
            clamp_viewport(-20, 40, 1920, 1080),
            Some(ViewportPx {
                x: 0,
                y: 40,
                width: 1900,
                height: 1080
            })
        );

        let exact = aspect_fit_rect(2560, 1440, 1920, 1080).unwrap();
        assert_eq!(
            exact,
            FittedRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080
            }
        );

        let letter = aspect_fit_rect(3440, 1440, 1920, 1080).unwrap();
        assert_eq!(letter.x, 0);
        assert_eq!(letter.width, 1920);
        assert!(letter.height < 1080 && letter.y > 0);

        let pillar = aspect_fit_rect(1600, 1200, 1920, 1080).unwrap();
        assert_eq!(pillar.y, 0);
        assert_eq!(pillar.height, 1080);
        assert_eq!(pillar.width, 1440);
        assert_eq!(pillar.x, 240);

        assert_eq!(
            select_transfer_path(1920, 1080, 1920, 1080, 1920, 1080, exact, true, true),
            TransferPath::CopyResource
        );
        assert_eq!(
            select_transfer_path(1920, 1088, 1920, 1080, 1920, 1080, exact, true, true),
            TransferPath::CopySubresourceRegion
        );
        assert_eq!(
            select_transfer_path(2560, 1440, 2560, 1440, 1920, 1080, exact, true, true),
            TransferPath::VideoProcessorBlt
        );
    }

    #[test]
    fn dpi_and_coherence_mapping_are_exact() {
        assert_eq!(dip_to_px(40.0, 96), 40);
        assert_eq!(dip_to_px(40.0, 144), 60);
        assert_eq!(dip_to_px(40.0, 192), 80);
        assert!((px_to_dip(60, 144) - 40.0).abs() < 0.01);

        let bounds = CoherenceRect {
            x: 200,
            y: 100,
            width: 1000,
            height: 600,
        };
        assert_eq!(
            compute_coherence_crop_src(bounds, 2000, 1000, 4000, 2000),
            Some(CropSrcRect {
                left: 400,
                top: 200,
                right: 2400,
                bottom: 1400
            })
        );
        let pt = map_coherence_local_to_host_normalized(
            bounds, 2000, 1000, 500.0, 300.0, 1000.0, 600.0, true,
        )
        .unwrap();
        assert!((pt.x - 0.35).abs() < 0.001);
        assert!((pt.y - 0.40).abs() < 0.001);
    }
}
