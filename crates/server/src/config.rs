use std::{net::SocketAddr, path::PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};

pub const DEFAULT_BIND: &str = "127.0.0.1:8787";
pub const DEFAULT_DATABASE_URL: &str = "./remoters-server.db";
pub const DEFAULT_RELAY_PORT: u16 = 47822;
pub const DEFAULT_ICE_STUN_URL: &str = "stun:stun.cloudflare.com:3478";
pub const DEFAULT_ICE_TURN_TTL_SECS: u64 = 86_400;
pub const MIN_ICE_TURN_TTL_SECS: u64 = 60;
pub const MAX_ICE_TURN_TTL_SECS: u64 = 86_400;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RegistrationMode {
    #[default]
    Open,
    Invite,
    Closed,
}

impl RegistrationMode {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "open" => Ok(Self::Open),
            "invite" | "invite-only" | "invite_only" => Ok(Self::Invite),
            "closed" | "disabled" => Ok(Self::Closed),
            other => bail!(
                "Invalid registration mode `{other}` (expected `open`, `invite`, or `closed`)."
            ),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Invite => "invite",
            Self::Closed => "closed",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DatabaseConfig {
    Sqlite { path: PathBuf, in_memory: bool },
    Postgres { url: String },
}

impl DatabaseConfig {
    /// Parses a SQLite filesystem path, `sqlite:` URI, `:memory:`, or PostgreSQL connection URL.
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            bail!("Database path or URL cannot be empty.");
        }

        if matches!(
            trimmed,
            ":memory:" | "sqlite::memory:" | "sqlite://:memory:"
        ) {
            return Ok(Self::Sqlite {
                path: PathBuf::from(":memory:"),
                in_memory: true,
            });
        }

        if let Some(rest) = trimmed
            .strip_prefix("sqlite://")
            .or_else(|| trimmed.strip_prefix("sqlite:"))
        {
            if rest.is_empty() {
                bail!("SQLite URL `{trimmed}` is missing a database path.");
            }
            if rest == ":memory:" {
                return Ok(Self::Sqlite {
                    path: PathBuf::from(":memory:"),
                    in_memory: true,
                });
            }
            return Ok(Self::Sqlite {
                path: PathBuf::from(rest),
                in_memory: false,
            });
        }

        if trimmed.starts_with("postgres://") || trimmed.starts_with("postgresql://") {
            return Ok(Self::Postgres {
                url: trimmed.to_owned(),
            });
        }

        if trimmed.contains("://") {
            bail!(
                "Unsupported database URL `{trimmed}`. Use a SQLite path/`sqlite://` or PostgreSQL `postgres://`/`postgresql://`."
            );
        }

        Ok(Self::Sqlite {
            path: PathBuf::from(trimmed),
            in_memory: false,
        })
    }

    /// Formats the database target for logs with any embedded password redacted.
    pub fn redacted_display(&self) -> String {
        match self {
            Self::Sqlite {
                in_memory: true, ..
            } => "sqlite::memory:".to_owned(),
            Self::Sqlite { path, .. } => format!("sqlite:{}", path.display()),
            Self::Postgres { url } => redact_url_password(url),
        }
    }
}

fn redact_url_password(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_owned();
    };
    let authority_start = scheme_end + 3;
    let authority_end = url[authority_start..]
        .find(['/', '?', '#'])
        .map_or(url.len(), |offset| authority_start + offset);
    let authority = &url[authority_start..authority_end];
    let Some(at_offset) = authority.rfind('@') else {
        return url.to_owned();
    };
    let userinfo = &authority[..at_offset];
    let Some(colon_offset) = userinfo.find(':') else {
        return url.to_owned();
    };

    let prefix = &url[..authority_start + colon_offset + 1];
    let suffix = &url[authority_start + at_offset..];
    format!("{prefix}***{suffix}")
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServerConfig {
    pub bind: SocketAddr,
    pub database: DatabaseConfig,
    pub registration_mode: RegistrationMode,
    pub relay_bind: Option<SocketAddr>,
    pub iroh_relay_url: Option<String>,
    pub public_host: Option<String>,
    pub relay_secret: [u8; 32],
    pub allow_anonymous_webrtc_proxy: bool,
    pub cf_turn_token_id: Option<String>,
    pub cf_turn_api_token: Option<String>,
    pub ice_stun_urls: Vec<String>,
    pub ice_turn_url: Option<String>,
    pub ice_turn_secret: Option<String>,
    pub ice_turn_ttl_secs: u64,
    pub ice_turn_username: Option<String>,
    pub ice_turn_credential: Option<String>,
}

