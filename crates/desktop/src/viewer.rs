use std::{net::SocketAddrV4, sync::Arc};

use anyhow::Result;
use remoters_core::{
    network::Pairing,
    session::{DisplayPreference, StreamPreference},
};
use tokio::sync::Notify;

pub use remoters_desktop_engine::viewer_session::{
    Connection as EngineConnection, Event, FramePacingMode, MicStatusError, RelayFallbackContext,
    TransferProgress,
};

/// GPUI-compatible adapter wrapper around [`remoters_desktop_engine::viewer_session::Connection`].
pub struct Connection(EngineConnection);

impl std::ops::Deref for Connection {
    type Target = EngineConnection;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for Connection {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Connection {
    #[allow(dead_code)]
    pub fn start(
        address: SocketAddrV4,
        pairing: Pairing,
        preference: Option<DisplayPreference>,
        wake: Arc<Notify>,
        window: &gpui::Window,
    ) -> Result<Self> {
        Self::start_with_stream_preference(
            address,
            pairing,
            StreamPreference {
                display: preference,
                ..StreamPreference::default()
            },
            wake,
            window,
        )
    }

    #[allow(dead_code)]
    pub fn start_with_stream_preference(
        address: SocketAddrV4,
        pairing: Pairing,
        stream_preference: StreamPreference,
        wake: Arc<Notify>,
        window: &gpui::Window,
    ) -> Result<Self> {
        Self::start_with_stream_preference_and_relay(
            address,
            pairing,
            stream_preference,
            None,
            wake,
            window,
        )
    }

    pub fn start_with_stream_preference_and_relay(
        address: SocketAddrV4,
        pairing: Pairing,
        stream_preference: StreamPreference,
        relay_fallback: Option<RelayFallbackContext>,
        wake: Arc<Notify>,
        _window: &gpui::Window,
    ) -> Result<Self> {
        #[cfg(target_os = "windows")]
        let device = _window
            .d3d11_device()
            .ok_or_else(|| anyhow::anyhow!("The window has no Direct3D video device."))?;
        EngineConnection::start_with_stream_preference_and_relay(
            address,
            pairing,
            stream_preference,
            relay_fallback,
            wake,
            #[cfg(target_os = "windows")]
            device,
        )
        .map(Self)
    }

    pub fn new_detached(wake: Arc<Notify>) -> Self {
        Self(EngineConnection::new_detached(wake))
    }
}
