use std::net::{Ipv4Addr, SocketAddrV4};

use anyhow::{Context as _, Result, anyhow};
use remoters_core::{
    account::{ACCESS_ROLE_SHARED, AccountUser, DeviceRecord},
    network::{self, Pairing},
};

use super::state::{AccountConnectTarget, AccountSelection, DeviceStatusKind};

/// Pure state machine for the two-factor (TOTP) login challenge flow.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TotpLoginState {
    pub required: bool,
    pub prompt: Option<String>,
}

impl TotpLoginState {
    pub fn on_totp_required(&mut self, message: String) {
        self.required = true;
        let trimmed = message.trim();
        self.prompt = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        };
    }

    pub fn on_signed_in(&mut self) {
        self.reset();
    }

    pub fn reset(&mut self) {
        self.required = false;
        self.prompt = None;
    }

    /// Validates the submitted TOTP input when 2FA has been requested by the server.
    ///
    /// Returns `Ok(None)` when no 2FA code is required yet, `Ok(Some(digits))` when a valid
    /// 6-digit code was provided, or `Err(msg)` when 2FA is active and the input is invalid.
    pub fn validate_submission(
        &self,
        raw_code: &str,
    ) -> std::result::Result<Option<String>, &'static str> {
        if !self.required {
            return Ok(None);
        }
        let cleaned: String = raw_code
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .collect();
        if cleaned.len() == 6 && cleaned.bytes().all(|b| b.is_ascii_digit()) {
            Ok(Some(cleaned))
        } else {
            Err(crate::i18n::tr().err_enter_totp_code)
        }
    }
}

pub fn is_shared_device(device: &DeviceRecord) -> bool {
    device.access_role == ACCESS_ROLE_SHARED
}

pub fn device_group_label(device: &DeviceRecord) -> Option<&str> {
    device
        .group_name
        .as_deref()
        .map(str::trim)
        .filter(|g| !g.is_empty())
}

pub fn device_owner_label(device: &DeviceRecord) -> Option<String> {
    if !is_shared_device(device) {
        return None;
    }
    device
        .owner_username
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(|u| format!("@{u}"))
}

pub fn partition_owned_and_shared_devices<'a>(
    devices: &'a [DeviceRecord],
) -> (Vec<&'a DeviceRecord>, Vec<&'a DeviceRecord>) {
    let mut owned = Vec::new();
    let mut shared = Vec::new();
    for device in devices {
        if is_shared_device(device) {
            shared.push(device);
        } else {
            owned.push(device);
        }
    }
    (owned, shared)
}

pub fn device_status_kind(device: &DeviceRecord) -> DeviceStatusKind {
    if !device.online {
        DeviceStatusKind::Offline
    } else if device.sharing {
        DeviceStatusKind::Sharing
    } else {
        DeviceStatusKind::Online
    }
}

pub fn device_status_label(device: &DeviceRecord) -> &'static str {
    let s = crate::i18n::tr();
    match device_status_kind(device) {
        DeviceStatusKind::Sharing => s.status_sharing,
        DeviceStatusKind::Online => s.status_online,
        DeviceStatusKind::Offline => s.status_offline,
    }
}

pub fn device_can_connect(device: &DeviceRecord) -> bool {
    parse_device_connect_target(device).is_ok()
}

pub fn parse_device_connect_target(device: &DeviceRecord) -> Result<AccountConnectTarget> {
    let s = crate::i18n::tr();
    if !device.online {
        return Err(anyhow!("{}", s.err_device_offline));
    }
    if !device.sharing {
        return Err(anyhow!("{}", s.err_device_not_sharing));
    }
    let address = match device
        .host_address
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(raw_address) => network::endpoint(raw_address)
            .with_context(|| crate::i18n::fmt_invalid_device_address(raw_address))?,
        None if device
            .iroh_endpoint_id
            .as_deref()
            .map(str::trim)
            .is_some_and(|id| !id.is_empty()) =>
        {
            SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)
        }
        None => return Err(anyhow!("{}", s.err_device_no_address)),
    };
    let raw_code = device
        .pairing_code
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .context(s.err_device_no_pairing_code)?;
    let pairing = Pairing::parse(raw_code).context(s.err_device_invalid_pairing_code)?;
    Ok(AccountConnectTarget { address, pairing })
}

pub fn connect_disabled_reason(device: &DeviceRecord) -> Option<String> {
    parse_device_connect_target(device)
        .err()
        .map(|err| err.to_string())
}

#[allow(dead_code)]
pub fn format_user_title(user: &AccountUser) -> String {
    user.display_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("@{}", user.username))
}

#[allow(dead_code)]
pub fn format_user_subtitle(user: &AccountUser) -> String {
    format!("@{}", user.username)
}