impl ServerConfig {
    pub fn sqlite(bind: SocketAddr, path: impl Into<PathBuf>) -> Self {
        Self {
            bind,
            database: DatabaseConfig::Sqlite {
                path: path.into(),
                in_memory: false,
            },
            registration_mode: RegistrationMode::Open,
            relay_bind: None,
            iroh_relay_url: None,
            public_host: None,
            relay_secret: generate_random_relay_secret(),
            allow_anonymous_webrtc_proxy: false,
            cf_turn_token_id: None,
            cf_turn_api_token: None,
            ice_stun_urls: vec![DEFAULT_ICE_STUN_URL.to_owned()],
            ice_turn_url: None,
            ice_turn_secret: None,
            ice_turn_ttl_secs: DEFAULT_ICE_TURN_TTL_SECS,
            ice_turn_username: None,
            ice_turn_credential: None,
        }
    }

    pub fn in_memory(bind: SocketAddr) -> Self {
        Self {
            bind,
            database: DatabaseConfig::Sqlite {
                path: PathBuf::from(":memory:"),
                in_memory: true,
            },
            registration_mode: RegistrationMode::Open,
            relay_bind: None,
            iroh_relay_url: None,
            public_host: None,
            relay_secret: generate_random_relay_secret(),
            allow_anonymous_webrtc_proxy: false,
            cf_turn_token_id: None,
            cf_turn_api_token: None,
            ice_stun_urls: vec![DEFAULT_ICE_STUN_URL.to_owned()],
            ice_turn_url: None,
            ice_turn_secret: None,
            ice_turn_ttl_secs: DEFAULT_ICE_TURN_TTL_SECS,
            ice_turn_username: None,
            ice_turn_credential: None,
        }
    }

    /// Builds server configuration from environment variables and CLI arguments.
    pub fn from_env_and_args<I, S>(args: I) -> Result<Option<Self>>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut bind_raw =
            non_empty_env("REMOTERS_SERVER_BIND").unwrap_or_else(|| DEFAULT_BIND.to_owned());
        let mut db_raw = non_empty_env("REMOTERS_DATABASE_URL")
            .or_else(|| non_empty_env("DATABASE_URL"))
            .or_else(|| non_empty_env("REMOTERS_SERVER_DATA"))
            .unwrap_or_else(|| DEFAULT_DATABASE_URL.to_owned());
        let mut reg_mode_raw = non_empty_env("REMOTERS_REGISTRATION_MODE")
            .unwrap_or_else(|| RegistrationMode::Open.as_str().to_owned());
        let mut relay_bind_raw = non_empty_env("REMOTERS_RELAY_BIND");
        let mut iroh_relay_url_raw = non_empty_env("REMOTERS_IROH_RELAY_URL");
        let mut public_host = non_empty_env("REMOTERS_PUBLIC_HOST");
        let mut relay_secret_raw = non_empty_env("REMOTERS_RELAY_SECRET");
        let mut allow_anonymous_webrtc_proxy =
            non_empty_env("REMOTERS_ALLOW_ANONYMOUS_WEBRTC_PROXY")
                .as_deref()
                .map(parse_bool_flag)
                .transpose()?
                .unwrap_or(false);
        let mut cf_turn_token_id = non_empty_env("REMOTERS_CF_TURN_TOKEN_ID");
        let mut cf_turn_api_token = non_empty_env("REMOTERS_CF_TURN_API_TOKEN");
        let mut ice_stun_urls_raw = non_empty_env("REMOTERS_ICE_STUN_URLS");
        let mut ice_turn_url = non_empty_env("REMOTERS_ICE_TURN_URL");
        let mut ice_turn_secret = non_empty_env("REMOTERS_ICE_TURN_SECRET");
        let mut ice_turn_ttl_raw = non_empty_env("REMOTERS_ICE_TURN_TTL_SECS");
        let mut ice_turn_username = non_empty_env("REMOTERS_ICE_TURN_USERNAME");
        let mut ice_turn_credential = non_empty_env("REMOTERS_ICE_TURN_CREDENTIAL");

