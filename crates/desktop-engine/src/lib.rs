//! Shared, GPUI-free Remote.rs desktop engine.
//!
//! Consumed by `crates/desktop-ffi` to drive native macOS (SwiftUI/AppKit) and
//! Windows (Win32/DirectComposition/Direct2D) shells with zero-copy GPU video
//! handoff, coalesced non-blocking event wakeups, and zero idle overhead when
//! optional features (Replay DVR, Coherence, Static-RGB, Soft KVM, Sidecar) are off.

pub mod account;
pub mod account_runtime;
pub mod audio;
pub mod cli;
pub mod clipboard;
pub mod codec;
pub mod coherence;
pub mod coherence_atlas;
pub mod coherence_runtime;
pub mod debug;
pub mod discovery;
pub mod events;
pub mod gamepad;
pub mod headless;
pub mod herdr;
pub mod host;
pub mod host_service;
pub mod i18n;
pub mod input_worker;
pub mod kvm_sidecar;
pub mod linux_service;
pub mod macos_service;
pub mod mcp;
pub mod metrics;
pub mod pacing;
pub mod platform;
pub mod preview_capture;
pub mod privacy;
pub mod replay;
pub mod replay_dvr;
pub mod settings;
pub mod sharing;
pub mod sidecar;
pub mod soft_kvm;
pub mod static_overlay;
pub mod video;
pub mod viewer;
pub mod viewer_session;
pub mod webrtc_http;
pub mod windows_service;

use std::{
    ffi::c_void,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use tokio::runtime::{Builder, Runtime};

use crate::{
    account::AccountService,
    discovery::DiscoveryController,
    events::{EngineEvent, EngineEventKind, EventBus, VideoWakeCallbackFn, WakeCallbackFn},
    herdr::AgentHub,
    host::HostController,
    kvm_sidecar::KvmController,
    settings::SettingsStore,
    video::EngineGpuContext,
    viewer::SessionManager,
};

pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct EngineConfig {
    pub config_dir: Option<PathBuf>,
    pub account_server_url: Option<String>,
    pub debug_log_path: Option<PathBuf>,
    pub wake_callback: Option<WakeCallbackFn>,
    pub wake_user_data: *mut c_void,
    pub video_wake_callback: Option<VideoWakeCallbackFn>,
    pub video_wake_user_data: *mut c_void,
    pub d3d11_device: *mut c_void,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            config_dir: None,
            account_server_url: None,
            debug_log_path: None,
            wake_callback: None,
            wake_user_data: std::ptr::null_mut(),
            video_wake_callback: None,
            video_wake_user_data: std::ptr::null_mut(),
            d3d11_device: std::ptr::null_mut(),
        }
    }
}

pub struct DesktopEngine {
    runtime: Mutex<Option<Runtime>>,
    events: Arc<EventBus>,
    settings: SettingsStore,
    gpu: Arc<EngineGpuContext>,
    account: AccountService,
    discovery: DiscoveryController,
    host: Arc<HostController>,
    sessions: SessionManager,
    kvm: KvmController,
    agents: Arc<AgentHub>,
    shut_down: AtomicBool,
}

impl DesktopEngine {
    pub fn create(config: EngineConfig) -> Result<Self> {
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("remoters-engine")
            .enable_all()
            .build()
            .context("Failed to initialize Tokio runtime for DesktopEngine.")?;

        let settings = SettingsStore::open(config.config_dir.as_deref())?;
        let events = Arc::new(EventBus::new(
            config.wake_callback,
            config.wake_user_data,
            config.video_wake_callback,
            config.video_wake_user_data,
        ));
        let gpu = Arc::new(EngineGpuContext::new());
        if !config.d3d11_device.is_null() {
            // SAFETY: Caller passes a valid `ID3D11Device*` (or null) per C-ABI contract.
            unsafe {
                gpu.set_d3d11_device(config.d3d11_device)?;
            }
        }

        let handle = runtime.handle().clone();
        let host = Arc::new(HostController::new(Arc::clone(&events), handle.clone()));
        let account = AccountService::new(
            settings.config_dir().to_path_buf(),
            config.account_server_url,
            Arc::clone(&events),
            Arc::clone(&host),
            handle.clone(),
        );
        let discovery = DiscoveryController::new(Arc::clone(&events));
        let sessions = SessionManager::new(Arc::clone(&events), Arc::clone(&gpu), handle.clone());
        let kvm = KvmController::new(settings.config_dir(), Arc::clone(&events));
        let agents = AgentHub::new(Arc::clone(&events), handle);

        Ok(Self {
            runtime: Mutex::new(Some(runtime)),
            events,
            settings,
            gpu,
            account,
            discovery,
            host,
            sessions,
            kvm,
            agents,
            shut_down: AtomicBool::new(false),
        })
    }

