use anyhow::Result;
use gpui::SharedString;
use gpui_component::select::SelectItem;
use xcap::Monitor;

pub use remoters_desktop_engine::platform::display::*;

#[derive(Clone)]
enum DisplayChoiceLabel {
    Primary(Option<(u32, u32)>),
    Existing(SharedString),
    Virtual,
}

#[derive(Clone)]
pub struct DisplayChoice {
    pub source: DisplaySource,
    label: DisplayChoiceLabel,
}

impl SelectItem for DisplayChoice {
    type Value = DisplaySource;

    fn title(&self) -> SharedString {
        let s = crate::i18n::tr();
        match &self.label {
            DisplayChoiceLabel::Primary(Some((w, h))) => {
                crate::i18n::fmt_main_display_size(*w, *h).into()
            }
            DisplayChoiceLabel::Primary(None) => s.main_display.into(),
            DisplayChoiceLabel::Existing(title) => title.clone(),
            DisplayChoiceLabel::Virtual => {
                if cfg!(target_os = "windows") {
                    s.new_virtual_display_sudovda.into()
                } else {
                    s.new_virtual_display.into()
                }
            }
        }
    }

    fn value(&self) -> &DisplaySource {
        &self.source
    }
}

pub fn display_choices() -> Vec<DisplayChoice> {
    #[cfg(target_os = "linux")]
    if super::wayland_portal::is_wayland_session() {
        let dims = super::linux::linux_primary_display_spec().map(|(_, w, h, _)| (w, h));
        return vec![
            DisplayChoice {
                source: DisplaySource::Primary,
                label: DisplayChoiceLabel::Primary(dims),
            },
            DisplayChoice {
                source: DisplaySource::Virtual,
                label: DisplayChoiceLabel::Virtual,
            },
        ];
    }
    let mut choices = vec![DisplayChoice {
        source: DisplaySource::Primary,
        label: DisplayChoiceLabel::Primary(None),
    }];
    if let Ok(monitors) = Monitor::all() {
        let primary_id = monitors
            .iter()
            .find(|monitor| monitor.is_primary().unwrap_or(false))
            .or_else(|| monitors.first())
            .and_then(|monitor| monitor.id().ok());
        for monitor in monitors {
            if primary_id.is_some() && monitor.id().ok() == primary_id {
                continue;
            }
            let entry = (|| -> Result<_> {
                let (width, height) = crate::codec::capture_dimensions(&monitor)?;
                Ok(DisplayChoice {
                    source: DisplaySource::Existing(monitor.id()?),
                    label: DisplayChoiceLabel::Existing(
                        format!("{} · {width} × {height}", monitor.name()?).into(),
                    ),
                })
            })();
            if let Ok(entry) = entry {
                choices.push(entry);
            }
        }
    }
    choices.push(DisplayChoice {
        source: DisplaySource::Virtual,
        label: DisplayChoiceLabel::Virtual,
    });
    choices
}

#[derive(Clone)]
pub struct ResolutionChoice {
    pub value: VirtualResolution,
    title: SharedString,
}

impl SelectItem for ResolutionChoice {
    type Value = VirtualResolution;

    fn title(&self) -> SharedString {
        match self.value {
            VirtualResolution::Adaptive => crate::i18n::tr().match_viewer_adaptive.into(),
            VirtualResolution::Fixed(_) => self.title.clone(),
        }
    }

    fn value(&self) -> &VirtualResolution {
        &self.value
    }
}

const PRESET_SPECS: [(&str, VirtualSpec); 4] = [
    (
        "1920 × 1080 · 60 Hz",
        VirtualSpec {
            width: 1920,
            height: 1080,
            fps: 60,
        },
    ),
    (
        "2560 × 1440 · 60 Hz",
        VirtualSpec {
            width: 2560,
            height: 1440,
            fps: 60,
        },
    ),
    (
        "2560 × 1600 · 60 Hz",
        VirtualSpec {
            width: 2560,
            height: 1600,
            fps: 60,
        },
    ),
    (
        "3840 × 2160 · 60 Hz (4K)",
        VirtualSpec {
            width: 3840,
            height: 2160,
            fps: 60,
        },
    ),
];

pub fn virtual_resolution_choices() -> Vec<ResolutionChoice> {
    let mut choices = vec![ResolutionChoice {
        value: VirtualResolution::Adaptive,
        title: "Match viewer (adaptive)".into(),
    }];
    choices.extend(
        PRESET_SPECS
            .into_iter()
            .map(|(title, spec)| ResolutionChoice {
                value: VirtualResolution::Fixed(spec),
                title: title.into(),
            }),
    );
    choices
}


#[derive(Clone)]
enum ViewerResolutionLabel {
    MatchLocal(Option<(u16, u16)>),
    Fixed(SharedString),
    HostDefault,
}

