use std::sync::Arc;

use anyhow::Result;
use remoters_core::{replay::ReplaySnapshot, video::Format};
use tokio::sync::Notify;

pub use remoters_desktop_engine::replay_dvr::{
    ReplayDvr, ReplaySaveJob, RewindController as EngineRewindController, SavedClipToast,
    default_replay_dir, reveal_clip_in_folder,
};

pub struct RewindController(EngineRewindController);

impl std::ops::Deref for RewindController {
    type Target = EngineRewindController;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for RewindController {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl RewindController {
    pub fn enter(
        snapshot: ReplaySnapshot,
        format: Format,
        saved_audio_muted: bool,
        wake: Arc<Notify>,
        _window: &gpui::Window,
    ) -> Result<Self> {
        #[cfg(target_os = "windows")]
        let device = _window
            .d3d11_device()
            .ok_or_else(|| anyhow::anyhow!("Window has no Direct3D device for rewind decoder."))?;
        EngineRewindController::enter(
            snapshot,
            format,
            saved_audio_muted,
            wake,
            #[cfg(target_os = "windows")]
            device,
        )
        .map(Self)
    }

    pub fn fixture(duration_secs: u32, behind_live_ms: u64, playing: bool) -> Self {
        Self(EngineRewindController::fixture(
            duration_secs,
            behind_live_ms,
            playing,
        ))
    }
}
