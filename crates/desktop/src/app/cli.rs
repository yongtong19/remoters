use anyhow::Result;
use gpui::{AssetSource, SharedString};

pub(crate) use remoters_desktop_engine::cli::{
    EarlyCliAction, StartupOptions, help_text, version_text,
};

use crate::ui;

pub(crate) struct DesktopAssets;

impl AssetSource for DesktopAssets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if path == ui::APP_ICON_PNG_PATH {
            return Ok(Some(std::borrow::Cow::Borrowed(ui::APP_ICON_PNG_BYTES)));
        }
        if let Some((_, svg)) = ui::CUSTOM_ICONS
            .iter()
            .find(|(icon_path, _)| *icon_path == path)
        {
            return Ok(Some(std::borrow::Cow::Borrowed(svg.as_bytes())));
        }
        gpui_component_assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = gpui_component_assets::Assets.list(path)?;
        if path.is_empty() || path == "icons" {
            let app_icon: SharedString = ui::APP_ICON_PNG_PATH.into();
            if !items.contains(&app_icon) {
                items.push(app_icon);
            }
            for (icon_path, _) in ui::CUSTOM_ICONS {
                let custom: SharedString = (*icon_path).into();
                if !items.contains(&custom) {
                    items.push(custom);
                }
            }
        }
        Ok(items)
    }
}