    pub fn events(&self) -> &Arc<EventBus> {
        &self.events
    }

    pub fn poll_event(&self) -> Option<EngineEvent> {
        self.events.poll()
    }

    pub fn settings(&self) -> &SettingsStore {
        &self.settings
    }

    pub fn gpu(&self) -> &EngineGpuContext {
        &self.gpu
    }

    pub fn account(&self) -> &AccountService {
        &self.account
    }

    pub fn discovery(&self) -> &DiscoveryController {
        &self.discovery
    }

    pub fn host(&self) -> &HostController {
        &self.host
    }

    pub fn sessions(&self) -> &SessionManager {
        &self.sessions
    }

    pub fn kvm(&self) -> &KvmController {
        &self.kvm
    }

    pub fn agents(&self) -> &Arc<AgentHub> {
        &self.agents
    }

    pub fn runtime_handle(&self) -> Result<tokio::runtime::Handle> {
        let guard = self.runtime.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .as_ref()
            .map(|rt| rt.handle().clone())
            .ok_or_else(|| anyhow::anyhow!("Engine has already shut down."))
    }

    pub fn check_for_updates(&self, manual: bool) -> Result<()> {
        let handle = self.runtime_handle()?;
        let events = Arc::clone(&self.events);
        handle.spawn(async move {
            events.emit_json(
                EngineEventKind::UpdateStateChanged,
                0,
                &serde_json::json!({ "phase": "checking", "manual": manual }),
            );
            match remoters_core::update::check_for_update(ENGINE_VERSION).await {
                Ok(res) => {
                    events.emit_json(
                        EngineEventKind::UpdateStateChanged,
                        0,
                        &serde_json::json!({
                            "phase": if res.update_available { "available" } else { "up_to_date" },
                            "manual": manual,
                            "current_version": res.current_version,
                            "latest": res.latest,
                        }),
                    );
                }
                Err(err) => {
                    events.emit_json(
                        EngineEventKind::UpdateStateChanged,
                        0,
                        &serde_json::json!({
                            "phase": "error",
                            "manual": manual,
                            "error": err.to_string(),
                        }),
                    );
                }
            }
        });
        Ok(())
    }

    pub fn download_and_install_update(&self) -> Result<()> {
        let _ = self.runtime_handle()?;
        self.events.emit_json(
            EngineEventKind::UpdateStateChanged,
            0,
            &serde_json::json!({
                "phase": "error",
                "error": "No verified update release selected yet. Run check_for_updates first."
            }),
        );
        Ok(())
    }

    /// Gracefully stops all sessions, discovery, host, wake callbacks, and the Tokio runtime.
    ///
    /// Guarantees:
    /// - Both `wake_callback` and `video_wake_callback` are synchronously silenced before return.
    /// - All background runtime tasks terminate within bounded shutdown timeout (0 leaked threads).
    pub fn shutdown(&self) {
        if self.shut_down.swap(true, Ordering::AcqRel) {
            return;
        }
        self.events.silence_wake();
        self.agents.shutdown();
        self.sessions.close_all();
        self.host.stop_host();
        self.discovery.shutdown();
        self.gpu.clear();
        if let Some(rt) = self
            .runtime
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            rt.shutdown_timeout(Duration::from_secs(2));
        }
    }
}

impl Drop for DesktopEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}