        let mut iter = args.into_iter().skip(1);
        while let Some(arg) = iter.next() {
            let arg = arg.as_ref();
            if arg == "-h" || arg == "--help" {
                return Ok(None);
            } else if arg == "--bind" {
                let value = iter
                    .next()
                    .context("Expected a socket address after `--bind`.")?;
                bind_raw = value.as_ref().to_owned();
            } else if let Some(value) = arg.strip_prefix("--bind=") {
                bind_raw = value.to_owned();
            } else if arg == "--data" || arg == "--db" || arg == "--database-url" {
                let value = iter
                    .next()
                    .with_context(|| format!("Expected a database path or URL after `{arg}`."))?;
                db_raw = value.as_ref().to_owned();
            } else if let Some(value) = arg
                .strip_prefix("--data=")
                .or_else(|| arg.strip_prefix("--db="))
                .or_else(|| arg.strip_prefix("--database-url="))
            {
                db_raw = value.to_owned();
            } else if arg == "--registration-mode" {
                let value = iter.next().context(
                    "Expected `open`, `invite`, or `closed` after `--registration-mode`.",
                )?;
                reg_mode_raw = value.as_ref().to_owned();
            } else if let Some(value) = arg.strip_prefix("--registration-mode=") {
                reg_mode_raw = value.to_owned();
            } else if arg == "--relay-bind" {
                let value = iter
                    .next()
                    .context("Expected a socket address (or `disabled`) after `--relay-bind`.")?;
                relay_bind_raw = Some(value.as_ref().to_owned());
            } else if let Some(value) = arg.strip_prefix("--relay-bind=") {
                relay_bind_raw = Some(value.to_owned());
            } else if arg == "--iroh-relay-url" {
                let value = iter
                    .next()
                    .context("Expected an HTTP(S) URL (or `disabled`) after `--iroh-relay-url`.")?;
                iroh_relay_url_raw = Some(value.as_ref().to_owned());
            } else if let Some(value) = arg.strip_prefix("--iroh-relay-url=") {
                iroh_relay_url_raw = Some(value.to_owned());
            } else if arg == "--public-host" {
                let value = iter
                    .next()
                    .context("Expected a hostname or IP after `--public-host`.")?;
                public_host = Some(value.as_ref().trim().to_owned()).filter(|s| !s.is_empty());
            } else if let Some(value) = arg.strip_prefix("--public-host=") {
                public_host = Some(value.trim().to_owned()).filter(|s| !s.is_empty());
            } else if arg == "--relay-secret" {
                let value = iter
                    .next()
                    .context("Expected a secret string after `--relay-secret`.")?;
                relay_secret_raw = Some(value.as_ref().to_owned());
            } else if let Some(value) = arg.strip_prefix("--relay-secret=") {
                relay_secret_raw = Some(value.to_owned());
            } else if arg == "--allow-anonymous-webrtc-proxy" {
                allow_anonymous_webrtc_proxy = true;
            } else if let Some(value) = arg.strip_prefix("--allow-anonymous-webrtc-proxy=") {
                allow_anonymous_webrtc_proxy = parse_bool_flag(value)?;
            } else if arg == "--cf-turn-token-id" {
                let value = iter
                    .next()
                    .context("Expected a token ID after `--cf-turn-token-id`.")?;
                cf_turn_token_id = Some(value.as_ref().trim().to_owned()).filter(|s| !s.is_empty());
            } else if let Some(value) = arg.strip_prefix("--cf-turn-token-id=") {
                cf_turn_token_id = Some(value.trim().to_owned()).filter(|s| !s.is_empty());
            } else if arg == "--cf-turn-api-token" {
                let value = iter
                    .next()
                    .context("Expected an API token after `--cf-turn-api-token`.")?;
                cf_turn_api_token =
                    Some(value.as_ref().trim().to_owned()).filter(|s| !s.is_empty());
            } else if let Some(value) = arg.strip_prefix("--cf-turn-api-token=") {
                cf_turn_api_token = Some(value.trim().to_owned()).filter(|s| !s.is_empty());
            } else if arg == "--ice-stun-urls" {
                let value = iter.next().context(
                    "Expected comma-separated STUN URLs (or `disabled`) after `--ice-stun-urls`.",
                )?;
                ice_stun_urls_raw = Some(value.as_ref().to_owned());
            } else if let Some(value) = arg.strip_prefix("--ice-stun-urls=") {
                ice_stun_urls_raw = Some(value.to_owned());
            } else if arg == "--ice-turn-url" {
                let value = iter
                    .next()
                    .context("Expected a TURN URL after `--ice-turn-url`.")?;
                ice_turn_url = Some(value.as_ref().trim().to_owned()).filter(|s| !s.is_empty());
            } else if let Some(value) = arg.strip_prefix("--ice-turn-url=") {
                ice_turn_url = Some(value.trim().to_owned()).filter(|s| !s.is_empty());
            } else if arg == "--ice-turn-secret" {
                let value = iter
                    .next()
                    .context("Expected a shared secret after `--ice-turn-secret`.")?;
                ice_turn_secret = Some(value.as_ref().trim().to_owned()).filter(|s| !s.is_empty());
            } else if let Some(value) = arg.strip_prefix("--ice-turn-secret=") {
                ice_turn_secret = Some(value.trim().to_owned()).filter(|s| !s.is_empty());
            } else if arg == "--ice-turn-ttl-secs" {
                let value = iter
                    .next()
                    .context("Expected TTL seconds after `--ice-turn-ttl-secs`.")?;
                ice_turn_ttl_raw = Some(value.as_ref().to_owned());
            } else if let Some(value) = arg.strip_prefix("--ice-turn-ttl-secs=") {
                ice_turn_ttl_raw = Some(value.to_owned());
            } else if arg == "--ice-turn-username" {
                let value = iter
                    .next()
                    .context("Expected a username after `--ice-turn-username`.")?;
                ice_turn_username =
                    Some(value.as_ref().trim().to_owned()).filter(|s| !s.is_empty());
            } else if let Some(value) = arg.strip_prefix("--ice-turn-username=") {
                ice_turn_username = Some(value.trim().to_owned()).filter(|s| !s.is_empty());
            } else if arg == "--ice-turn-credential" {
                let value = iter
                    .next()
                    .context("Expected a credential after `--ice-turn-credential`.")?;
                ice_turn_credential =
                    Some(value.as_ref().trim().to_owned()).filter(|s| !s.is_empty());
            } else if let Some(value) = arg.strip_prefix("--ice-turn-credential=") {
                ice_turn_credential = Some(value.trim().to_owned()).filter(|s| !s.is_empty());
            } else {
                bail!(
                    "Unknown argument `{arg}`. Supported flags: --bind, --db/--database-url/--data, --registration-mode, --relay-bind, --iroh-relay-url, --public-host, --relay-secret, --allow-anonymous-webrtc-proxy, --cf-turn-token-id, --cf-turn-api-token, --ice-stun-urls, --ice-turn-url, --ice-turn-secret, --ice-turn-ttl-secs, --ice-turn-username, --ice-turn-credential."
                );
            }
        }

