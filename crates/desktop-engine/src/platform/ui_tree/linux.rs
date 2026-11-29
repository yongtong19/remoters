//! Linux UI tree collector (graceful AT-SPI2 availability reporting without heavy D-Bus deps).

use remoters_core::{UiTreeRequest, UiTreeSnapshot};

pub(super) fn collect(
    _req: UiTreeRequest,
    active_bounds: Option<(i32, i32, u32, u32)>,
) -> UiTreeSnapshot {
    let (_, _, screen_width, screen_height) = active_bounds.unwrap_or((0, 0, 0, 0));
    let reason = if std::env::var_os("AT_SPI_BUS_ADDRESS").is_some() {
        "Linux AT-SPI2 UI tree traversal is not enabled in this build; use screenshot + mouse tools."
    } else {
        "Linux AT-SPI2 accessibility bus is unavailable in this session; use screenshot + mouse tools."
    };
    UiTreeSnapshot::unsupported(reason, screen_width, screen_height)
}
