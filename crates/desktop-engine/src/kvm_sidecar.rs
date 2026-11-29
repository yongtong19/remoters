use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, Result};
use remoters_core::kvm::{KvmTopology, SidecarDisplaySpec};
use serde::Serialize;

use crate::events::{EngineEventKind, EventBus};

const KVM_TOPOLOGY_FILENAME: &str = "kvm_topology.json";

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct KvmStateDto {
    pub enabled: bool,
    pub active_peer: Option<String>,
    pub edge_locked: bool,
    pub topology: KvmTopology,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum SidecarPhaseDto {
    Inactive,
    Requesting {
        spec: SidecarDisplaySpec,
    },
    Active {
        display_id: String,
        spec: SidecarDisplaySpec,
    },
    Rejected {
        reason: String,
    },
}

impl Default for SidecarPhaseDto {
    fn default() -> Self {
        Self::Inactive
    }
}

/// Zero-idle-overhead Soft KVM topology & runtime state controller.
pub struct KvmController {
    topology_path: PathBuf,
    enabled: AtomicBool,
    topology: Mutex<KvmTopology>,
    events: Arc<EventBus>,
}

impl KvmController {
    pub fn new(config_dir: &Path, events: Arc<EventBus>) -> Self {
        let topology_path = config_dir.join(KVM_TOPOLOGY_FILENAME);
        let topology = load_topology_from_path(&topology_path);
        Self {
            topology_path,
            enabled: AtomicBool::new(false),
            topology: Mutex::new(topology),
            events,
        }
    }

    pub fn topology(&self) -> KvmTopology {
        self.topology
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn save_topology(&self, topology: KvmTopology) -> Result<()> {
        topology.validate()?;
        save_topology_to_path(&self.topology_path, &topology)?;
        *self.topology.lock().unwrap_or_else(|p| p.into_inner()) = topology;
        let dto = self.state_dto();
        self.events
            .emit_json(EngineEventKind::KvmStateChanged, 0, &dto);
        Ok(())
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
        let dto = self.state_dto();
        self.events
            .emit_json(EngineEventKind::KvmStateChanged, 0, &dto);
    }

    pub fn state_dto(&self) -> KvmStateDto {
        KvmStateDto {
            enabled: self.enabled.load(Ordering::Acquire),
            active_peer: None,
            edge_locked: false,
            topology: self.topology(),
        }
    }
}

pub fn load_topology_from_path(path: &Path) -> KvmTopology {
    let Ok(raw) = fs::read_to_string(path) else {
        return KvmTopology::default();
    };
    let Ok(topology) = serde_json::from_str::<KvmTopology>(&raw) else {
        return KvmTopology::default();
    };
    if topology.validate().is_ok() {
        topology
    } else {
        KvmTopology::default()
    }
}

pub fn save_topology_to_path(path: &Path, topology: &KvmTopology) -> Result<()> {
    topology.validate()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_vec_pretty(topology).context("Failed to serialize KVM topology.")?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json)?;
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}
