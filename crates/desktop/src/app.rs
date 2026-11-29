mod cli;
mod clipboard;
mod discovery;
mod input;
mod session_lifecycle;
mod state;
pub(crate) mod updater;

pub(crate) use cli::{DesktopAssets, EarlyCliAction, StartupOptions, help_text, version_text};
pub(crate) use discovery::{host_platform, local_interface_addresses};
pub(crate) use input::{
    REMOTE_SCREEN_KEY_CONTEXT, is_coherence_hotkey, remote_screen_passthrough_bindings,
    scroll_units,
};
pub(crate) use state::{
    ActiveTab, ControlDock, CustomCursorRender, Desktop, LargeClipboardPrompt, MenuDrag, Role,
    SessionTab, SessionTabStatus, Viewer, active_host_display, resolve_service_display_endpoint,
    resolve_service_peers,
};