        let bind: SocketAddr = bind_raw.trim().parse().with_context(|| {
            format!("Invalid bind address `{bind_raw}` (expected e.g. `127.0.0.1:8787`).")
        })?;
        let database = DatabaseConfig::parse(&db_raw)?;
        let registration_mode = RegistrationMode::parse(&reg_mode_raw)?;
        let relay_bind = match relay_bind_raw.as_deref().map(str::trim) {
            None | Some("") | Some("none") | Some("disabled") | Some("off") => None,
            Some(raw) => Some(raw.parse::<SocketAddr>().with_context(|| {
                format!("Invalid relay bind address `{raw}` (expected e.g. `0.0.0.0:47822`).")
            })?),
        };
        let iroh_relay_url = match iroh_relay_url_raw.as_deref().map(str::trim) {
            None | Some("") | Some("none") | Some("disabled") | Some("off") => None,
            Some(raw) => {
                let trimmed = raw.trim_end_matches('/');
                if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
                    bail!(
                        "Invalid `--iroh-relay-url` value `{raw}` (must start with `http://` or `https://`)."
                    );
                }
                Some(trimmed.to_owned())
            }
        };
        let relay_secret = match relay_secret_raw.as_deref().map(str::trim) {
            Some(secret) if !secret.is_empty() => derive_relay_secret(secret),
            _ => generate_random_relay_secret_checked()?,
        };
        let ice_stun_urls = parse_ice_stun_urls(ice_stun_urls_raw.as_deref());
        let ice_turn_ttl_secs = parse_ice_turn_ttl_secs(ice_turn_ttl_raw.as_deref())?;

        Ok(Some(Self {
            bind,
            database,
            registration_mode,
            relay_bind,
            iroh_relay_url,
            public_host,
            relay_secret,
            allow_anonymous_webrtc_proxy,
            cf_turn_token_id,
            cf_turn_api_token,
            ice_stun_urls,
            ice_turn_url,
            ice_turn_secret,
            ice_turn_ttl_secs,
            ice_turn_username,
            ice_turn_credential,
        }))
    }
}

