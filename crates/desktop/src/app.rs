mod cli;
mod clipboard;
mod discovery;
mod input;
mod session_lifecycle;
mod state;

pub(crate) use cli::{DesktopAssets, StartupOptions};
pub(crate) use discovery::{host_platform, local_interface_addresses};
pub(crate) use input::{REMOTE_SCREEN_KEY_CONTEXT, remote_screen_passthrough_bindings};
pub(crate) use state::{
    ActiveTab, ControlDock, CustomCursorRender, Desktop, MenuDrag, Role, SessionTab,
    SessionTabStatus, Viewer, active_host_display, resolve_service_display_endpoint,
    resolve_service_peers,
};
