use std::sync::Mutex;

use anyhow::{Result, bail};
use remoters_core::{
    CoherenceAppEntry, CoherenceHostEvent, CoherenceViewerCommand, CoherenceWindowDescriptor,
};
use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HostOs {
    #[default]
    Unknown,
    Macos,
    Windows,
    Linux,
}

impl HostOs {
    pub const fn to_u32(self) -> u32 {
        match self {
            Self::Unknown => 0,
            Self::Macos => 1,
            Self::Windows => 2,
            Self::Linux => 3,
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "macos" | "darwin" | "osx" => Self::Macos,
            "windows" | "win32" | "win" => Self::Windows,
            "linux" => Self::Linux,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct CoherenceSnapshotDto {
    pub enabled: bool,
    pub generation: u64,
    pub screen_width: u32,
    pub screen_height: u32,
    pub host_os: HostOs,
    pub windows: Vec<CoherenceWindowDescriptor>,
    pub apps: Vec<CoherenceAppEntry>,
}

struct ActiveCoherence {
    generation: u64,
    screen_width: u32,
    screen_height: u32,
    windows: Vec<CoherenceWindowDescriptor>,
    apps: Vec<CoherenceAppEntry>,
}

/// Zero-idle-overhead client Coherence Mode state (`Option<ActiveCoherence>` -> `None` when off).
#[derive(Default)]
pub struct CoherenceSessionState {
    host_os: Mutex<HostOs>,
    active: Mutex<Option<ActiveCoherence>>,
}

impl CoherenceSessionState {
    pub fn new(host_os: HostOs) -> Self {
        Self {
            host_os: Mutex::new(host_os),
            active: Mutex::new(None),
        }
    }

    pub fn set_host_os(&self, host_os: HostOs) {
        *self.host_os.lock().unwrap_or_else(|p| p.into_inner()) = host_os;
    }

    pub fn is_enabled(&self) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some()
    }

    pub fn set_enabled(&self, enabled: bool) -> CoherenceSnapshotDto {
        {
            let mut guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
            if enabled {
                guard.get_or_insert_with(|| ActiveCoherence {
                    generation: 0,
                    screen_width: 1920,
                    screen_height: 1080,
                    windows: Vec::new(),
                    apps: Vec::new(),
                });
            } else {
                // Free 100% of Coherence window/app buffers when disabled.
                *guard = None;
            }
        }
        self.snapshot()
    }

    pub fn apply_host_event(&self, event: CoherenceHostEvent) -> CoherenceSnapshotDto {
        {
            let mut guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
            match event {
                CoherenceHostEvent::ModeChanged { enabled } => {
                    if enabled {
                        guard.get_or_insert_with(|| ActiveCoherence {
                            generation: 0,
                            screen_width: 1920,
                            screen_height: 1080,
                            windows: Vec::new(),
                            apps: Vec::new(),
                        });
                    } else {
                        *guard = None;
                    }
                }
                CoherenceHostEvent::Snapshot {
                    generation,
                    screen_width,
                    screen_height,
                    windows,
                } => {
                    let state = guard.get_or_insert_with(|| ActiveCoherence {
                        generation: 0,
                        screen_width,
                        screen_height,
                        windows: Vec::new(),
                        apps: Vec::new(),
                    });
                    if generation >= state.generation {
                        state.generation = generation;
                        state.screen_width = screen_width;
                        state.screen_height = screen_height;
                        state.windows = windows;
                    }
                }
                CoherenceHostEvent::AppsList { apps } => {
                    if let Some(state) = guard.as_mut() {
                        state.apps = apps;
                    }
                }
            }
        }
        self.snapshot()
    }

    pub fn validate_command(&self, cmd: &CoherenceViewerCommand) -> Result<()> {
        match cmd {
            CoherenceViewerCommand::SetMode { .. } | CoherenceViewerCommand::ListApps => Ok(()),
            _ => {
                if !self.is_enabled() {
                    bail!("Coherence Mode is not active for this session.");
                }
                Ok(())
            }
        }
    }

    pub fn snapshot(&self) -> CoherenceSnapshotDto {
        let host_os = *self.host_os.lock().unwrap_or_else(|p| p.into_inner());
        let guard = self.active.lock().unwrap_or_else(|p| p.into_inner());
        match guard.as_ref() {
            Some(state) => CoherenceSnapshotDto {
                enabled: true,
                generation: state.generation,
                screen_width: state.screen_width,
                screen_height: state.screen_height,
                host_os,
                windows: state.windows.clone(),
                apps: state.apps.clone(),
            },
            None => CoherenceSnapshotDto {
                enabled: false,
                generation: 0,
                screen_width: 0,
                screen_height: 0,
                host_os,
                windows: Vec::new(),
                apps: Vec::new(),
            },
        }
    }
}