pub fn parse_ice_turn_ttl_secs(raw: Option<&str>) -> Result<u64> {
    match raw.map(str::trim) {
        None | Some("") => Ok(DEFAULT_ICE_TURN_TTL_SECS),
        Some(v) => {
            let parsed = v.parse::<u64>().with_context(|| {
                format!("Invalid `--ice-turn-ttl-secs` value `{v}` (expected integer seconds).")
            })?;
            Ok(parsed.clamp(MIN_ICE_TURN_TTL_SECS, MAX_ICE_TURN_TTL_SECS))
        }
    }
}

fn parse_ice_stun_urls(raw: Option<&str>) -> Vec<String> {
    match raw.map(str::trim) {
        None | Some("") => vec![DEFAULT_ICE_STUN_URL.to_owned()],
        Some(v)
            if v.eq_ignore_ascii_case("none")
                || v.eq_ignore_ascii_case("disabled")
                || v.eq_ignore_ascii_case("off") =>
        {
            Vec::new()
        }
        Some(v) => v
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
    }
}

pub fn derive_relay_secret(secret: &str) -> [u8; 32] {
    let digest = Sha256::digest(secret.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn generate_random_relay_secret_checked() -> Result<[u8; 32]> {
    let mut secret = [0u8; 32];
    getrandom::fill(&mut secret).map_err(|err| anyhow!("Relay secret RNG unavailable: {err}"))?;
    Ok(secret)
}

fn generate_random_relay_secret() -> [u8; 32] {
    let mut secret = [0u8; 32];
    if getrandom::fill(&mut secret).is_err() {
        secret = derive_relay_secret("remoters-fallback-ephemeral-relay-secret");
    }
    secret
}

fn parse_bool_flag(raw: &str) -> Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => bail!("Invalid boolean value `{other}` (expected true/false/1/0)."),
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use std::{net::SocketAddr, path::PathBuf};

    use super::{DatabaseConfig, RegistrationMode, ServerConfig, derive_relay_secret};

    #[test]
    fn parses_cli_flags_and_database_targets() {
        let cfg = ServerConfig::from_env_and_args([
            "remoters-server",
            "--bind",
            "127.0.0.1:9999",
            "--db=/tmp/test-data.db",
            "--registration-mode=invite",
            "--relay-bind",
            "0.0.0.0:47822",
            "--iroh-relay-url=https://relay.example.com/",
            "--public-host=remote.example.com",
            "--relay-secret=my-super-secret",
            "--allow-anonymous-webrtc-proxy",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(cfg.bind, "127.0.0.1:9999".parse::<SocketAddr>().unwrap());
        assert_eq!(
            cfg.database,
            DatabaseConfig::Sqlite {
                path: PathBuf::from("/tmp/test-data.db"),
                in_memory: false
            }
        );
        assert_eq!(cfg.database.redacted_display(), "sqlite:/tmp/test-data.db");
        assert_eq!(cfg.registration_mode, RegistrationMode::Invite);
        assert_eq!(
            cfg.relay_bind,
            Some("0.0.0.0:47822".parse::<SocketAddr>().unwrap())
        );
        assert_eq!(
            cfg.iroh_relay_url.as_deref(),
            Some("https://relay.example.com")
        );
        assert_eq!(cfg.public_host.as_deref(), Some("remote.example.com"));
        assert_eq!(cfg.relay_secret, derive_relay_secret("my-super-secret"));
        assert!(cfg.allow_anonymous_webrtc_proxy);

        let pg = ServerConfig::from_env_and_args([
            "remoters-server",
            "--database-url",
            "postgres://remoters:super-secret@db.internal:5432/remoters?sslmode=require",
            "--registration-mode",
            "closed",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(
            pg.database,
            DatabaseConfig::Postgres {
                url: "postgres://remoters:super-secret@db.internal:5432/remoters?sslmode=require"
                    .to_owned()
            }
        );
        assert_eq!(
            pg.database.redacted_display(),
            "postgres://remoters:***@db.internal:5432/remoters?sslmode=require"
        );
        assert_eq!(pg.registration_mode, RegistrationMode::Closed);
        assert_eq!(pg.relay_bind, None);
        assert!(!pg.allow_anonymous_webrtc_proxy);
    }

    #[test]
    fn parses_sqlite_uris_memory_and_rejects_unknown_schemes() {
        assert_eq!(
            DatabaseConfig::parse(":memory:").unwrap(),
            DatabaseConfig::Sqlite {
                path: PathBuf::from(":memory:"),
                in_memory: true,
            }
        );
        assert_eq!(
            DatabaseConfig::parse("sqlite://:memory:").unwrap(),
            DatabaseConfig::Sqlite {
                path: PathBuf::from(":memory:"),
                in_memory: true,
            }
        );
        assert_eq!(
            DatabaseConfig::parse("sqlite:///data/remoters.db").unwrap(),
            DatabaseConfig::Sqlite {
                path: PathBuf::from("/data/remoters.db"),
                in_memory: false,
            }
        );
        assert_eq!(
            DatabaseConfig::parse("postgresql://user@localhost/remoters")
                .unwrap()
                .redacted_display(),
            "postgresql://user@localhost/remoters"
        );
        assert!(DatabaseConfig::parse("mysql://user:pass@localhost/db").is_err());
        assert!(DatabaseConfig::parse("sqlite://").is_err());
        assert!(DatabaseConfig::parse("   ").is_err());
    }

    #[test]
    fn help_flag_returns_none() {
        assert!(
            ServerConfig::from_env_and_args(["remoters-server", "--help"])
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn parses_ice_stun_and_turn_flags() {
        let defaults = ServerConfig::from_env_and_args(["remoters-server"])
            .unwrap()
            .unwrap();
        assert_eq!(defaults.ice_stun_urls, vec![super::DEFAULT_ICE_STUN_URL]);
        assert!(defaults.cf_turn_token_id.is_none());
        assert!(defaults.cf_turn_api_token.is_none());

        let custom = ServerConfig::from_env_and_args([
            "remoters-server",
            "--cf-turn-token-id",
            "cf-id-1",
            "--cf-turn-api-token=cf-api-tok",
            "--ice-stun-urls=stun:stun1.example.com:3478, stun:stun2.example.com:3478",
            "--ice-turn-url",
            "turn:turn.example.com:3478",
            "--ice-turn-username=turnuser",
            "--ice-turn-credential=turnpass",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(custom.cf_turn_token_id.as_deref(), Some("cf-id-1"));
        assert_eq!(custom.cf_turn_api_token.as_deref(), Some("cf-api-tok"));
        assert_eq!(
            custom.ice_stun_urls,
            vec!["stun:stun1.example.com:3478", "stun:stun2.example.com:3478"]
        );
        assert_eq!(
            custom.ice_turn_url.as_deref(),
            Some("turn:turn.example.com:3478")
        );
        assert_eq!(custom.ice_turn_username.as_deref(), Some("turnuser"));
        assert_eq!(custom.ice_turn_credential.as_deref(), Some("turnpass"));

        let disabled_stun =
            ServerConfig::from_env_and_args(["remoters-server", "--ice-stun-urls=disabled"])
                .unwrap()
                .unwrap();
        assert!(disabled_stun.ice_stun_urls.is_empty());

        let hmac_cfg = ServerConfig::from_env_and_args([
            "remoters-server",
            "--ice-turn-url=turn:turn.example.com:3478,turns:turn.example.com:5349?transport=tcp",
            "--ice-turn-secret",
            "coturn-shared-secret",
            "--ice-turn-ttl-secs",
            "10",
        ])
        .unwrap()
        .unwrap();
        assert_eq!(
            hmac_cfg.ice_turn_secret.as_deref(),
            Some("coturn-shared-secret")
        );
        assert_eq!(hmac_cfg.ice_turn_ttl_secs, super::MIN_ICE_TURN_TTL_SECS);

        let clamped_high =
            ServerConfig::from_env_and_args(["remoters-server", "--ice-turn-ttl-secs=9999999"])
                .unwrap()
                .unwrap();
        assert_eq!(clamped_high.ice_turn_ttl_secs, super::MAX_ICE_TURN_TTL_SECS);

        assert!(
            ServerConfig::from_env_and_args(["remoters-server", "--ice-turn-ttl-secs=abc"])
                .is_err()
        );
    }
}
