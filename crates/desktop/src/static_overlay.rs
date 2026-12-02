use std::{sync::Arc, time::Instant};

use anyhow::Result;
use image::RgbaImage;
use remoters_core::static_frame::{PixelOrder, StaticFrameBatch, decode_qoi_into_rect};

pub use remoters_desktop_engine::static_overlay::*;

/// Lazily allocated full-color BGRA overlay buffer + GPUI `RenderImage`.
/// Dropped immediately on motion so 0 bytes remain resident during active video playback.
pub struct StaticOverlayBuffer {
    width: u16,
    height: u16,
    bgra: Vec<u8>,
    image: Arc<gpui::RenderImage>,
}

/// Viewer-side full-color RGB overlay lifecycle manager.
/// Holds `buffer: Option<StaticOverlayBuffer>` (`None` during motion -> 0 bytes allocated).
#[derive(Default)]
pub struct StaticOverlayState {
    buffer: Option<StaticOverlayBuffer>,
    generation: u64,
    applied_at_video_seq: u64,
    last_video_frame_at: Option<Instant>,
    last_local_input_at: Option<Instant>,
}

impl StaticOverlayState {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_active(&self) -> bool {
        self.buffer.is_some()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn allocated_bytes(&self) -> usize {
        self.buffer.as_ref().map_or(0, |buf| buf.bgra.capacity())
    }

    #[cfg(test)]
    pub fn active_image(&self) -> Option<Arc<gpui::RenderImage>> {
        self.buffer.as_ref().map(|buf| buf.image.clone())
    }

    pub fn active_image_for_frame(
        &self,
        frame_width: u32,
        frame_height: u32,
    ) -> Option<Arc<gpui::RenderImage>> {
        self.buffer.as_ref().and_then(|buf| {
            (u32::from(buf.width) == frame_width && u32::from(buf.height) == frame_height)
                .then(|| buf.image.clone())
        })
    }

    #[cfg(test)]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    #[cfg(test)]
    pub fn bgra_bytes(&self) -> Option<&[u8]> {
        self.buffer.as_ref().map(|buf| buf.bgra.as_slice())
    }

    /// Records local viewer input (clicks, keys, scrolls) so the next arriving video frame
    /// clears and frees the static overlay immediately with zero ghosting.
    pub fn note_local_input(&mut self, now: Instant) {
        self.last_local_input_at = Some(now);
    }

    /// Lazily allocates (or reuses at matching dimensions) [`StaticOverlayBuffer`], decodes
    /// QOI RGB patches into BGRA pixels, and builds a fresh `gpui::RenderImage` for 1:1
    /// presentation over the 4:2:0 video surface.
    ///
    /// Returns `(applied, replaced_old_image)` where `replaced_old_image` should be passed to
    /// `window.drop_image(...)` to release GPU texture memory cleanly.
    pub fn apply_batch(
        &mut self,
        batch: &StaticFrameBatch,
        current_video_seq: u64,
    ) -> Result<(bool, Option<Arc<gpui::RenderImage>>)> {
        batch.validate()?;
        if batch.generation < self.generation {
            return Ok((false, None));
        }

        let needed = usize::from(batch.frame_width) * usize::from(batch.frame_height) * 4;
        let (mut bgra, replaced) = match self.buffer.take() {
            Some(buf)
                if buf.width == batch.frame_width
                    && buf.height == batch.frame_height
                    && buf.bgra.len() == needed =>
            {
                (buf.bgra, Some(buf.image))
            }
            Some(buf) => (vec![0u8; needed], Some(buf.image)),
            None => (vec![0u8; needed], None),
        };

        for patch in &batch.patches {
            decode_qoi_into_rect(
                &patch.qoi_rgb,
                &mut bgra,
                batch.frame_width,
                batch.frame_height,
                PixelOrder::Bgra,
                patch.x,
                patch.y,
                patch.width,
                patch.height,
            )?;
        }

        let img = RgbaImage::from_raw(
            u32::from(batch.frame_width),
            u32::from(batch.frame_height),
            bgra.clone(),
        )
        .ok_or_else(|| anyhow::anyhow!("Failed to build BGRA RenderImage buffer."))?;
        let render_image = Arc::new(gpui::RenderImage::new(smallvec::smallvec![
            image::Frame::new(img)
        ]));

        self.buffer = Some(StaticOverlayBuffer {
            width: batch.frame_width,
            height: batch.frame_height,
            bgra,
            image: render_image,
        });
        self.generation = batch.generation;
        self.applied_at_video_seq = current_video_seq;
        Ok((true, replaced))
    }

