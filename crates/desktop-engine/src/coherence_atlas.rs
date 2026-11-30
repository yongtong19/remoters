//! Coherence GPU Texture Atlas layout planner and host-to-encoder synchronization bridge.
//!
//! Packs visible top-level Coherence windows into a tiered fixed-resolution GPU canvas
//! (`1920x1080`, `2560x1440`, `3840x2160`, never exceeding `3840x2160`) so a single
//! hardware video encoder stream (NVENC/AMF/QSV/MFT) delivers every window occlusion-free
//! without recreating the encoder on minor resizes.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use remoters_core::{CoherenceWindowDescriptor, CoherenceWindowRect, CoherenceWindowState};
use tokio::sync::Notify;

use crate::platform::coherence::CoherencePlatformSnapshot;

/// Fixed tiered Atlas canvas sizes (all 16:9, capped strictly at 4K `3840x2160`).
pub const ATLAS_TIERS: [(u32, u32); 3] = [(1920, 1080), (2560, 1440), (3840, 2160)];
/// Hard ceiling on Atlas canvas width (pixels).
pub const MAX_ATLAS_WIDTH: u32 = 3840;
/// Hard ceiling on Atlas canvas height (pixels).
pub const MAX_ATLAS_HEIGHT: u32 = 2160;
/// Maximum simultaneous per-window WGC capture sessions (LRU-evicted).
pub const MAX_ATLAS_WINDOWS: usize = 12;
/// Dark gutter padding between packed windows to prevent NV12 4:2:0 chroma / bilinear bleed.
pub const ATLAS_GUTTER_PX: u32 = 8;
/// Coordinate alignment (pixels) for packed Atlas tile origins.
pub const ATLAS_ALIGN_PX: u32 = 8;
/// Per-window slot slack (pixels) so minor resizes stay in-place without repacking other windows.
pub const ATLAS_SLOT_SLACK_PX: u32 = 64;
/// Hysteresis hold before shrinking down to a smaller Atlas tier.
pub const ATLAS_TIER_SHRINK_COOLDOWN: Duration = Duration::from_secs(2);

const UNFOCUSED_DOWNSCALE_STEPS: [f32; 5] = [0.75, 0.625, 0.50, 0.375, 0.25];
const BACKGROUND_DOWNSCALE_STEPS: [f32; 4] = [0.625, 0.50, 0.375, 0.25];
const DUAL_DOWNSCALE_STEPS: [(f32, f32); 8] = [
    (0.85, 0.50),
    (0.85, 0.375),
    (0.75, 0.50),
    (0.75, 0.375),
    (0.75, 0.25),
    (0.625, 0.375),
    (0.625, 0.25),
    (0.50, 0.25),
];

/// Input descriptor for a visible window scheduled to be packed into the GPU Atlas.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AtlasWindowTarget {
    pub window_id: u64,
    pub width: u32,
    pub height: u32,
    pub is_focused: bool,
    pub is_popup: bool,
    pub z_order: u32,
}

/// Desired Atlas capture state pushed from `HostCoherenceController` to the host encoder.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AtlasDesiredState {
    pub active: bool,
    pub targets: Vec<AtlasWindowTarget>,
    pub revision: u64,
}

/// Computed placement for one window inside the packed GPU Atlas texture.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AtlasPlacement {
    pub window_id: u64,
    pub atlas_rect: CoherenceWindowRect,
    pub slot_width: u32,
    pub slot_height: u32,
    pub src_width: u32,
    pub src_height: u32,
    pub needs_scale: bool,
}

/// Complete Atlas layout computed for one frame / topology.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AtlasLayout {
    pub atlas_width: u32,
    pub atlas_height: u32,
    pub placements: Vec<AtlasPlacement>,
    /// `true` when the canvas tier changed or any window moved slots (requires full canvas clear + re-blit).
    /// `false` when all windows stayed in their sticky reserved slots.
    pub full_repack: bool,
}

/// Published physical Atlas geometry exposed back to `HostCoherenceController` for snapshots.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PublishedAtlasLayout {
    pub atlas_width: u32,
    pub atlas_height: u32,
    pub rects: HashMap<u64, CoherenceWindowRect>,
    pub revision: u64,
}

impl PublishedAtlasLayout {
    pub fn from_layout(layout: &AtlasLayout, revision: u64) -> Self {
        let mut rects = HashMap::with_capacity(layout.placements.len());
        for p in &layout.placements {
            rects.insert(p.window_id, p.atlas_rect);
        }
        Self {
            atlas_width: layout.atlas_width,
            atlas_height: layout.atlas_height,
            rects,
            revision,
        }
    }
}

/// Thread-safe bidirectional bridge between `HostCoherenceController` and the Windows GPU Atlas
/// capture backend (zero-cost no-op on non-Atlas platforms or when Coherence Mode is off).
pub struct CoherenceAtlasBridge {
    desired_active: AtomicBool,
    published_active: AtomicBool,
    desired: Mutex<AtlasDesiredState>,
    published: Mutex<Option<PublishedAtlasLayout>>,
    encoder_wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    tracker_wake: Arc<Notify>,
}

impl Default for CoherenceAtlasBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl CoherenceAtlasBridge {
    pub fn new() -> Self {
        Self {
            desired_active: AtomicBool::new(false),
            published_active: AtomicBool::new(false),
            desired: Mutex::new(AtlasDesiredState::default()),
            published: Mutex::new(None),
            encoder_wake: Mutex::new(None),
            tracker_wake: Arc::new(Notify::new()),
        }
    }