#[derive(Clone)]
pub struct ViewerResolutionChoice {
    pub value: ViewerResolution,
    label: ViewerResolutionLabel,
}

impl SelectItem for ViewerResolutionChoice {
    type Value = ViewerResolution;

    fn title(&self) -> SharedString {
        let s = crate::i18n::tr();
        match &self.label {
            ViewerResolutionLabel::MatchLocal(Some((w, h))) => {
                crate::i18n::fmt_match_this_display_size(*w, *h).into()
            }
            ViewerResolutionLabel::MatchLocal(None) => s.match_this_display.into(),
            ViewerResolutionLabel::Fixed(title) => title.clone(),
            ViewerResolutionLabel::HostDefault => s.host_default.into(),
        }
    }

    fn value(&self) -> &ViewerResolution {
        &self.value
    }
}

pub fn viewer_resolution_choices() -> Vec<ViewerResolutionChoice> {
    let local_dims = local_display_preference().map(|pref| (pref.width, pref.height));
    let mut choices = vec![ViewerResolutionChoice {
        value: ViewerResolution::MatchLocal,
        label: ViewerResolutionLabel::MatchLocal(local_dims),
    }];
    choices.extend(
        PRESET_SPECS
            .into_iter()
            .map(|(title, spec)| ViewerResolutionChoice {
                value: ViewerResolution::Fixed(spec),
                label: ViewerResolutionLabel::Fixed(title.into()),
            }),
    );
    choices.push(ViewerResolutionChoice {
        value: ViewerResolution::HostDefault,
        label: ViewerResolutionLabel::HostDefault,
    });
    choices
}


#[cfg(test)]
mod ui_choice_tests {
    #[test]
    fn dropdown_choice_titles_follow_active_locale() {
        use gpui_component::select::SelectItem;

        let virtual_res = super::virtual_resolution_choices();
        let adaptive = virtual_res.first().expect("adaptive resolution choice");
        let viewer_res = super::viewer_resolution_choices();
        let host_default = viewer_res.last().expect("host default resolution choice");

        crate::i18n::with_locale_for_test(crate::i18n::Locale::En, || {
            assert_eq!(adaptive.title().as_ref(), "Match viewer (adaptive)");
            assert_eq!(host_default.title().as_ref(), "Host default");
        });
        crate::i18n::with_locale_for_test(crate::i18n::Locale::ZhCn, || {
            assert_eq!(adaptive.title().as_ref(), "匹配来宾 (自适应)");
            assert_eq!(host_default.title().as_ref(), "主机默认");
        });
    }

    #[test]
    fn macos_virtual_hidpi_logical_size_selects_2x_for_high_dpi_modes() {
        assert_eq!(
            super::macos_virtual_hidpi_logical_size(3840, 2160),
            Some((1920, 1080))
        );
        assert_eq!(
            super::macos_virtual_hidpi_logical_size(3456, 2160),
            Some((1728, 1080))
        );
        assert_eq!(
            super::macos_virtual_hidpi_logical_size(3024, 1900),
            Some((1512, 950))
        );
        assert_eq!(
            super::macos_virtual_hidpi_logical_size(2560, 1600),
            Some((1280, 800))
        );
        assert_eq!(
            super::macos_virtual_hidpi_logical_size(2560, 1440),
            Some((1280, 720))
        );
        assert_eq!(super::macos_virtual_hidpi_logical_size(1920, 1080), None);
        assert_eq!(super::macos_virtual_hidpi_logical_size(2400, 1080), None);
    }

    #[test]
    fn host_displays_normalize_labels_order_primary_first_and_parse_ids() {
        use remoters_core::HostDisplayDescriptor;

        assert_eq!(super::format_display_id(42), "42");
        assert_eq!(super::parse_display_id(" 42 "), Some(42));
        assert_eq!(super::parse_display_id("not-a-number"), None);

        let normalized = super::normalize_host_displays(vec![
            HostDisplayDescriptor {
                id: "99".into(),
                label: "   ".into(),
                width: 1920,
                height: 1080,
                is_primary: false,
                is_virtual: true,
            },
            HostDisplayDescriptor {
                id: "2".into(),
                label: "  Studio Side  ".into(),
                width: 2560,
                height: 1440,
                is_primary: false,
                is_virtual: false,
            },
            HostDisplayDescriptor {
                id: "1".into(),
                label: "".into(),
                width: 3840,
                height: 2160,
                is_primary: true,
                is_virtual: false,
            },
        ]);
        assert_eq!(normalized.len(), 3);
        assert_eq!(normalized[0].id, "1");
        assert!(normalized[0].is_primary);
        assert_eq!(normalized[0].label, "Display 2");
        assert_eq!(normalized[1].id, "2");
        assert_eq!(normalized[1].label, "Studio Side");
        assert_eq!(normalized[2].id, "99");
        assert!(normalized[2].is_virtual);
        assert_eq!(normalized[2].label, "Virtual display");
    }
}