    /// Called on every presented decoded video frame. Immediately drops and frees the entire
    /// [`StaticOverlayBuffer`] (`self.buffer = None`, 0 bytes resident) as soon as a motion
    /// video frame or resolution change arrives so scrolling and dragging have zero ghosting
    /// and zero idle RAM overhead.
    pub fn on_video_frame(
        &mut self,
        new_video_seq: u64,
        frame_width: u32,
        frame_height: u32,
        encoded_bytes: usize,
        now: Instant,
    ) -> Option<Arc<gpui::RenderImage>> {
        let resolution_changed = self.buffer.as_ref().is_some_and(|buf| {
            u32::from(buf.width) != frame_width || u32::from(buf.height) != frame_height
        });
        let motion = resolution_changed
            || is_motion_video_frame(
                self.last_video_frame_at,
                self.last_local_input_at,
                encoded_bytes,
                now,
            );
        self.last_video_frame_at = Some(now);
        if self.buffer.is_some()
            && (resolution_changed || (motion && new_video_seq > self.applied_at_video_seq))
        {
            self.buffer.take().map(|buf| buf.image)
        } else {
            None
        }
    }

    /// Immediately drops and frees [`StaticOverlayBuffer`] (0 bytes resident) and returns its
    /// `gpui::RenderImage` for `window.drop_image(...)`.
    pub fn clear_active(&mut self) -> Option<Arc<gpui::RenderImage>> {
        self.buffer.take().map(|buf| buf.image)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn make_solid_rgba(w: u16, h: u16, r: u8, g: u8, b: u8) -> Vec<u8> {
        let mut out = Vec::with_capacity(usize::from(w) * usize::from(h) * 4);
        for _ in 0..(usize::from(w) * usize::from(h)) {
            out.extend_from_slice(&[r, g, b, 255]);
        }
        out
    }

    #[test]
    fn host_detector_stays_silent_during_motion_and_emits_once_after_settle() {
        let mut detector = StaticFrameDetector::default();
        let t0 = Instant::now();

        // Active motion every 16 ms -> never emits.
        for step in 0..20u64 {
            let frame = make_solid_rgba(128, 64, (step * 10) as u8, 40, 80);
            assert!(
                detector
                    .observe_rgba(128, 64, &frame, t0 + Duration::from_millis(step * 16))
                    .is_none()
            );
        }

        // Screen stops changing at t_stop.
        let t_stop = t0 + Duration::from_millis(400);
        let settled_frame = make_solid_rgba(128, 64, 240, 242, 245);
        assert!(
            detector
                .observe_rgba(128, 64, &settled_frame, t_stop)
                .is_none()
        );
        assert!(
            detector
                .observe_rgba(128, 64, &settled_frame, t_stop + Duration::from_millis(149))
                .is_none()
        );

        // At >= STATIC_SETTLE_MS (150ms), emits full-frame batch generation 1.
        let batch1 = detector
            .observe_rgba(
                128,
                64,
                &settled_frame,
                t_stop + Duration::from_millis(STATIC_SETTLE_MS),
            )
            .expect("settled frame should emit static batch");
        assert_eq!(batch1.generation, 1);
        assert_eq!(batch1.patches.len(), 1);
        assert_eq!(
            (batch1.patches[0].width, batch1.patches[0].height),
            (128, 64)
        );
        assert!(detector.is_settled_sent());

        // Capped at <= 1 burst per settled period: repeated observations emit None.
        assert!(
            detector
                .observe_rgba(128, 64, &settled_frame, t_stop + Duration::from_millis(500))
                .is_none()
        );
        assert!(
            detector
                .observe_rgba(128, 64, &settled_frame, t_stop + Duration::from_secs(5))
                .is_none()
        );

        // Localized edit in the right 64x64 tile (no intermediate motion) -> emits only dirty tile.
        let mut edited = settled_frame.clone();
        for y in 8..24usize {
            for x in 70..120usize {
                let off = (y * 128 + x) * 4;
                edited[off..off + 4].copy_from_slice(&[12, 34, 200, 255]);
            }
        }
        let t_edit = t_stop + Duration::from_secs(6);
        assert!(detector.observe_rgba(128, 64, &edited, t_edit).is_none());
        let batch2 = detector
            .observe_rgba(
                128,
                64,
                &edited,
                t_edit + Duration::from_millis(STATIC_SETTLE_MS),
            )
            .expect("re-settled edited frame should emit dirty patch");
        assert_eq!(batch2.generation, 2);
        assert_eq!(batch2.patches.len(), 1);
        assert_eq!(
            (
                batch2.patches[0].x,
                batch2.patches[0].y,
                batch2.patches[0].width,
                batch2.patches[0].height
            ),
            (64, 0, 64, 64)
        );

        // Explicit motion invalidates sent tiles so next settle sends a full-frame refresh
        // (matching viewer freeing its StaticOverlayBuffer on motion).
        detector.note_motion();
        let t_after_motion = t_edit + Duration::from_secs(1);
        assert!(
            detector
                .observe_rgba(128, 64, &edited, t_after_motion)
                .is_none()
        );
        let batch3 = detector
            .observe_rgba(
                128,
                64,
                &edited,
                t_after_motion + Duration::from_millis(STATIC_SETTLE_MS),
            )
            .expect("post-motion settle emits full frame");
        assert_eq!(batch3.generation, 3);
        assert_eq!(batch3.patches.len(), 1);
        assert_eq!(
            (
                batch3.patches[0].x,
                batch3.patches[0].y,
                batch3.patches[0].width,
                batch3.patches[0].height
            ),
            (0, 0, 128, 64)
        );
    }

    #[test]
    fn viewer_overlay_frees_buffer_on_motion_and_reallocates_lazily() {
        let mut detector = StaticFrameDetector::new(Duration::from_millis(150));
        let mut overlay = StaticOverlayState::new();
        let t0 = Instant::now();

        // Starts with 0 bytes allocated.
        assert!(!overlay.is_active());
        assert_eq!(overlay.allocated_bytes(), 0);

        let frame1 = make_solid_rgba(128, 64, 10, 120, 230);
        detector.observe_rgba(128, 64, &frame1, t0);
        let batch1 = detector
            .observe_rgba(128, 64, &frame1, t0 + Duration::from_millis(150))
            .unwrap();

        let (applied, old) = overlay.apply_batch(&batch1, 10).unwrap();
        assert!(applied);
        assert!(old.is_none());
        assert!(overlay.is_active());
        assert_eq!(overlay.generation(), 1);
        assert!(overlay.allocated_bytes() >= 128 * 64 * 4);
        // Check BGRA pixel ordering (R=10, G=120, B=230 -> BGRA [230, 120, 10, 255]).
        assert_eq!(&overlay.bgra_bytes().unwrap()[0..4], &[230, 120, 10, 255]);

        // Static keepalive (tiny P-frame after 200 ms, no local input) preserves overlay.
        let t_ka1 = t0 + Duration::from_millis(400);
        assert!(overlay.on_video_frame(11, 128, 64, 1200, t_ka1).is_none());
        assert!(overlay.is_active());
        let t_ka2 = t_ka1 + Duration::from_millis(200);
        assert!(overlay.on_video_frame(12, 128, 64, 1500, t_ka2).is_none());
        assert!(overlay.is_active());

        // Incremental dirty-rect update while still settled updates only changed tile.
        let mut frame2 = frame1.clone();
        let off = (10 * 128 + 70) * 4;
        frame2[off..off + 4].copy_from_slice(&[255, 50, 5, 255]);
        let t_edit = t_ka2 + Duration::from_millis(50);
        detector.observe_rgba(128, 64, &frame2, t_edit);
        let batch2 = detector
            .observe_rgba(128, 64, &frame2, t_edit + Duration::from_millis(150))
            .unwrap();
        let (applied2, replaced2) = overlay.apply_batch(&batch2, 12).unwrap();
        assert!(applied2);
        assert!(replaced2.is_some());
        assert_eq!(overlay.generation(), 2);
        assert_eq!(&overlay.bgra_bytes().unwrap()[0..4], &[230, 120, 10, 255]);
        assert_eq!(
            &overlay.bgra_bytes().unwrap()[off..off + 4],
            &[5, 50, 255, 255]
        );

        // Real motion video frame immediately drops/frees the entire StaticOverlayBuffer (0 bytes!).
        let t_motion = t_edit + Duration::from_millis(166);
        let cleared = overlay.on_video_frame(13, 128, 64, 24_000, t_motion);
        assert!(cleared.is_some());
        assert!(!overlay.is_active());
        assert_eq!(overlay.allocated_bytes(), 0);
        assert!(overlay.bgra_bytes().is_none());

        // Stale older generation is rejected without allocating.
        let mut stale = batch1.clone();
        stale.generation = 1;
        let (stale_applied, _) = overlay.apply_batch(&stale, 13).unwrap();
        assert!(!stale_applied);
        assert_eq!(overlay.allocated_bytes(), 0);

        // Post-motion settle lazily re-allocates and restores full-color overlay.
        detector.note_motion();
        let t_resettled = t_motion + Duration::from_millis(200);
        detector.observe_rgba(128, 64, &frame2, t_resettled);
        let batch3 = detector
            .observe_rgba(128, 64, &frame2, t_resettled + Duration::from_millis(150))
            .unwrap();
        let (applied3, _) = overlay.apply_batch(&batch3, 13).unwrap();
        assert!(applied3);
        assert!(overlay.is_active());
        assert_eq!(
            &overlay.bgra_bytes().unwrap()[off..off + 4],
            &[5, 50, 255, 255]
        );

        // Local input (e.g. typing a single character) causes even a tiny next video frame to free buffer.
        let t_key = t_resettled + Duration::from_millis(400);
        overlay.note_local_input(t_key);
        assert!(
            overlay
                .on_video_frame(14, 128, 64, 900, t_key + Duration::from_millis(210))
                .is_some()
        );
        assert!(!overlay.is_active());
        assert_eq!(overlay.allocated_bytes(), 0);
    }

    #[test]
    fn parses_static_rgb_env_toggle() {
        assert!(parse_env_enabled(None));
        assert!(parse_env_enabled(Some("")));
        assert!(parse_env_enabled(Some("1")));
        assert!(parse_env_enabled(Some("true")));
        assert!(!parse_env_enabled(Some("0")));
        assert!(!parse_env_enabled(Some("false")));
        assert!(!parse_env_enabled(Some("OFF")));
        assert!(!parse_env_enabled(Some("no")));
    }

    #[test]
    fn active_image_for_frame_rejects_mismatched_dimensions() {
        let mut overlay = StaticOverlayState::new();
        let mut detector = StaticFrameDetector::default();
        let t0 = Instant::now();
        let frame = make_solid_rgba(128, 64, 12, 34, 56);
        assert!(detector.observe_rgba(128, 64, &frame, t0).is_none());
        let batch = detector
            .observe_rgba(128, 64, &frame, t0 + Duration::from_millis(160))
            .unwrap();
        let (applied, _) = overlay.apply_batch(&batch, 1).unwrap();
        assert!(applied);
        assert!(overlay.active_image().is_some());
        assert!(overlay.active_image_for_frame(128, 64).is_some());
        assert!(overlay.active_image_for_frame(128, 72).is_none());
    }
}