    /// Registers the active encoder's wakeup callback (called on encoder start or display switch).
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub fn set_encoder_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        *self.encoder_wake.lock().unwrap_or_else(|p| p.into_inner()) = Some(wake.clone());
        if self.desired_active.load(Ordering::Acquire) {
            wake();
        }
    }

    /// Detaches any encoder wakeup callback.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub fn clear_encoder_wake(&self) {
        *self.encoder_wake.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    /// Fast lock-free check used by the encoder hot path and static RGB overlay guard.
    #[inline]
    pub fn is_desired_active(&self) -> bool {
        self.desired_active.load(Ordering::Acquire)
    }

    /// Fast lock-free check indicating the encoder is currently publishing Atlas frames.
    #[inline]
    pub fn is_published_active(&self) -> bool {
        self.published_active.load(Ordering::Acquire)
    }

    /// Updates desired Atlas activation and target window list; wakes the encoder on changes.
    pub fn update_desired(&self, active: bool, targets: Vec<AtlasWindowTarget>) {
        let effective_active = active && !targets.is_empty();
        let changed = {
            let mut guard = self.desired.lock().unwrap_or_else(|p| p.into_inner());
            if guard.active == effective_active && guard.targets == targets {
                false
            } else {
                guard.active = effective_active;
                guard.targets = targets;
                guard.revision = guard.revision.wrapping_add(1).max(1);
                true
            }
        };
        self.desired_active
            .store(effective_active, Ordering::Release);
        if changed {
            if !effective_active {
                self.publish_layout(None);
            }
            self.notify_encoder();
        }
    }

    /// Immediately deactivates Atlas mode (called when all Coherence peers disable or disconnect).
    pub fn deactivate(&self) {
        self.update_desired(false, Vec::new());
    }

    /// Clears published layout without changing desired targets (e.g., on display switch).
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub fn reset_published(&self) {
        self.publish_layout(None);
    }

    /// Returns a cloned snapshot of the current desired state for the encoder.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub fn desired_snapshot(&self) -> AtlasDesiredState {
        self.desired
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Publishes the active GPU Atlas dimensions and per-window rectangles (or `None` when
    /// reverting to normal monitor capture) and immediately wakes `HostCoherenceController`.
    pub fn publish_layout(&self, layout: Option<PublishedAtlasLayout>) {
        let is_some = layout.is_some();
        let changed = {
            let mut guard = self.published.lock().unwrap_or_else(|p| p.into_inner());
            if *guard == layout {
                false
            } else {
                *guard = layout;
                true
            }
        };
        self.published_active.store(is_some, Ordering::Release);
        if changed {
            self.tracker_wake.notify_one();
        }
    }

    /// Returns the latest published Atlas layout (if Atlas capture is actively producing frames).
    pub fn published_layout(&self) -> Option<PublishedAtlasLayout> {
        self.published
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Returns the async notification handle woken whenever the published Atlas layout changes.
    pub fn tracker_notify(&self) -> Arc<Notify> {
        Arc::clone(&self.tracker_wake)
    }

    /// Overlays the currently published Atlas dimensions and per-window `atlas_rect`s onto
    /// a freshly polled `CoherencePlatformSnapshot`.
    pub fn apply_to_snapshot(&self, snapshot: &mut CoherencePlatformSnapshot) {
        if let Some(published) = self.published_layout() {
            snapshot.atlas_width = Some(published.atlas_width);
            snapshot.atlas_height = Some(published.atlas_height);
            for win in &mut snapshot.windows {
                win.atlas_rect = published.rects.get(&win.window_id).copied();
            }
        } else {
            snapshot.atlas_width = None;
            snapshot.atlas_height = None;
            for win in &mut snapshot.windows {
                win.atlas_rect = None;
            }
        }
    }

    fn notify_encoder(&self) {
        let cb = self
            .encoder_wake
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(wake) = cb {
            wake();
        }
    }
}

/// Selects visible, non-minimized Coherence windows eligible for GPU Atlas capture,
/// prioritizing top-level windows over popups and enforcing the [`MAX_ATLAS_WINDOWS`] LRU cap.
///
/// Closed or minimized windows are immediately evicted from `lru_order`.
pub fn select_atlas_targets(
    windows: &[CoherenceWindowDescriptor],
    monitor_bounds: Option<(i32, i32, u32, u32)>,
    screen_width: u32,
    screen_height: u32,
    lru_order: &mut Vec<u64>,
) -> Vec<AtlasWindowTarget> {
    let scale_x = match monitor_bounds {
        Some((_, _, phys_w, _)) if phys_w > 0 && screen_width > 0 => {
            (phys_w as f32 / screen_width as f32).clamp(0.5, 4.0)
        }
        _ => 1.0,
    };
    let scale_y = match monitor_bounds {
        Some((_, _, _, phys_h)) if phys_h > 0 && screen_height > 0 => {
            (phys_h as f32 / screen_height as f32).clamp(0.5, 4.0)
        }
        _ => 1.0,
    };

    let mut top_level: Vec<&CoherenceWindowDescriptor> = Vec::new();
    let mut popups: Vec<&CoherenceWindowDescriptor> = Vec::new();
    let mut eligible_ids: HashSet<u64> = HashSet::new();

    for win in windows {
        if win.window_id == 0 || win.state == CoherenceWindowState::Minimized {
            continue;
        }
        if !win.is_popup {
            if win.bounds.width >= 16 && win.bounds.height >= 16 {
                eligible_ids.insert(win.window_id);
                top_level.push(win);
            }
        } else if win.bounds.width >= 32 && win.bounds.height >= 32 {
            eligible_ids.insert(win.window_id);
            popups.push(win);
        }
    }

    // Drop closed/minimized windows immediately from LRU tracking.
    lru_order.retain(|id| eligible_ids.contains(id));

    // If there are zero visible top-level windows, Atlas mode reverts cleanly to monitor capture.
    if top_level.is_empty() {
        lru_order.clear();
        return Vec::new();
    }

    // Touch focused window (and any newly visible windows) to MRU front.
    for win in top_level.iter().chain(popups.iter()) {
        if win.is_focused {
            lru_order.retain(|&id| id != win.window_id);
            lru_order.insert(0, win.window_id);
        } else if !lru_order.contains(&win.window_id) {
            lru_order.insert(0, win.window_id);
        }
    }

    let lru_rank = |id: u64| -> usize {
        lru_order
            .iter()
            .position(|&x| x == id)
            .unwrap_or(usize::MAX)
    };

    // Sort top-level windows: focused first, then MRU rank, then z_order.
    top_level.sort_by_key(|w| (!w.is_focused, lru_rank(w.window_id), w.z_order));
    popups.sort_by_key(|w| (!w.is_focused, lru_rank(w.window_id), w.z_order));

    let mut chosen: Vec<&CoherenceWindowDescriptor> = Vec::with_capacity(MAX_ATLAS_WINDOWS);
    for w in top_level.into_iter().chain(popups.into_iter()) {
        if chosen.len() >= MAX_ATLAS_WINDOWS {
            break;
        }
        chosen.push(w);
    }

    let chosen_ids: HashSet<u64> = chosen.iter().map(|w| w.window_id).collect();
    lru_order.retain(|id| chosen_ids.contains(id));

    chosen
        .into_iter()
        .map(|w| {
            let phys_w = ((w.bounds.width as f32 * scale_x).round() as u32).clamp(16, 8192);
            let phys_h = ((w.bounds.height as f32 * scale_y).round() as u32).clamp(16, 8192);
            AtlasWindowTarget {
                window_id: w.window_id,
                width: phys_w,
                height: phys_h,
                is_focused: w.is_focused,
                is_popup: w.is_popup,
                z_order: w.z_order,
            }
        })
        .collect()
}

/// Stateful shelf-packing planner with sticky slot slack and tier-shrink hysteresis.
pub struct AtlasLayoutPlanner {
    preferred_canvas: Option<(u32, u32)>,
    current_tier: Option<(u32, u32)>,
    current_slots: HashMap<u64, AtlasPlacement>,
    shrink_eligible_since: Option<Instant>,
    shrink_cooldown: Duration,
}

impl Default for AtlasLayoutPlanner {
    fn default() -> Self {
        Self::new()
    }
}

impl AtlasLayoutPlanner {
    pub fn new() -> Self {
        Self::with_shrink_cooldown(ATLAS_TIER_SHRINK_COOLDOWN)
    }

    pub fn with_preferred_canvas(width: u32, height: u32) -> Self {
        let clamped_w = (width.clamp(640, MAX_ATLAS_WIDTH) & !1).max(640);
        let clamped_h = (height.clamp(360, MAX_ATLAS_HEIGHT) & !1).max(360);
        Self {
            preferred_canvas: Some((clamped_w, clamped_h)),
            current_tier: Some((clamped_w, clamped_h)),
            current_slots: HashMap::new(),
            shrink_eligible_since: None,
            shrink_cooldown: ATLAS_TIER_SHRINK_COOLDOWN,
        }
    }

    pub fn with_shrink_cooldown(shrink_cooldown: Duration) -> Self {
        Self {
            preferred_canvas: None,
            current_tier: None,
            current_slots: HashMap::new(),
            shrink_eligible_since: None,
            shrink_cooldown,
        }
    }

    pub fn reset(&mut self) {
        self.current_tier = self.preferred_canvas;
        self.current_slots.clear();
        self.shrink_eligible_since = None;
    }

    /// Plans packed Atlas coordinates for `inputs`. Returns `None` when `inputs` is empty.
    pub fn plan(&mut self, inputs: &[AtlasWindowTarget], now: Instant) -> Option<AtlasLayout> {
        if inputs.is_empty() {
            self.reset();
            return None;
        }

        // Deduplicate by window_id and cap to MAX_ATLAS_WINDOWS.
        let mut unique: Vec<AtlasWindowTarget> =
            Vec::with_capacity(inputs.len().min(MAX_ATLAS_WINDOWS));
        let mut seen = HashSet::with_capacity(inputs.len());
        for item in inputs {
            if item.window_id == 0 || !seen.insert(item.window_id) {
                continue;
            }
            unique.push(AtlasWindowTarget {
                window_id: item.window_id,
                width: item.width.max(2),
                height: item.height.max(2),
                is_focused: item.is_focused,
                is_popup: item.is_popup,
                z_order: item.z_order,
            });
            if unique.len() >= MAX_ATLAS_WINDOWS {
                break;
            }
        }
        if unique.is_empty() {
            self.reset();
            return None;
        }

        let focused_id = resolve_focused_id(&unique);

        // Fast path: if the exact same window IDs are present and every window fits 1:1 inside
        // its previously reserved sticky slot (and wasn't previously scaled down), keep slots
        // stable so minor resizes never shift other windows or thrash tiers.
        if let Some((cur_w, cur_h)) = self.current_tier
            && self.current_slots.len() == unique.len()
            && unique.iter().all(|w| {
                self.current_slots.get(&w.window_id).is_some_and(|slot| {
                    !slot.needs_scale
                        && w.width <= slot.slot_width
                        && w.height <= slot.slot_height
                        && (slot.atlas_rect.x as u32) + w.width <= cur_w
                        && (slot.atlas_rect.y as u32) + w.height <= cur_h
                })
            })
        {
            // Check whether a strictly smaller tier could hold these windows at 1:1.
            let should_shrink = if self.preferred_canvas.is_some() {
                self.shrink_eligible_since = None;
                false
            } else {
                let smaller_tier = find_smallest_1to1_tier(&unique, focused_id, false);
                match smaller_tier {
                    Some((sw, sh)) if tier_area(sw, sh) < tier_area(cur_w, cur_h) => {
                        let since = *self.shrink_eligible_since.get_or_insert(now);
                        now.saturating_duration_since(since) >= self.shrink_cooldown
                    }
                    _ => {
                        self.shrink_eligible_since = None;
                        false
                    }
                }
            };

            if !should_shrink {
                let mut placements = Vec::with_capacity(unique.len());
                for w in &unique {
                    let prev = self.current_slots.get(&w.window_id).unwrap();
                    let updated = AtlasPlacement {
                        window_id: w.window_id,
                        atlas_rect: CoherenceWindowRect {
                            x: prev.atlas_rect.x,
                            y: prev.atlas_rect.y,
                            width: w.width,
                            height: w.height,
                        },
                        slot_width: prev.slot_width,
                        slot_height: prev.slot_height,
                        src_width: w.width,
                        src_height: w.height,
                        needs_scale: false,
                    };
                    placements.push(updated);
                }
                for p in &placements {
                    self.current_slots.insert(p.window_id, p.clone());
                }
                return Some(AtlasLayout {
                    atlas_width: cur_w,
                    atlas_height: cur_h,
                    placements,
                    full_repack: false,
                });
            }
        }

        // Full shelf pack across tiers.
        let layout = self.full_pack(&unique, focused_id, now);
        self.current_tier = Some((layout.atlas_width, layout.atlas_height));
        self.current_slots.clear();
        for p in &layout.placements {
            self.current_slots.insert(p.window_id, p.clone());
        }
        Some(layout)
    }

    fn full_pack(
        &mut self,
        unique: &[AtlasWindowTarget],
        focused_id: u64,
        now: Instant,
    ) -> AtlasLayout {
        if let Some((pref_w, pref_h)) = self.preferred_canvas {
            self.shrink_eligible_since = None;
            return pack_within_canvas(unique, focused_id, pref_w, pref_h, true);
        }

        // 1. Try 1:1 across fixed tiers (preferring slack first, then tight 1:1).
        if let Some((best_w, best_h)) = find_smallest_1to1_tier(unique, focused_id, false) {
            // Apply shrink hysteresis if current_tier is larger and cooldown has not expired.
            let target_tier = match self.current_tier {
                Some((cur_w, cur_h)) if tier_area(best_w, best_h) < tier_area(cur_w, cur_h) => {
                    let since = *self.shrink_eligible_since.get_or_insert(now);
                    if now.saturating_duration_since(since) >= self.shrink_cooldown {
                        self.shrink_eligible_since = None;
                        (best_w, best_h)
                    } else {
                        (cur_w, cur_h)
                    }
                }
                _ => {
                    self.shrink_eligible_since = None;
                    (best_w, best_h)
                }
            };

            let items_1to1 = build_scaled_items(unique, focused_id, 1.0, 1.0);
            if let Some(placements) = shelf_pack(
                &items_1to1,
                target_tier.0,
                target_tier.1,
                ATLAS_SLOT_SLACK_PX,
            )
            .or_else(|| shelf_pack(&items_1to1, target_tier.0, target_tier.1, 0))
            {
                return AtlasLayout {
                    atlas_width: target_tier.0,
                    atlas_height: target_tier.1,
                    placements,
                    full_repack: true,
                };
            }
        }

        // 2. Exceeds 3840x2160 at 1:1: pack into max 4K canvas prioritizing focused & active windows.
        self.shrink_eligible_since = None;
        pack_within_canvas(unique, focused_id, MAX_ATLAS_WIDTH, MAX_ATLAS_HEIGHT, false)
    }
}

fn priority_sorted_targets(
    unique: &[AtlasWindowTarget],
    focused_id: u64,
) -> Vec<AtlasWindowTarget> {
    let mut ranked = unique.to_vec();
    ranked.sort_by_key(|w| {
        (
            w.window_id != focused_id,
            w.is_popup,
            w.z_order,
            w.window_id,
        )
    });
    ranked
}

fn build_tiered_items(
    ranked: &[AtlasWindowTarget],
    full_count: usize,
    active_end: usize,
    active_scale: f32,
    background_scale: f32,
    canvas_w: u32,
    canvas_h: u32,
) -> Vec<PackItem> {
    ranked
        .iter()
        .enumerate()
        .map(|(idx, w)| {
            let scale = if idx < full_count {
                1.0
            } else if idx < active_end {
                active_scale
            } else {
                background_scale
            };
            let (raw_w, raw_h) = if (scale - 1.0).abs() < 1e-4 {
                (w.width, w.height)
            } else {
                (
                    round_even(w.width as f32 * scale).max(16),
                    round_even(w.height as f32 * scale).max(16),
                )
            };
            let (packed_width, packed_height) = fit_within_bounds(raw_w, raw_h, canvas_w, canvas_h);
            PackItem {
                window_id: w.window_id,
                src_width: w.width,
                src_height: w.height,
                packed_width,
                packed_height,
                is_focused: idx == 0,
                z_order: w.z_order,
            }
        })
        .collect()
}

fn pack_within_canvas(
    unique: &[AtlasWindowTarget],
    focused_id: u64,
    canvas_w: u32,
    canvas_h: u32,
    try_all_1to1: bool,
) -> AtlasLayout {
    let ranked = priority_sorted_targets(unique, focused_id);

    // 1. All windows at 1:1 (only if none needs clamping to canvas bounds).
    if try_all_1to1 {
        let items_1to1 = build_tiered_items(
            &ranked,
            ranked.len(),
            ranked.len(),
            1.0,
            1.0,
            canvas_w,
            canvas_h,
        );
        let fits_1to1 = items_1to1
            .iter()
            .all(|i| i.packed_width == i.src_width && i.packed_height == i.src_height);
        if fits_1to1
            && let Some(placements) =
                shelf_pack(&items_1to1, canvas_w, canvas_h, ATLAS_SLOT_SLACK_PX)
                    .or_else(|| shelf_pack(&items_1to1, canvas_w, canvas_h, 0))
        {
            return AtlasLayout {
                atlas_width: canvas_w,
                atlas_height: canvas_h,
                placements,
                full_repack: true,
            };
        }
    }

    // 2. Keep top-K priority windows (focused + active foreground) at full 1:1 while scaling only buried background windows.
    for full_k in [3usize, 2] {
        if ranked.len() > full_k {
            for &bg_scale in &BACKGROUND_DOWNSCALE_STEPS {
                let items =
                    build_tiered_items(&ranked, full_k, full_k, 1.0, bg_scale, canvas_w, canvas_h);
                if items[..full_k]
                    .iter()
                    .all(|i| i.packed_width == i.src_width && i.packed_height == i.src_height)
                    && let Some(placements) = shelf_pack(&items, canvas_w, canvas_h, 0)
                {
                    return AtlasLayout {
                        atlas_width: canvas_w,
                        atlas_height: canvas_h,
                        placements,
                        full_repack: true,
                    };
                }
            }
        }
    }

    // 3. Keep focused window at 1:1, top-2 active foreground windows sharp (0.85x / 0.75x), background compact.
    if ranked.len() > 2 {
        let active_end = ranked.len().min(3);
        for active_scale in [0.85f32, 0.75] {
            for bg_scale in [0.375f32, 0.25] {
                let items = build_tiered_items(
                    &ranked,
                    1,
                    active_end,
                    active_scale,
                    bg_scale,
                    canvas_w,
                    canvas_h,
                );
                if items[0].packed_width == items[0].src_width
                    && items[0].packed_height == items[0].src_height
                    && let Some(placements) = shelf_pack(&items, canvas_w, canvas_h, 0)
                {
                    return AtlasLayout {
                        atlas_width: canvas_w,
                        atlas_height: canvas_h,
                        placements,
                        full_repack: true,
                    };
                }
            }
        }
    }

    // 4. Focused window 1:1, all unfocused uniformly downscaled.
    for &unfocused_scale in &UNFOCUSED_DOWNSCALE_STEPS {
        let items = build_tiered_items(
            &ranked,
            1,
            ranked.len(),
            unfocused_scale,
            unfocused_scale,
            canvas_w,
            canvas_h,
        );
        if items[0].packed_width == items[0].src_width
            && items[0].packed_height == items[0].src_height
            && let Some(placements) = shelf_pack(&items, canvas_w, canvas_h, 0)
        {
            return AtlasLayout {
                atlas_width: canvas_w,
                atlas_height: canvas_h,
                placements,
                full_repack: true,
            };
        }
    }

    // 5. Extreme overlap: gently scale focused window too.
    for &(focused_scale, unfocused_scale) in &DUAL_DOWNSCALE_STEPS {
        let items = build_tiered_items(
            &ranked,
            0,
            1,
            focused_scale,
            unfocused_scale,
            canvas_w,
            canvas_h,
        );
        if let Some(placements) = shelf_pack(&items, canvas_w, canvas_h, 0) {
            return AtlasLayout {
                atlas_width: canvas_w,
                atlas_height: canvas_h,
                placements,
                full_repack: true,
            };
        }
    }

    // 6. Last-resort guard: pack highest-priority subset at 0.5x focused / 0.25x unfocused.
    let mut subset = ranked;
    while !subset.is_empty() {
        let items = build_tiered_items(&subset, 0, 1, 0.50, 0.25, canvas_w, canvas_h);
        if let Some(placements) = shelf_pack(&items, canvas_w, canvas_h, 0) {
            return AtlasLayout {
                atlas_width: canvas_w,
                atlas_height: canvas_h,
                placements,
                full_repack: true,
            };
        }
        subset.pop();
    }

    // Unreachable for valid inputs, but guarantee a safe non-empty fallback.
    let w0 = &unique[0];
    let (pw, ph) = fit_within_bounds(w0.width, w0.height, canvas_w, canvas_h);
    AtlasLayout {
        atlas_width: canvas_w,
        atlas_height: canvas_h,
        placements: vec![AtlasPlacement {
            window_id: w0.window_id,
            atlas_rect: CoherenceWindowRect {
                x: 0,
                y: 0,
                width: pw,
                height: ph,
            },
            slot_width: pw,
            slot_height: ph,
            src_width: w0.width,
            src_height: w0.height,
            needs_scale: pw != w0.width || ph != w0.height,
        }],
        full_repack: true,
    }
}

#[derive(Clone, Debug)]
struct PackItem {
    window_id: u64,
    src_width: u32,
    src_height: u32,
    packed_width: u32,
    packed_height: u32,
    is_focused: bool,
    z_order: u32,
}

fn resolve_focused_id(inputs: &[AtlasWindowTarget]) -> u64 {
    if let Some(f) = inputs.iter().find(|w| w.is_focused) {
        return f.window_id;
    }
    if let Some(top) = inputs
        .iter()
        .filter(|w| !w.is_popup)
        .min_by_key(|w| w.z_order)
    {
        return top.window_id;
    }
    inputs[0].window_id
}

fn tier_area(w: u32, h: u32) -> u64 {
    u64::from(w) * u64::from(h)
}

fn align_up(v: u32, align: u32) -> u32 {
    if align <= 1 {
        return v;
    }
    v.saturating_add(align - 1) / align * align
}

fn round_even(v: f32) -> u32 {
    let rounded = v.round().max(2.0) as u32;
    (rounded & !1).max(2)
}

fn fit_within_bounds(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w <= max_w && h <= max_h {
        return (w.max(2), h.max(2));
    }
    let scale = (max_w as f32 / w.max(1) as f32).min(max_h as f32 / h.max(1) as f32);
    let nw = round_even(w as f32 * scale).clamp(2, max_w);
    let nh = round_even(h as f32 * scale).clamp(2, max_h);
    (nw, nh)
}

fn build_scaled_items(
    inputs: &[AtlasWindowTarget],
    focused_id: u64,
    focused_scale: f32,
    unfocused_scale: f32,
) -> Vec<PackItem> {
    inputs
        .iter()
        .map(|w| {
            let is_focused = w.window_id == focused_id;
            let scale = if is_focused {
                focused_scale
            } else {
                unfocused_scale
            };
            let (raw_w, raw_h) = if (scale - 1.0).abs() < 1e-4 {
                (w.width, w.height)
            } else {
                (
                    round_even(w.width as f32 * scale).max(16),
                    round_even(w.height as f32 * scale).max(16),
                )
            };
            let (packed_width, packed_height) =
                fit_within_bounds(raw_w, raw_h, MAX_ATLAS_WIDTH, MAX_ATLAS_HEIGHT);
            PackItem {
                window_id: w.window_id,
                src_width: w.width,
                src_height: w.height,
                packed_width,
                packed_height,
                is_focused,
                z_order: w.z_order,
            }
        })
        .collect()
}

fn find_smallest_1to1_tier(
    inputs: &[AtlasWindowTarget],
    focused_id: u64,
    require_slack: bool,
) -> Option<(u32, u32)> {
    let items = build_scaled_items(inputs, focused_id, 1.0, 1.0);
    // Reject 1:1 if any individual window had to be clamped to fit 4K.
    if items
        .iter()
        .any(|i| i.packed_width != i.src_width || i.packed_height != i.src_height)
    {
        return None;
    }
    let slack = if require_slack {
        ATLAS_SLOT_SLACK_PX
    } else {
        0
    };
    for &(tw, th) in &ATLAS_TIERS {
        if shelf_pack(&items, tw, th, slack).is_some() {
            return Some((tw, th));
        }
    }
    None
}

/// Deterministic shelf packer (best-height-fit decreasing shelves) with `ATLAS_GUTTER_PX`
/// gutters, `ATLAS_ALIGN_PX` origin alignment, and optional per-slot `slack_px`.
fn shelf_pack(
    items: &[PackItem],
    canvas_w: u32,
    canvas_h: u32,
    slack_px: u32,
) -> Option<Vec<AtlasPlacement>> {
    let mut ordered = items.to_vec();
    // Sort by height descending (tie-break focused first, then width descending, then z_order)
    // so horizontal shelves pack tightly with minimal vertical waste.
    ordered.sort_by(|a, b| {
        b.packed_height
            .cmp(&a.packed_height)
            .then_with(|| b.is_focused.cmp(&a.is_focused))
            .then_with(|| b.packed_width.cmp(&a.packed_width))
            .then_with(|| a.z_order.cmp(&b.z_order))
            .then_with(|| a.window_id.cmp(&b.window_id))
    });

    struct Shelf {
        y: u32,
        height: u32,
        cursor_x: u32,
    }

    let mut shelves: Vec<Shelf> = Vec::new();
    let mut used_y: u32 = 0;
    let mut placements: Vec<AtlasPlacement> = Vec::with_capacity(ordered.len());

    for item in &ordered {
        if item.packed_width > canvas_w || item.packed_height > canvas_h {
            return None;
        }
        let slot_w = (item.packed_width.saturating_add(slack_px)).min(canvas_w);
        let slot_h = (item.packed_height.saturating_add(slack_px)).min(canvas_h);

        // Try existing shelves (Best-Height-Fit: smallest shelf height >= slot_h that fits width).
        let mut best_shelf: Option<usize> = None;
        let mut best_waste = u32::MAX;
        for (idx, shelf) in shelves.iter().enumerate() {
            let start_x = if shelf.cursor_x == 0 {
                0
            } else {
                align_up(
                    shelf.cursor_x.saturating_add(ATLAS_GUTTER_PX),
                    ATLAS_ALIGN_PX,
                )
            };
            if slot_h <= shelf.height && start_x.saturating_add(slot_w) <= canvas_w {
                let waste = shelf.height - slot_h;
                if waste < best_waste {
                    best_waste = waste;
                    best_shelf = Some(idx);
                }
            }
        }

        let (x, y, effective_slot_h) = if let Some(idx) = best_shelf {
            let shelf = &mut shelves[idx];
            let start_x = if shelf.cursor_x == 0 {
                0
            } else {
                align_up(
                    shelf.cursor_x.saturating_add(ATLAS_GUTTER_PX),
                    ATLAS_ALIGN_PX,
                )
            };
            shelf.cursor_x = start_x.saturating_add(slot_w);
            (start_x, shelf.y, shelf.height)
        } else {
            let start_y = if shelves.is_empty() {
                0
            } else {
                align_up(used_y.saturating_add(ATLAS_GUTTER_PX), ATLAS_ALIGN_PX)
            };
            if start_y.saturating_add(slot_h) > canvas_h {
                return None;
            }
            shelves.push(Shelf {
                y: start_y,
                height: slot_h,
                cursor_x: slot_w,
            });
            used_y = start_y.saturating_add(slot_h);
            (0, start_y, slot_h)
        };

        placements.push(AtlasPlacement {
            window_id: item.window_id,
            atlas_rect: CoherenceWindowRect {
                x: x as i32,
                y: y as i32,
                width: item.packed_width,
                height: item.packed_height,
            },
            slot_width: slot_w,
            slot_height: effective_slot_h,
            src_width: item.src_width,
            src_height: item.src_height,
            needs_scale: item.packed_width != item.src_width
                || item.packed_height != item.src_height,
        });
    }

    Some(placements)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_target(
        window_id: u64,
        width: u32,
        height: u32,
        is_focused: bool,
        z_order: u32,
    ) -> AtlasWindowTarget {
        AtlasWindowTarget {
            window_id,
            width,
            height,
            is_focused,
            is_popup: false,
            z_order,
        }
    }

    fn assert_valid_non_overlapping(layout: &AtlasLayout) {
        assert!(
            layout.atlas_width <= MAX_ATLAS_WIDTH && layout.atlas_height <= MAX_ATLAS_HEIGHT,
            "atlas {}x{} exceeded 4K cap",
            layout.atlas_width,
            layout.atlas_height
        );
        assert!(
            ATLAS_TIERS.contains(&(layout.atlas_width, layout.atlas_height)),
            "atlas {}x{} must be one of the fixed tiers",
            layout.atlas_width,
            layout.atlas_height
        );
        for (i, a) in layout.placements.iter().enumerate() {
            assert!(a.atlas_rect.x >= 0 && a.atlas_rect.y >= 0);
            assert!(a.atlas_rect.width >= 2 && a.atlas_rect.height >= 2);
            assert!(
                a.atlas_rect.right() <= i64::from(layout.atlas_width),
                "placement {} exceeds atlas width",
                a.window_id
            );
            assert!(
                a.atlas_rect.bottom() <= i64::from(layout.atlas_height),
                "placement {} exceeds atlas height",
                a.window_id
            );
            assert_eq!(a.atlas_rect.x as u32 % ATLAS_ALIGN_PX, 0);
            assert_eq!(a.atlas_rect.y as u32 % ATLAS_ALIGN_PX, 0);
            for b in &layout.placements[i + 1..] {
                let separated = a.atlas_rect.right() + i64::from(ATLAS_GUTTER_PX)
                    <= i64::from(b.atlas_rect.x)
                    || b.atlas_rect.right() + i64::from(ATLAS_GUTTER_PX)
                        <= i64::from(a.atlas_rect.x)
                    || a.atlas_rect.bottom() + i64::from(ATLAS_GUTTER_PX)
                        <= i64::from(b.atlas_rect.y)
                    || b.atlas_rect.bottom() + i64::from(ATLAS_GUTTER_PX)
                        <= i64::from(a.atlas_rect.y);
                assert!(
                    separated,
                    "placements {} ({:?}) and {} ({:?}) overlap or violate gutter",
                    a.window_id, a.atlas_rect, b.window_id, b.atlas_rect
                );
            }
        }
    }

    #[test]
    fn coherence_atlas_tier_selection_and_shelf_packing() {
        let mut planner = AtlasLayoutPlanner::new();
        let t0 = Instant::now();

        // Two compact windows fit cleanly in 1920x1080 at 1:1.
        let small = vec![
            make_target(1, 800, 600, true, 0),
            make_target(2, 900, 700, false, 1),
        ];
        let l1 = planner.plan(&small, t0).expect("1080p tier");
        assert_eq!((l1.atlas_width, l1.atlas_height), (1920, 1080));
        assert!(l1.full_repack);
        assert!(l1.placements.iter().all(|p| !p.needs_scale));
        assert_valid_non_overlapping(&l1);

        // Minor resize within slack (+32px) keeps exact same tier, exact same (x, y) origins,
        // and sets full_repack = false (zero thrash!).
        let resized_minor = vec![
            make_target(1, 832, 624, true, 0),
            make_target(2, 900, 700, false, 1),
        ];
        let l2 = planner
            .plan(&resized_minor, t0 + Duration::from_millis(50))
            .expect("sticky slot");
        assert_eq!((l2.atlas_width, l2.atlas_height), (1920, 1080));
        assert!(!l2.full_repack);
        let p2_old = l1.placements.iter().find(|p| p.window_id == 2).unwrap();
        let p2_new = l2.placements.iter().find(|p| p.window_id == 2).unwrap();
        assert_eq!(p2_old.atlas_rect, p2_new.atlas_rect);
        assert_valid_non_overlapping(&l2);

        // Adding a third large window steps up to 2560x1440 at 1:1.
        let medium = vec![
            make_target(1, 1200, 800, true, 0),
            make_target(2, 1200, 800, false, 1),
            make_target(3, 1000, 500, false, 2),
        ];
        let l3 = planner
            .plan(&medium, t0 + Duration::from_millis(100))
            .expect("1440p tier");
        assert_eq!((l3.atlas_width, l3.atlas_height), (2560, 1440));
        assert!(l3.placements.iter().all(|p| !p.needs_scale));
        assert_valid_non_overlapping(&l3);

        // Shrinking back to small does NOT immediately thrash down to 1080p before cooldown.
        let l4 = planner
            .plan(&small, t0 + Duration::from_millis(500))
            .expect("hysteresis hold");
        assert_eq!((l4.atlas_width, l4.atlas_height), (2560, 1440));
        assert_valid_non_overlapping(&l4);

        // After shrink cooldown elapses, cleanly shrinks back down to 1920x1080.
        let l5 = planner
            .plan(&small, t0 + Duration::from_secs(3))
            .expect("shrink after cooldown");
        assert_eq!((l5.atlas_width, l5.atlas_height), (1920, 1080));
        assert_valid_non_overlapping(&l5);
    }

    #[test]
    fn coherence_atlas_unfocused_downscaling_keeps_focused_1to1_under_4k_cap() {
        let mut planner = AtlasLayoutPlanner::new();
        let t0 = Instant::now();

        // Four 2560x1400 maximized 1440p windows exceed 3840x2160 at 1:1.
        // Focused window (#10) MUST remain full 1:1 (2560x1400) while unfocused (#11..#13)
        // scale down automatically to fit inside 3840x2160.
        let huge_1440p = vec![
            make_target(10, 2560, 1400, true, 0),
            make_target(11, 2560, 1400, false, 1),
            make_target(12, 2560, 1400, false, 2),
            make_target(13, 2560, 1400, false, 3),
        ];
        let layout = planner.plan(&huge_1440p, t0).expect("4k downscaled layout");
        assert_eq!((layout.atlas_width, layout.atlas_height), (3840, 2160));
        assert_eq!(layout.placements.len(), 4);
        assert_valid_non_overlapping(&layout);

        let focused = layout
            .placements
            .iter()
            .find(|p| p.window_id == 10)
            .expect("focused placement");
        assert_eq!(focused.atlas_rect.width, 2560);
        assert_eq!(focused.atlas_rect.height, 1400);
        assert!(!focused.needs_scale, "focused window must stay 1:1");

        for unfocused_id in [11, 12, 13] {
            let p = layout
                .placements
                .iter()
                .find(|p| p.window_id == unfocused_id)
                .expect("unfocused placement");
            assert!(p.needs_scale, "unfocused window should be downscaled");
            assert!(p.atlas_rect.width < 2560 && p.atlas_rect.height < 1400);
        }

        // Extreme case: 3 maximized 4K windows (3840x2112 each) must still pack cleanly <= 3840x2160.
        let huge_4k = vec![
            make_target(20, 3840, 2112, true, 0),
            make_target(21, 3840, 2112, false, 1),
            make_target(22, 3840, 2112, false, 2),
        ];
        let layout_4k = planner
            .plan(&huge_4k, t0 + Duration::from_secs(1))
            .expect("4k dual-scale layout");
        assert_eq!(
            (layout_4k.atlas_width, layout_4k.atlas_height),
            (3840, 2160)
        );
        assert_eq!(layout_4k.placements.len(), 3);
        assert_valid_non_overlapping(&layout_4k);
    }

    #[test]
    fn coherence_atlas_empty_and_minimized_fallback_and_lru_cap() {
        let mut planner = AtlasLayoutPlanner::new();
        let t0 = Instant::now();
        assert!(planner.plan(&[], t0).is_none());

        let make_desc =
            |id: u64, state: CoherenceWindowState, focused: bool| CoherenceWindowDescriptor {
                window_id: id,
                owner_id: None,
                pid: 100 + id as u32,
                title: format!("App {id}"),
                app_name: "App".into(),
                bounds: CoherenceWindowRect {
                    x: 10,
                    y: 20,
                    width: 800,
                    height: 600,
                },
                atlas_rect: None,
                z_order: id as u32,
                state,
                is_popup: false,
                is_focused: focused,
            };

        // All minimized -> empty target list -> falls back cleanly to normal monitor capture.
        let mut lru = Vec::new();
        let all_min = vec![
            make_desc(1, CoherenceWindowState::Minimized, false),
            make_desc(2, CoherenceWindowState::Minimized, false),
        ];
        let selected_min = select_atlas_targets(&all_min, None, 1920, 1080, &mut lru);
        assert!(selected_min.is_empty());
        assert!(lru.is_empty());

        // 16 visible windows -> capped at MAX_ATLAS_WINDOWS (12), focused window always kept.
        let many: Vec<CoherenceWindowDescriptor> = (1..=16)
            .map(|id| make_desc(id, CoherenceWindowState::Normal, id == 15))
            .collect();
        let selected_many =
            select_atlas_targets(&many, Some((0, 0, 3840, 2160)), 2560, 1440, &mut lru);
        assert_eq!(selected_many.len(), MAX_ATLAS_WINDOWS);
        assert_eq!(selected_many[0].window_id, 15);
        // DPI scaling 3840/2560 = 1.5x -> 800*1.5 = 1200, 600*1.5 = 900.
        assert_eq!(selected_many[0].width, 1200);
        assert_eq!(selected_many[0].height, 900);

        // Bridge overlay & deactivate test.
        let bridge = CoherenceAtlasBridge::new();
        assert!(!bridge.is_desired_active());
        bridge.update_desired(true, selected_many);
        assert!(bridge.is_desired_active());
        let mut snap = CoherencePlatformSnapshot {
            screen_width: 2560,
            screen_height: 1440,
            atlas_width: None,
            atlas_height: None,
            windows: vec![make_desc(15, CoherenceWindowState::Normal, true)],
        };
        let mut rects = HashMap::new();
        rects.insert(
            15,
            CoherenceWindowRect {
                x: 0,
                y: 0,
                width: 1200,
                height: 900,
            },
        );
        bridge.publish_layout(Some(PublishedAtlasLayout {
            atlas_width: 2560,
            atlas_height: 1440,
            rects,
            revision: 1,
        }));
        bridge.apply_to_snapshot(&mut snap);
        assert_eq!(snap.atlas_width, Some(2560));
        assert_eq!(snap.atlas_height, Some(1440));
        assert_eq!(
            snap.windows[0].atlas_rect,
            Some(CoherenceWindowRect {
                x: 0,
                y: 0,
                width: 1200,
                height: 900,
            })
        );

        bridge.deactivate();
        assert!(!bridge.is_desired_active());
        assert!(!bridge.is_published_active());
        bridge.apply_to_snapshot(&mut snap);
        assert_eq!(snap.atlas_width, None);
        assert_eq!(snap.atlas_height, None);
        assert_eq!(snap.windows[0].atlas_rect, None);
    }

    #[test]
    fn preferred_canvas_pins_tier_to_encoder_resolution() {
        let mut planner = AtlasLayoutPlanner::with_preferred_canvas(3840, 2160);
        let inputs = vec![
            AtlasWindowTarget {
                window_id: 1,
                width: 960,
                height: 600,
                is_focused: true,
                is_popup: false,
                z_order: 0,
            },
            AtlasWindowTarget {
                window_id: 2,
                width: 800,
                height: 520,
                is_focused: false,
                is_popup: false,
                z_order: 1,
            },
        ];
        let layout = planner
            .plan(&inputs, Instant::now())
            .expect("layout should pack");
        // Must stay locked on encoder 4K canvas (never shrinking to 1920x1080) and keep both 1:1.
        assert_eq!((layout.atlas_width, layout.atlas_height), (3840, 2160));
        assert!(layout.placements.iter().all(|p| !p.needs_scale));
    }

    #[test]
    fn priority_tiered_scaling_keeps_foreground_windows_sharp_over_background() {
        let mut planner = AtlasLayoutPlanner::with_preferred_canvas(3840, 2160);
        // 6 large 4K-desktop windows: 1 focused + 2 active + 3 buried background.
        let inputs: Vec<AtlasWindowTarget> = (1..=6)
            .map(|idx| AtlasWindowTarget {
                window_id: idx,
                width: 1800,
                height: 1100,
                is_focused: idx == 1,
                is_popup: false,
                z_order: idx as u32,
            })
            .collect();
        let layout = planner
            .plan(&inputs, Instant::now())
            .expect("layout should pack");
        assert_eq!((layout.atlas_width, layout.atlas_height), (3840, 2160));

        let scale_of = |wid: u64| -> f32 {
            let p = layout
                .placements
                .iter()
                .find(|p| p.window_id == wid)
                .unwrap();
            p.atlas_rect.width as f32 / p.src_width as f32
        };
        // Focused + front active windows remain sharp (>= 0.75x; focused is 1.0x), strictly
        // sharper than buried background windows which absorb the downscale.
        assert!(scale_of(1) >= 0.99, "focused window should stay 1:1");
        assert!(
            scale_of(2) >= 0.74,
            "top active window should stay sharp (>=0.75x), got {}",
            scale_of(2)
        );
        assert!(
            scale_of(2) > scale_of(5),
            "active window ({}) should stay sharper than background ({})",
            scale_of(2),
            scale_of(5)
        );
    }
}