pub fn resolve_selected_device<'a>(
    devices: &'a [DeviceRecord],
    selection: &AccountSelection,
) -> Option<&'a DeviceRecord> {
    match selection {
        AccountSelection::Device(device_id) => {
            devices.iter().find(|device| &device.device_id == device_id)
        }
        AccountSelection::None | AccountSelection::Auth => None,
    }
}

pub fn reconcile_selection_with_devices(
    selection: &AccountSelection,
    devices: &[DeviceRecord],
) -> AccountSelection {
    match selection {
        AccountSelection::Device(device_id)
            if !devices.iter().any(|device| &device.device_id == device_id) =>
        {
            AccountSelection::None
        }
        other => other.clone(),
    }
}

pub fn next_selection_after_removal(
    selection: &AccountSelection,
    removed_device_id: &str,
) -> AccountSelection {
    match selection {
        AccountSelection::Device(device_id) if device_id == removed_device_id => {
            AccountSelection::None
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use remoters_core::account::{
        ACCESS_ROLE_OWNER, ACCESS_ROLE_SHARED, AccountUser, DeviceRecord,
    };
    use remoters_core::network::Pairing;

    use super::{
        AccountSelection, DeviceStatusKind, TotpLoginState, connect_disabled_reason,
        device_can_connect, device_group_label, device_owner_label, device_status_kind,
        device_status_label, format_user_subtitle, format_user_title, is_shared_device,
        next_selection_after_removal, parse_device_connect_target,
        partition_owned_and_shared_devices, reconcile_selection_with_devices,
        resolve_selected_device,
    };

    fn sample_device(
        id: &str,
        online: bool,
        sharing: bool,
        addr: Option<&str>,
        code: Option<&str>,
    ) -> DeviceRecord {
        DeviceRecord {
            device_id: id.to_owned(),
            name: format!("Device-{id}"),
            platform: "macOS".to_owned(),
            host_address: addr.map(ToOwned::to_owned),
            pairing_code: code.map(ToOwned::to_owned),
            sharing,
            view_only: false,
            display_label: "Virtual display · Match viewer".to_owned(),
            last_seen_unix_ms: 1_700_000_000_000,
            online,
            access_role: ACCESS_ROLE_OWNER.to_owned(),
            allow_file_transfer: true,
            ..Default::default()
        }
    }

    #[test]
    fn device_status_helpers_distinguish_sharing_online_and_offline() {
        crate::i18n::with_locale_for_test(crate::i18n::Locale::En, || {
            let sharing = sample_device("1", true, true, Some("192.168.1.10:47821"), None);
            assert_eq!(device_status_kind(&sharing), DeviceStatusKind::Sharing);
            assert_eq!(device_status_label(&sharing), "Sharing");

            let online = sample_device("2", true, false, Some("192.168.1.11"), None);
            assert_eq!(device_status_kind(&online), DeviceStatusKind::Online);
            assert_eq!(device_status_label(&online), "Online");

            let offline = sample_device("3", false, true, Some("192.168.1.12:47821"), None);
            assert_eq!(device_status_kind(&offline), DeviceStatusKind::Offline);
            assert_eq!(device_status_label(&offline), "Offline");
        });

        crate::i18n::with_locale_for_test(crate::i18n::Locale::ZhCn, || {
            let sharing = sample_device("1", true, true, Some("192.168.1.10:47821"), None);
            assert_eq!(device_status_label(&sharing), "共享中");
            let online = sample_device("2", true, false, Some("192.168.1.11"), None);
            assert_eq!(device_status_label(&online), "在线");
            let offline = sample_device("3", false, true, Some("192.168.1.12:47821"), None);
            assert_eq!(device_status_label(&offline), "离线");
        });
    }

    #[test]
    fn device_connect_target_requires_online_sharing_address_and_pairing_code() {
        crate::i18n::with_locale_for_test(crate::i18n::Locale::En, || {
            let valid_code = "A".repeat(75);
            assert!(Pairing::parse(&valid_code).is_ok());

            let ready = sample_device(
                "1",
                true,
                true,
                Some("192.168.50.24:47821"),
                Some(&valid_code),
            );
            assert!(device_can_connect(&ready));
            assert!(connect_disabled_reason(&ready).is_none());
            let target = parse_device_connect_target(&ready).expect("valid target");
            assert_eq!(target.address.to_string(), "192.168.50.24:47821");

            let offline = sample_device(
                "2",
                false,
                true,
                Some("192.168.50.24:47821"),
                Some(&valid_code),
            );
            assert!(!device_can_connect(&offline));
            assert!(
                connect_disabled_reason(&offline)
                    .unwrap()
                    .contains("offline")
            );

            let not_sharing = sample_device("3", true, false, Some("192.168.50.24"), None);
            assert!(!device_can_connect(&not_sharing));
            assert!(
                connect_disabled_reason(&not_sharing)
                    .unwrap()
                    .contains("not currently sharing")
            );

            let missing_code = sample_device("4", true, true, Some("192.168.50.24:47821"), None);
            assert!(!device_can_connect(&missing_code));
            assert!(
                connect_disabled_reason(&missing_code)
                    .unwrap()
                    .contains("pairing code")
            );

            let mut iroh_only = sample_device("5", true, true, None, Some(&valid_code));
            iroh_only.iroh_endpoint_id = Some("iroh-endpoint-test".to_owned());
            assert!(device_can_connect(&iroh_only));
            let iroh_target = parse_device_connect_target(&iroh_only).expect("iroh-only target");
            assert_eq!(iroh_target.address.port(), 0);
        });
    }

    #[test]
    fn selection_reconciliation_and_removal_preserve_valid_state() {
        let devices = vec![
            sample_device("a", true, false, None, None),
            sample_device("b", false, false, None, None),
        ];
        let sel_b = AccountSelection::Device("b".to_owned());
        assert_eq!(
            resolve_selected_device(&devices, &sel_b).map(|d| d.device_id.as_str()),
            Some("b")
        );
        assert_eq!(reconcile_selection_with_devices(&sel_b, &devices), sel_b);
        assert_eq!(
            reconcile_selection_with_devices(&AccountSelection::Device("missing".into()), &devices),
            AccountSelection::None
        );
        assert_eq!(
            reconcile_selection_with_devices(&AccountSelection::Auth, &devices),
            AccountSelection::Auth
        );
        assert_eq!(
            next_selection_after_removal(&sel_b, "b"),
            AccountSelection::None
        );
        assert_eq!(next_selection_after_removal(&sel_b, "a"), sel_b);
    }

    #[test]
    fn user_formatting_prefers_display_name_with_username_fallback() {
        let with_name = AccountUser {
            id: "u1".to_owned(),
            username: "alice".to_owned(),
            display_name: Some("Alice Wang".to_owned()),
            created_at_unix_ms: 0,
            ..Default::default()
        };
        assert_eq!(format_user_title(&with_name), "Alice Wang");
        assert_eq!(format_user_subtitle(&with_name), "@alice");

        let without_name = AccountUser {
            id: "u2".to_owned(),
            username: "bob".to_owned(),
            display_name: Some("   ".to_owned()),
            created_at_unix_ms: 0,
            ..Default::default()
        };
        assert_eq!(format_user_title(&without_name), "@bob");
        assert_eq!(format_user_subtitle(&without_name), "@bob");
    }

    #[test]
    fn totp_login_state_machine_handles_challenge_validation_and_reset() {
        crate::i18n::with_locale_for_test(crate::i18n::Locale::En, || {
            let mut state = TotpLoginState::default();
            assert!(!state.required);
            assert_eq!(state.validate_submission(""), Ok(None));

            state.on_totp_required("2FA code required.".to_owned());
            assert!(state.required);
            assert_eq!(state.prompt.as_deref(), Some("2FA code required."));
            assert!(state.validate_submission("").is_err());
            assert!(state.validate_submission("12345").is_err());
            assert!(state.validate_submission("12345a").is_err());
            assert_eq!(
                state.validate_submission("123 456"),
                Ok(Some("123456".to_owned()))
            );
            assert_eq!(
                state.validate_submission("654-321"),
                Ok(Some("654321".to_owned()))
            );

            state.on_signed_in();
            assert!(!state.required);
            assert!(state.prompt.is_none());
            assert_eq!(state.validate_submission(""), Ok(None));
        });
    }

    #[test]
    fn shared_device_and_group_helpers_partition_cleanly() {
        let mut owned = sample_device("own-1", true, true, Some("10.0.0.2:47821"), None);
        owned.group_name = Some("  Studio  ".to_owned());

        let mut shared = sample_device("shr-1", true, true, Some("10.0.0.3:47821"), None);
        shared.access_role = ACCESS_ROLE_SHARED.to_owned();
        shared.owner_username = Some("alice".to_owned());
        shared.view_only = true;
        shared.group_name = Some("Lab".to_owned());

        assert!(!is_shared_device(&owned));
        assert!(is_shared_device(&shared));
        assert_eq!(device_group_label(&owned), Some("Studio"));
        assert_eq!(device_group_label(&shared), Some("Lab"));
        assert_eq!(device_owner_label(&owned), None);
        assert_eq!(device_owner_label(&shared).as_deref(), Some("@alice"));

        let list = vec![owned, shared];
        let (owned_list, shared_list) = partition_owned_and_shared_devices(&list);
        assert_eq!(owned_list.len(), 1);
        assert_eq!(owned_list[0].device_id, "own-1");
        assert_eq!(shared_list.len(), 1);
        assert_eq!(shared_list[0].device_id, "shr-1");
    }
}
