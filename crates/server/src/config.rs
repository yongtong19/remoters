use std::{net::SocketAddr, path::PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};

pub const DEFAULT_BIND: &str = "127.0.0.1:8787";
pub const DEFAULT_DATABASE_URL: &str = "./remoters-server.db";
pub const DEFAULT_RELAY_PORT: u16 = 47822;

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
        let mut allow_anonymous_webrtc_proxy = non_empty_env("REMOTERS_ALLOW_ANONYMOUS_WEBRTC_PROXY")
            .as_deref()
            .map(parse_bool_flag)
            .transpose()?
            .unwrap_or(false);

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
                let value = iter
                    .next()
                    .context("Expected `open`, `invite`, or `closed` after `--registration-mode`.")?;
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
            } else {
                bail!(
                    "Unknown argument `{arg}`. Supported flags: --bind, --db/--database-url/--data, --registration-mode, --relay-bind, --iroh-relay-url, --public-host, --relay-secret, --allow-anonymous-webrtc-proxy."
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

        Ok(Some(Self {
            bind,
            database,
            registration_mode,
            relay_bind,
            iroh_relay_url,
            public_host,
            relay_secret,
            allow_anonymous_webrtc_proxy,
        }))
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
}
