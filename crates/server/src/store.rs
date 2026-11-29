pub mod totp;

use std::{
    cmp::Reverse,
    collections::HashSet,
    net::{Ipv4Addr, SocketAddrV4},
    str::FromStr,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use pbkdf2::pbkdf2_hmac;
use remoters_core::{
    DEFAULT_PORT,
    account::{
        ACCESS_ROLE_GUEST, ACCESS_ROLE_OWNER, ACCESS_ROLE_SHARED, AccountUser, AuditLogRecord,
        AuthSession, CreateDeviceShareRequest, CreateGuestInviteRequest,
        CreateRegistrationInviteRequest, DeviceHeartbeat, DeviceMetrics, DeviceRecord,
        DeviceShareRecord, GuestInvitePublicInfo, GuestInviteRecord, GuestRedeemResponse,
        ONLINE_WINDOW_MS, PERM_CONTROL, PERM_VIEW_ONLY, ROLE_ADMIN, ROLE_MEMBER,
        RegistrationInviteRecord, TotpSetupResponse, UpdateDeviceRequest, UserSessionRecord,
    },
};
use sha2::{Digest, Sha256};
use sqlx::{
    PgPool, Row, SqlitePool,
    postgres::PgPoolOptions,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
};
use subtle::ConstantTimeEq;

use crate::config::{DatabaseConfig, RegistrationMode};

pub const PBKDF2_ROUNDS: u32 = 100_000;
pub const SESSION_TTL_MS: u64 = 30 * 24 * 60 * 60 * 1000;
pub const DEFAULT_REG_INVITE_TTL_SECS: u64 = 7 * 24 * 60 * 60;
pub const MAX_AUDIT_LIMIT: u32 = 500;

const SALT_BYTES: usize = 16;
const HASH_BYTES: usize = 32;
const TOKEN_BYTES: usize = 32;
const MAX_PASSWORD_BYTES: usize = 1024;
const MAX_DISPLAY_NAME_CHARS: usize = 64;
const MAX_GROUP_NAME_CHARS: usize = 64;
const MAX_TAGS: usize = 16;
const MAX_TAG_CHARS: usize = 32;
const MAX_LABEL_CHARS: usize = 128;

const BASE_SCHEMA_STATEMENTS: &[&str] = &[
    r#"CREATE TABLE IF NOT EXISTS users (
        id TEXT PRIMARY KEY,
        username TEXT NOT NULL,
        username_lower TEXT NOT NULL UNIQUE,
        display_name TEXT,
        password_salt_b64 TEXT NOT NULL,
        password_hash_b64 TEXT NOT NULL,
        created_at_unix_ms BIGINT NOT NULL,
        role TEXT NOT NULL DEFAULT 'member',
        totp_secret TEXT,
        totp_enabled BOOLEAN NOT NULL DEFAULT FALSE
    )"#,
    r#"CREATE TABLE IF NOT EXISTS sessions (
        token_hash_b64 TEXT PRIMARY KEY,
        session_id TEXT,
        user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        device_label TEXT,
        ip_address TEXT,
        created_at_unix_ms BIGINT NOT NULL,
        last_used_unix_ms BIGINT NOT NULL DEFAULT 0,
        expires_at_unix_ms BIGINT NOT NULL
    )"#,
    "CREATE INDEX IF NOT EXISTS idx_sessions_user_id ON sessions(user_id)",
    "CREATE INDEX IF NOT EXISTS idx_sessions_expires_at ON sessions(expires_at_unix_ms)",
    r#"CREATE TABLE IF NOT EXISTS devices (
        user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        device_id TEXT NOT NULL,
        name TEXT NOT NULL,
        platform TEXT NOT NULL,
        host_address TEXT,
        pairing_code TEXT,
        sharing BOOLEAN NOT NULL,
        view_only BOOLEAN NOT NULL,
        display_label TEXT NOT NULL,
        last_seen_unix_ms BIGINT NOT NULL,
        group_name TEXT,
        tags_json TEXT NOT NULL DEFAULT '[]',
        mac_address TEXT,
        metrics_json TEXT,
        require_approval BOOLEAN NOT NULL DEFAULT FALSE,
        iroh_endpoint_id TEXT,
        iroh_relay_url TEXT,
        iroh_direct_addrs_json TEXT NOT NULL DEFAULT '[]',
        PRIMARY KEY (user_id, device_id)
    )"#,
    "CREATE INDEX IF NOT EXISTS idx_devices_user_id ON devices(user_id)",
    r#"CREATE TABLE IF NOT EXISTS registration_invites (
        id TEXT PRIMARY KEY,
        code TEXT NOT NULL UNIQUE,
        created_by_user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        max_uses INTEGER NOT NULL,
        uses_count INTEGER NOT NULL DEFAULT 0,
        expires_at_unix_ms BIGINT,
        revoked_at_unix_ms BIGINT,
        created_at_unix_ms BIGINT NOT NULL
    )"#,
    "CREATE INDEX IF NOT EXISTS idx_reg_invites_code ON registration_invites(code)",
    r#"CREATE TABLE IF NOT EXISTS device_shares (
        owner_user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        device_id TEXT NOT NULL,
        grantee_user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        permission TEXT NOT NULL,
        allow_file_transfer BOOLEAN NOT NULL DEFAULT FALSE,
        require_approval BOOLEAN NOT NULL DEFAULT FALSE,
        expires_at_unix_ms BIGINT,
        created_at_unix_ms BIGINT NOT NULL,
        PRIMARY KEY (owner_user_id, device_id, grantee_user_id),
        FOREIGN KEY (owner_user_id, device_id) REFERENCES devices(user_id, device_id) ON DELETE CASCADE
    )"#,
    "CREATE INDEX IF NOT EXISTS idx_device_shares_grantee ON device_shares(grantee_user_id)",
    "CREATE INDEX IF NOT EXISTS idx_device_shares_device ON device_shares(owner_user_id, device_id)",
    r#"CREATE TABLE IF NOT EXISTS guest_invites (
        id TEXT PRIMARY KEY,
        code TEXT NOT NULL UNIQUE,
        token_hash TEXT,
        device_id TEXT NOT NULL,
        creator_user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        label TEXT,
        permission TEXT NOT NULL,
        max_uses INTEGER NOT NULL,
        uses_count INTEGER NOT NULL DEFAULT 0,
        expires_at_unix_ms BIGINT NOT NULL,
        revoked_at_unix_ms BIGINT,
        created_at_unix_ms BIGINT NOT NULL,
        FOREIGN KEY (creator_user_id, device_id) REFERENCES devices(user_id, device_id) ON DELETE CASCADE
    )"#,
    "CREATE INDEX IF NOT EXISTS idx_guest_invites_device ON guest_invites(creator_user_id, device_id)",
    r#"CREATE TABLE IF NOT EXISTS guest_tokens (
        token_hash TEXT PRIMARY KEY,
        invite_id TEXT NOT NULL REFERENCES guest_invites(id) ON DELETE CASCADE,
        device_id TEXT NOT NULL,
        owner_user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
        permission TEXT NOT NULL,
        require_approval BOOLEAN NOT NULL DEFAULT FALSE,
        expires_at_unix_ms BIGINT NOT NULL,
        created_at_unix_ms BIGINT NOT NULL
    )"#,
    "CREATE INDEX IF NOT EXISTS idx_guest_tokens_invite ON guest_tokens(invite_id)",
    r#"CREATE TABLE IF NOT EXISTS audit_logs (
        id TEXT PRIMARY KEY,
        user_id TEXT,
        owner_user_id TEXT,
        actor_username TEXT,
        device_id TEXT,
        event_type TEXT NOT NULL,
        source_ip TEXT,
        protocol TEXT,
        duration_ms BIGINT,
        details_json TEXT,
        created_at_unix_ms BIGINT NOT NULL
    )"#,
    "CREATE INDEX IF NOT EXISTS idx_audit_logs_created_at ON audit_logs(created_at_unix_ms)",
    "CREATE INDEX IF NOT EXISTS idx_audit_logs_user_id ON audit_logs(user_id)",
    "CREATE INDEX IF NOT EXISTS idx_audit_logs_device_id ON audit_logs(device_id)",
];

#[derive(Debug)]
pub enum StoreError {
    BadRequest(String),
    Unauthorized(String),
    Forbidden(String),
    TotpRequired(String),
    Conflict(String),
    NotFound(String),
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for StoreError {
    fn from(value: anyhow::Error) -> Self {
        Self::Internal(value)
    }
}

impl From<sqlx::Error> for StoreError {
    fn from(value: sqlx::Error) -> Self {
        Self::Internal(value.into())
    }
}

/// Authorized access grant returned for device-level operations (WebRTC proxy, relay tickets, approval).
#[derive(Clone, Debug)]
pub struct DeviceAccessGrant {
    pub device: DeviceRecord,
    pub owner_user_id: String,
    /// Raw host pairing code (for server-side forwarding even when stripped from restricted `DeviceRecord`).
    pub host_pairing_code: Option<String>,
    pub access_role: String,
    pub view_only: bool,
    pub allow_file_transfer: bool,
    pub require_approval: bool,
    pub actor_user_id: Option<String>,
    pub actor_username: Option<String>,
}

/// Payload for inserting an entry into `audit_logs`.
#[derive(Clone, Debug, Default)]
pub struct NewAuditLog {
    pub user_id: Option<String>,
    /// Device owner's user ID for device-scoped audit events (enforces strict non-admin audit isolation).
    pub owner_user_id: Option<String>,
    pub actor_username: Option<String>,
    pub device_id: Option<String>,
    pub event_type: String,
    pub source_ip: Option<String>,
    pub protocol: Option<String>,
    pub duration_ms: Option<u64>,
    pub details: Option<serde_json::Value>,
}

enum Backend {
    Sqlite(SqlitePool),
    Postgres(PgPool),
}

struct UserCredentialsRow {
    id: String,
    username: String,
    display_name: Option<String>,
    password_salt_b64: String,
    password_hash_b64: String,
    created_at_unix_ms: i64,
    role: String,
    totp_secret: Option<String>,
    totp_enabled: bool,
}

impl UserCredentialsRow {
    fn into_public(self) -> AccountUser {
        AccountUser {
            id: self.id,
            username: self.username,
            display_name: self.display_name,
            created_at_unix_ms: u64::try_from(self.created_at_unix_ms).unwrap_or_default(),
            role: self.role,
            totp_enabled: self.totp_enabled,
        }
    }
}

macro_rules! with_pool {
    ($self:expr, |$pool:ident| $body:expr) => {
        match &$self.backend {
            Backend::Sqlite($pool) => $body,
            Backend::Postgres($pool) => $body,
        }
    };
}

/// SQLite- or PostgreSQL-backed store for accounts, sessions, devices, shares, invites, 2FA, and audit logs.
pub struct AccountStore {
    backend: Backend,
}

impl AccountStore {
    /// Opens or initializes the configured SQLite or PostgreSQL database.
    pub async fn open(config: &DatabaseConfig) -> Result<Self> {
        let backend = match config {
            DatabaseConfig::Sqlite { path, in_memory } => {
                let pool = if *in_memory {
                    let options = SqliteConnectOptions::from_str("sqlite::memory:")?
                        .foreign_keys(true)
                        .busy_timeout(Duration::from_secs(5));
                    SqlitePoolOptions::new()
                        .max_connections(1)
                        .connect_with(options)
                        .await
                        .context("Could not initialize in-memory SQLite store.")?
                } else {
                    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                        tokio::fs::create_dir_all(parent).await.with_context(|| {
                            format!(
                                "Could not create SQLite database directory {}.",
                                parent.display()
                            )
                        })?;
                    }
                    let options = SqliteConnectOptions::new()
                        .filename(path)
                        .create_if_missing(true)
                        .journal_mode(SqliteJournalMode::Wal)
                        .foreign_keys(true)
                        .busy_timeout(Duration::from_secs(5));
                    SqlitePoolOptions::new()
                        .max_connections(8)
                        .connect_with(options)
                        .await
                        .with_context(|| {
                            format!("Could not open SQLite database at {}.", path.display())
                        })?
                };
                Backend::Sqlite(pool)
            }
            DatabaseConfig::Postgres { url } => {
                let pool = PgPoolOptions::new()
                    .max_connections(16)
                    .acquire_timeout(Duration::from_secs(10))
                    .connect(url)
                    .await
                    .context("Could not connect to PostgreSQL database.")?;
                Backend::Postgres(pool)
            }
        };

        let store = Self { backend };
        store.init_schema().await?;
        Ok(store)
    }

    /// Parses a path or database URL and opens the corresponding store.
    pub async fn open_url(raw: &str) -> Result<Self> {
        let config = DatabaseConfig::parse(raw)?;
        Self::open(&config).await
    }

    pub fn backend_name(&self) -> &'static str {
        match self.backend {
            Backend::Sqlite(_) => "sqlite",
            Backend::Postgres(_) => "postgres",
        }
    }

    async fn init_schema(&self) -> Result<()> {
        for ddl in BASE_SCHEMA_STATEMENTS {
            with_pool!(self, |pool| {
                sqlx::query(ddl)
                    .execute(pool)
                    .await
                    .with_context(|| format!("Failed to initialize database schema: {ddl}"))?;
            });
        }

        // Backward-compatible column additions for pre-upgrade databases (SQLite & PostgreSQL).
        self.add_column_if_missing("users", "role", "TEXT NOT NULL DEFAULT 'member'")
            .await?;
        self.add_column_if_missing("users", "totp_secret", "TEXT")
            .await?;
        self.add_column_if_missing("users", "totp_enabled", "BOOLEAN NOT NULL DEFAULT FALSE")
            .await?;

        self.add_column_if_missing("sessions", "session_id", "TEXT")
            .await?;
        self.add_column_if_missing("sessions", "device_label", "TEXT")
            .await?;
        self.add_column_if_missing("sessions", "ip_address", "TEXT")
            .await?;
        self.add_column_if_missing("sessions", "last_used_unix_ms", "BIGINT NOT NULL DEFAULT 0")
            .await?;

        self.add_column_if_missing("devices", "group_name", "TEXT")
            .await?;
        self.add_column_if_missing("devices", "tags_json", "TEXT NOT NULL DEFAULT '[]'")
            .await?;
        self.add_column_if_missing("devices", "mac_address", "TEXT")
            .await?;
        self.add_column_if_missing("devices", "metrics_json", "TEXT")
            .await?;
        self.add_column_if_missing(
            "devices",
            "require_approval",
            "BOOLEAN NOT NULL DEFAULT FALSE",
        )
        .await?;
        self.add_column_if_missing("devices", "iroh_endpoint_id", "TEXT")
            .await?;
        self.add_column_if_missing("devices", "iroh_relay_url", "TEXT")
            .await?;
        self.add_column_if_missing(
            "devices",
            "iroh_direct_addrs_json",
            "TEXT NOT NULL DEFAULT '[]'",
        )
        .await?;

        self.add_column_if_missing("audit_logs", "owner_user_id", "TEXT")
            .await?;

        // Backfill legacy sessions (`last_used_unix_ms` and opaque `session_id`).
        with_pool!(self, |pool| {
            sqlx::query(
                "CREATE INDEX IF NOT EXISTS idx_audit_logs_owner_user_id ON audit_logs(owner_user_id)",
            )
            .execute(pool)
            .await
            .context("Failed to create index on audit_logs(owner_user_id).")?;
            sqlx::query(
                "UPDATE sessions SET last_used_unix_ms = created_at_unix_ms WHERE last_used_unix_ms = 0",
            )
            .execute(pool)
            .await
            .context("Failed to backfill sessions.last_used_unix_ms.")?;

            let missing_ids: Vec<String> = sqlx::query_scalar(
                "SELECT token_hash_b64 FROM sessions WHERE session_id IS NULL OR session_id = ''",
            )
            .fetch_all(pool)
            .await
            .context("Failed to query legacy sessions missing session_id.")?;

            for token_hash in missing_ids {
                let sid = random_id("ses")?;
                sqlx::query("UPDATE sessions SET session_id = $1 WHERE token_hash_b64 = $2")
                    .bind(&sid)
                    .bind(&token_hash)
                    .execute(pool)
                    .await
                    .context("Failed to backfill sessions.session_id.")?;
            }

            sqlx::query(
                "CREATE UNIQUE INDEX IF NOT EXISTS idx_sessions_session_id ON sessions(session_id)",
            )
            .execute(pool)
            .await
            .context("Failed to create unique index on sessions(session_id).")?;

            // Promote earliest existing user to `admin` if no admin exists yet.
            let admin_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE role = 'admin'")
                    .fetch_one(pool)
                    .await
                    .context("Failed to check existing admin users.")?;
            if admin_count == 0 {
                sqlx::query(
                    "UPDATE users SET role = 'admin'
                     WHERE id = (SELECT id FROM users ORDER BY created_at_unix_ms ASC, id ASC LIMIT 1)",
                )
                .execute(pool)
                .await
                .context("Failed to promote earliest existing user to admin.")?;
            }
        });

        Ok(())
    }

    async fn add_column_if_missing(
        &self,
        table: &str,
        column: &str,
        column_def: &str,
    ) -> Result<()> {
        match &self.backend {
            Backend::Sqlite(pool) => {
                let pragma = format!("PRAGMA table_info({table})");
                let rows = sqlx::query(&pragma)
                    .fetch_all(pool)
                    .await
                    .with_context(|| format!("Failed to inspect SQLite schema for `{table}`."))?;
                let exists = rows.iter().any(|row| {
                    row.try_get::<String, _>("name")
                        .map(|name| name.eq_ignore_ascii_case(column))
                        .unwrap_or(false)
                });
                if !exists {
                    let alter = format!("ALTER TABLE {table} ADD COLUMN {column} {column_def}");
                    sqlx::query(&alter).execute(pool).await.with_context(|| {
                        format!("Failed to migrate SQLite table `{table}` adding `{column}`.")
                    })?;
                }
            }
            Backend::Postgres(pool) => {
                let alter =
                    format!("ALTER TABLE {table} ADD COLUMN IF NOT EXISTS {column} {column_def}");
                sqlx::query(&alter).execute(pool).await.with_context(|| {
                    format!("Failed to migrate PostgreSQL table `{table}` adding `{column}`.")
                })?;
            }
        }
        Ok(())
    }

    // --- Authentication, Sessions & 2FA ---

    pub async fn register(
        &self,
        username: &str,
        password: &str,
        display_name: Option<&str>,
    ) -> std::result::Result<AuthSession, StoreError> {
        self.register_with_options(
            username,
            password,
            display_name,
            RegistrationMode::Open,
            None,
            None,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn register_with_options(
        &self,
        username: &str,
        password: &str,
        display_name: Option<&str>,
        mode: RegistrationMode,
        invite_code: Option<&str>,
        device_label: Option<&str>,
        ip_address: Option<&str>,
    ) -> std::result::Result<AuthSession, StoreError> {
        if mode == RegistrationMode::Closed {
            return Err(StoreError::Forbidden(
                "Registration is closed on this server.".to_owned(),
            ));
        }

        let username = validate_username(username)?.to_owned();
        let username_lower = username.to_ascii_lowercase();
        validate_password(password)?;
        let display_name = normalize_display_name(display_name)?;
        let device_label = normalize_optional_label(device_label, MAX_LABEL_CHARS)?;
        let ip_address = normalize_optional_label(ip_address, 64)?;
        let invite_code = invite_code
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        if mode == RegistrationMode::Invite && invite_code.is_none() {
            return Err(StoreError::Forbidden(
                "A registration invite code is required.".to_owned(),
            ));
        }

        let now_ms = unix_now_ms();
        let expires_at_unix_ms = now_ms.saturating_add(SESSION_TTL_MS);
        let now_i64 = to_db_timestamp(now_ms)?;
        let expires_i64 = to_db_timestamp(expires_at_unix_ms)?;

        let password_owned = password.to_owned();
        let (salt_b64, hash_b64) =
            tokio::task::spawn_blocking(move || hash_password(&password_owned))
                .await
                .map_err(|error| anyhow!("Password hashing task failed: {error}"))??;
        let user_id = random_id("usr")?;
        let session_id = random_id("ses")?;
        let (raw_token, token_hash_b64) = generate_session_token()?;

        let role = with_pool!(self, |pool| {
            let mut tx = pool.begin().await?;
            sqlx::query("DELETE FROM sessions WHERE expires_at_unix_ms <= $1")
                .bind(now_i64)
                .execute(&mut *tx)
                .await?;

            if mode == RegistrationMode::Invite {
                let code = invite_code.as_deref().unwrap_or_default();
                let updated = sqlx::query(
                    "UPDATE registration_invites
                     SET uses_count = uses_count + 1
                     WHERE code = $1
                       AND revoked_at_unix_ms IS NULL
                       AND (expires_at_unix_ms IS NULL OR expires_at_unix_ms > $2)
                       AND (max_uses = 0 OR uses_count < max_uses)",
                )
                .bind(code)
                .bind(now_i64)
                .execute(&mut *tx)
                .await?
                .rows_affected();

                if updated == 0 {
                    return Err(StoreError::Forbidden(
                        "Registration invite code is invalid, expired, revoked, or exhausted."
                            .to_owned(),
                    ));
                }
            }

            let existing_users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
                .fetch_one(&mut *tx)
                .await?;
            let assigned_role = if existing_users == 0 {
                ROLE_ADMIN.to_owned()
            } else {
                ROLE_MEMBER.to_owned()
            };

            let insert_user = sqlx::query(
                "INSERT INTO users (id, username, username_lower, display_name, password_salt_b64, password_hash_b64, created_at_unix_ms, role, totp_secret, totp_enabled)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NULL, FALSE)",
            )
            .bind(&user_id)
            .bind(&username)
            .bind(&username_lower)
            .bind(&display_name)
            .bind(&salt_b64)
            .bind(&hash_b64)
            .bind(now_i64)
            .bind(&assigned_role)
            .execute(&mut *tx)
            .await;

            if let Err(error) = insert_user {
                if is_unique_violation(&error) {
                    return Err(StoreError::Conflict(format!(
                        "Username `{username}` is already registered."
                    )));
                }
                return Err(error.into());
            }

            sqlx::query(
                "INSERT INTO sessions (token_hash_b64, session_id, user_id, device_label, ip_address, created_at_unix_ms, last_used_unix_ms, expires_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(&token_hash_b64)
            .bind(&session_id)
            .bind(&user_id)
            .bind(&device_label)
            .bind(&ip_address)
            .bind(now_i64)
            .bind(now_i64)
            .bind(expires_i64)
            .execute(&mut *tx)
            .await?;

            tx.commit().await?;
            assigned_role
        });

        let _ = self
            .record_audit_log(NewAuditLog {
                user_id: Some(user_id.clone()),
                owner_user_id: None,
                actor_username: Some(username.clone()),
                device_id: None,
                event_type: "auth_register".to_owned(),
                source_ip: ip_address,
                protocol: Some("http".to_owned()),
                duration_ms: None,
                details: Some(serde_json::json!({ "role": role })),
            })
            .await;

        Ok(AuthSession {
            token: raw_token,
            user: AccountUser {
                id: user_id,
                username,
                display_name,
                created_at_unix_ms: now_ms,
                role,
                totp_enabled: false,
            },
            expires_at_unix_ms: Some(expires_at_unix_ms),
        })
    }

    pub async fn login(
        &self,
        username: &str,
        password: &str,
    ) -> std::result::Result<AuthSession, StoreError> {
        self.login_with_options(username, password, None, None, None)
            .await
    }

    pub async fn login_with_options(
        &self,
        username: &str,
        password: &str,
        totp_code: Option<&str>,
        device_label: Option<&str>,
        ip_address: Option<&str>,
    ) -> std::result::Result<AuthSession, StoreError> {
        let trimmed = username.trim();
        if trimmed.is_empty() || password.is_empty() {
            return Err(StoreError::BadRequest(
                "Username and password are required.".to_owned(),
            ));
        }
        let username_lower = trimmed.to_ascii_lowercase();
        let device_label = normalize_optional_label(device_label, MAX_LABEL_CHARS)?;
        let ip_address = normalize_optional_label(ip_address, 64)?;
        let now_ms = unix_now_ms();
        let expires_at_unix_ms = now_ms.saturating_add(SESSION_TTL_MS);
        let now_i64 = to_db_timestamp(now_ms)?;
        let expires_i64 = to_db_timestamp(expires_at_unix_ms)?;

        let row = self
            .fetch_user_credentials_by_lower(&username_lower)
            .await?;

        let Some(user) = row else {
            let _ = self
                .record_audit_log(NewAuditLog {
                    user_id: None,
                    owner_user_id: None,
                    actor_username: Some(trimmed.to_owned()),
                    device_id: None,
                    event_type: "auth_failed".to_owned(),
                    source_ip: ip_address,
                    protocol: Some("http".to_owned()),
                    duration_ms: None,
                    details: Some(serde_json::json!({ "reason": "unknown_user" })),
                })
                .await;
            return Err(StoreError::Unauthorized(
                "Invalid username or password.".to_owned(),
            ));
        };

        let password_owned = password.to_owned();
        let salt = user.password_salt_b64.clone();
        let expected_hash = user.password_hash_b64.clone();
        let valid = tokio::task::spawn_blocking(move || {
            verify_password(&password_owned, &salt, &expected_hash)
        })
        .await
        .map_err(|error| anyhow!("Password verification task failed: {error}"))??;

        if !valid {
            let _ = self
                .record_audit_log(NewAuditLog {
                    user_id: Some(user.id.clone()),
                    owner_user_id: None,
                    actor_username: Some(user.username.clone()),
                    device_id: None,
                    event_type: "auth_failed".to_owned(),
                    source_ip: ip_address,
                    protocol: Some("http".to_owned()),
                    duration_ms: None,
                    details: Some(serde_json::json!({ "reason": "invalid_password" })),
                })
                .await;
            return Err(StoreError::Unauthorized(
                "Invalid username or password.".to_owned(),
            ));
        }

        if user.totp_enabled {
            let Some(secret) = user.totp_secret.as_deref() else {
                return Err(StoreError::Internal(anyhow!(
                    "User has totp_enabled=true without a stored TOTP secret."
                )));
            };
            let code = totp_code.map(str::trim).filter(|c| !c.is_empty());
            let Some(code) = code else {
                return Err(StoreError::TotpRequired(
                    "Two-factor authentication code is required.".to_owned(),
                ));
            };
            let totp_ok = totp::verify(secret, code, now_ms / 1000)?;
            if !totp_ok {
                let _ = self
                    .record_audit_log(NewAuditLog {
                        user_id: Some(user.id.clone()),
                        owner_user_id: None,
                        actor_username: Some(user.username.clone()),
                        device_id: None,
                        event_type: "auth_failed".to_owned(),
                        source_ip: ip_address,
                        protocol: Some("http".to_owned()),
                        duration_ms: None,
                        details: Some(serde_json::json!({ "reason": "invalid_totp" })),
                    })
                    .await;
                return Err(StoreError::Unauthorized(
                    "Invalid two-factor authentication code.".to_owned(),
                ));
            }
        }

        let session_id = random_id("ses")?;
        let (raw_token, token_hash_b64) = generate_session_token()?;
        with_pool!(self, |pool| {
            let mut tx = pool.begin().await?;
            sqlx::query("DELETE FROM sessions WHERE expires_at_unix_ms <= $1")
                .bind(now_i64)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "INSERT INTO sessions (token_hash_b64, session_id, user_id, device_label, ip_address, created_at_unix_ms, last_used_unix_ms, expires_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(&token_hash_b64)
            .bind(&session_id)
            .bind(&user.id)
            .bind(&device_label)
            .bind(&ip_address)
            .bind(now_i64)
            .bind(now_i64)
            .bind(expires_i64)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        });

        let public_user = user.into_public();
        let _ = self
            .record_audit_log(NewAuditLog {
                user_id: Some(public_user.id.clone()),
                owner_user_id: None,
                actor_username: Some(public_user.username.clone()),
                device_id: None,
                event_type: "auth_login".to_owned(),
                source_ip: ip_address,
                protocol: Some("http".to_owned()),
                duration_ms: None,
                details: None,
            })
            .await;

        Ok(AuthSession {
            token: raw_token,
            user: public_user,
            expires_at_unix_ms: Some(expires_at_unix_ms),
        })
    }

    pub async fn authenticate(&self, token: &str) -> std::result::Result<AccountUser, StoreError> {
        let (user, _session_id) = self.authenticate_session(token).await?;
        Ok(user)
    }

    pub async fn authenticate_session(
        &self,
        token: &str,
    ) -> std::result::Result<(AccountUser, String), StoreError> {
        let token_hash_b64 = hash_token_b64(token)?;
        let now_i64 = to_db_timestamp(unix_now_ms())?;

        let result = with_pool!(self, |pool| {
            let row = sqlx::query(
                "SELECT s.session_id, u.id, u.username, u.display_name, u.created_at_unix_ms, u.role, u.totp_enabled
                 FROM sessions s
                 JOIN users u ON u.id = s.user_id
                 WHERE s.token_hash_b64 = $1 AND s.expires_at_unix_ms > $2",
            )
            .bind(&token_hash_b64)
            .bind(now_i64)
            .fetch_optional(pool)
            .await?;

            if let Some(r) = row {
                let created: i64 = r.try_get("created_at_unix_ms")?;
                let session_id: String = r.try_get("session_id")?;
                let user = AccountUser {
                    id: r.try_get("id")?,
                    username: r.try_get("username")?,
                    display_name: r.try_get("display_name")?,
                    created_at_unix_ms: u64::try_from(created).unwrap_or_default(),
                    role: r.try_get("role")?,
                    totp_enabled: r.try_get("totp_enabled")?,
                };
                let _ = sqlx::query(
                    "UPDATE sessions SET last_used_unix_ms = $1 WHERE token_hash_b64 = $2",
                )
                .bind(now_i64)
                .bind(&token_hash_b64)
                .execute(pool)
                .await;
                Some((user, session_id))
            } else {
                None
            }
        });

        result
            .ok_or_else(|| StoreError::Unauthorized("Invalid or expired session token.".to_owned()))
    }

    pub async fn logout(&self, token: &str) -> std::result::Result<(), StoreError> {
        let token_hash_b64 = hash_token_b64(token)?;
        let now_i64 = to_db_timestamp(unix_now_ms())?;

        let deleted = with_pool!(self, |pool| {
            let mut tx = pool.begin().await?;
            let result = sqlx::query(
                "DELETE FROM sessions WHERE token_hash_b64 = $1 AND expires_at_unix_ms > $2",
            )
            .bind(&token_hash_b64)
            .bind(now_i64)
            .execute(&mut *tx)
            .await?;
            sqlx::query("DELETE FROM sessions WHERE expires_at_unix_ms <= $1")
                .bind(now_i64)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            result.rows_affected()
        });

        if deleted == 0 {
            return Err(StoreError::Unauthorized(
                "Invalid or expired session token.".to_owned(),
            ));
        }
        Ok(())
    }

    pub async fn change_password(
        &self,
        token: &str,
        current_password: &str,
        new_password: &str,
    ) -> std::result::Result<(), StoreError> {
        let token_hash_b64 = hash_token_b64(token)?;
        let (user, _sid) = self.authenticate_session(token).await?;
        validate_password(new_password)?;

        let creds = self
            .fetch_user_credentials_by_id(&user.id)
            .await?
            .ok_or_else(|| StoreError::Unauthorized("User account not found.".to_owned()))?;

        let current_owned = current_password.to_owned();
        let salt = creds.password_salt_b64;
        let expected_hash = creds.password_hash_b64;
        let valid = tokio::task::spawn_blocking(move || {
            verify_password(&current_owned, &salt, &expected_hash)
        })
        .await
        .map_err(|error| anyhow!("Password verification task failed: {error}"))??;

        if !valid {
            return Err(StoreError::Unauthorized(
                "Current password is incorrect.".to_owned(),
            ));
        }

        let new_owned = new_password.to_owned();
        let (new_salt, new_hash) = tokio::task::spawn_blocking(move || hash_password(&new_owned))
            .await
            .map_err(|error| anyhow!("Password hashing task failed: {error}"))??;

        with_pool!(self, |pool| {
            let mut tx = pool.begin().await?;
            sqlx::query(
                "UPDATE users SET password_salt_b64 = $1, password_hash_b64 = $2 WHERE id = $3",
            )
            .bind(&new_salt)
            .bind(&new_hash)
            .bind(&user.id)
            .execute(&mut *tx)
            .await?;

            // Revoke all OTHER sessions for this user while keeping the current session active.
            sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND token_hash_b64 <> $2")
                .bind(&user.id)
                .bind(&token_hash_b64)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
        });

        let _ = self
            .record_audit_log(NewAuditLog {
                user_id: Some(user.id),
                owner_user_id: None,
                actor_username: Some(user.username),
                device_id: None,
                event_type: "password_changed".to_owned(),
                source_ip: None,
                protocol: Some("http".to_owned()),
                duration_ms: None,
                details: None,
            })
            .await;

        Ok(())
    }

    pub async fn list_sessions(
        &self,
        token: &str,
    ) -> std::result::Result<Vec<UserSessionRecord>, StoreError> {
        let (user, current_session_id) = self.authenticate_session(token).await?;
        let now_i64 = to_db_timestamp(unix_now_ms())?;

        let sessions = with_pool!(self, |pool| {
            let rows = sqlx::query(
                "SELECT session_id, device_label, ip_address, created_at_unix_ms, last_used_unix_ms, expires_at_unix_ms
                 FROM sessions
                 WHERE user_id = $1 AND expires_at_unix_ms > $2
                 ORDER BY last_used_unix_ms DESC, created_at_unix_ms DESC",
            )
            .bind(&user.id)
            .bind(now_i64)
            .fetch_all(pool)
            .await?;

            rows.into_iter()
                .map(|r| -> std::result::Result<UserSessionRecord, sqlx::Error> {
                    let session_id: String = r.try_get("session_id")?;
                    let created: i64 = r.try_get("created_at_unix_ms")?;
                    let last_used: i64 = r.try_get("last_used_unix_ms")?;
                    let expires: i64 = r.try_get("expires_at_unix_ms")?;
                    let current = session_id == current_session_id;
                    Ok(UserSessionRecord {
                        session_id,
                        device_label: r.try_get("device_label")?,
                        ip_address: r.try_get("ip_address")?,
                        created_at_unix_ms: u64::try_from(created).unwrap_or_default(),
                        last_used_unix_ms: u64::try_from(last_used).unwrap_or_default(),
                        expires_at_unix_ms: u64::try_from(expires).unwrap_or_default(),
                        current,
                    })
                })
                .collect::<std::result::Result<Vec<_>, _>>()?
        });

        Ok(sessions)
    }

    pub async fn revoke_session(
        &self,
        token: &str,
        session_id: &str,
    ) -> std::result::Result<(), StoreError> {
        let session_id = session_id.trim();
        if session_id.is_empty() {
            return Err(StoreError::BadRequest("Session ID is required.".to_owned()));
        }
        let user = self.authenticate(token).await?;

        let deleted = with_pool!(self, |pool| {
            sqlx::query("DELETE FROM sessions WHERE user_id = $1 AND session_id = $2")
                .bind(&user.id)
                .bind(session_id)
                .execute(pool)
                .await?
                .rows_affected()
        });

        if deleted == 0 {
            return Err(StoreError::NotFound("Session not found.".to_owned()));
        }
        Ok(())
    }

    pub async fn setup_totp(
        &self,
        token: &str,
    ) -> std::result::Result<TotpSetupResponse, StoreError> {
        let user = self.authenticate(token).await?;
        if user.totp_enabled {
            return Err(StoreError::Conflict(
                "Two-factor authentication is already enabled. Disable it first to reconfigure."
                    .to_owned(),
            ));
        }
        let secret = totp::generate_secret()?;
        let (otpauth_uri, qr_code_data_url) = totp::provisioning_material(&user.username, &secret)?;

        with_pool!(self, |pool| {
            sqlx::query("UPDATE users SET totp_secret = $1, totp_enabled = FALSE WHERE id = $2")
                .bind(&secret)
                .bind(&user.id)
                .execute(pool)
                .await?;
        });

        Ok(TotpSetupResponse {
            secret,
            otpauth_uri,
            qr_code_data_url: Some(qr_code_data_url),
        })
    }

    pub async fn enable_totp(
        &self,
        token: &str,
        code: &str,
    ) -> std::result::Result<(), StoreError> {
        let user = self.authenticate(token).await?;
        let creds = self
            .fetch_user_credentials_by_id(&user.id)
            .await?
            .ok_or_else(|| StoreError::Unauthorized("User account not found.".to_owned()))?;
        let Some(secret) = creds.totp_secret.as_deref() else {
            return Err(StoreError::BadRequest(
                "Call 2FA setup before enabling two-factor authentication.".to_owned(),
            ));
        };
        let now_secs = unix_now_ms() / 1000;
        if !totp::verify(secret, code, now_secs)? {
            return Err(StoreError::Unauthorized(
                "Invalid two-factor authentication code.".to_owned(),
            ));
        }

        with_pool!(self, |pool| {
            sqlx::query("UPDATE users SET totp_enabled = TRUE WHERE id = $1")
                .bind(&user.id)
                .execute(pool)
                .await?;
        });

        let _ = self
            .record_audit_log(NewAuditLog {
                user_id: Some(user.id),
                owner_user_id: None,
                actor_username: Some(user.username),
                device_id: None,
                event_type: "totp_enabled".to_owned(),
                source_ip: None,
                protocol: Some("http".to_owned()),
                duration_ms: None,
                details: None,
            })
            .await;

        Ok(())
    }

    pub async fn disable_totp(
        &self,
        token: &str,
        password: Option<&str>,
        code: Option<&str>,
    ) -> std::result::Result<(), StoreError> {
        let user = self.authenticate(token).await?;
        let creds = self
            .fetch_user_credentials_by_id(&user.id)
            .await?
            .ok_or_else(|| StoreError::Unauthorized("User account not found.".to_owned()))?;

        let password = password.filter(|p| !p.is_empty());
        let code = code.map(str::trim).filter(|c| !c.is_empty());
        if password.is_none() && code.is_none() {
            return Err(StoreError::BadRequest(
                "Current password or a valid 2FA code is required to disable 2FA.".to_owned(),
            ));
        }

        let mut verified = false;
        if let Some(pwd) = password {
            let pwd_owned = pwd.to_owned();
            let salt = creds.password_salt_b64.clone();
            let hash = creds.password_hash_b64.clone();
            let ok = tokio::task::spawn_blocking(move || verify_password(&pwd_owned, &salt, &hash))
                .await
                .map_err(|error| anyhow!("Password verification task failed: {error}"))??;
            if ok {
                verified = true;
            }
        }
        if !verified
            && let (Some(c), Some(secret)) = (code, creds.totp_secret.as_deref())
            && totp::verify(secret, c, unix_now_ms() / 1000)?
        {
            verified = true;
        }

        if !verified {
            return Err(StoreError::Unauthorized(
                "Invalid password or two-factor authentication code.".to_owned(),
            ));
        }

        with_pool!(self, |pool| {
            sqlx::query("UPDATE users SET totp_secret = NULL, totp_enabled = FALSE WHERE id = $1")
                .bind(&user.id)
                .execute(pool)
                .await?;
        });

        let _ = self
            .record_audit_log(NewAuditLog {
                user_id: Some(user.id),
                owner_user_id: None,
                actor_username: Some(user.username),
                device_id: None,
                event_type: "totp_disabled".to_owned(),
                source_ip: None,
                protocol: Some("http".to_owned()),
                duration_ms: None,
                details: None,
            })
            .await;

        Ok(())
    }

    // --- Admin Registration Invites ---

    pub async fn create_registration_invite(
        &self,
        token: &str,
        req: CreateRegistrationInviteRequest,
    ) -> std::result::Result<RegistrationInviteRecord, StoreError> {
        let user = self.authenticate(token).await?;
        if !user.is_admin() {
            return Err(StoreError::Forbidden(
                "Only administrators can manage registration invites.".to_owned(),
            ));
        }

        let max_uses = req.max_uses.unwrap_or(1);
        let now_ms = unix_now_ms();
        let expires_at_unix_ms = match req.expires_in_secs {
            Some(0) => None,
            Some(secs) => Some(now_ms.saturating_add(secs.saturating_mul(1000))),
            None => Some(now_ms.saturating_add(DEFAULT_REG_INVITE_TTL_SECS * 1000)),
        };

        let id = random_id("rinv")?;
        let code = random_invite_code(12)?;
        let now_i64 = to_db_timestamp(now_ms)?;
        let expires_i64 = expires_at_unix_ms.map(to_db_timestamp).transpose()?;
        let max_uses_i32 = i32::try_from(max_uses)
            .map_err(|_| StoreError::BadRequest("max_uses is too large.".to_owned()))?;

        with_pool!(self, |pool| {
            sqlx::query(
                "INSERT INTO registration_invites (id, code, created_by_user_id, max_uses, uses_count, expires_at_unix_ms, revoked_at_unix_ms, created_at_unix_ms)
                 VALUES ($1, $2, $3, $4, 0, $5, NULL, $6)",
            )
            .bind(&id)
            .bind(&code)
            .bind(&user.id)
            .bind(max_uses_i32)
            .bind(expires_i64)
            .bind(now_i64)
            .execute(pool)
            .await?;
        });

        Ok(RegistrationInviteRecord {
            id,
            code,
            created_by_user_id: user.id,
            max_uses,
            uses_count: 0,
            expires_at_unix_ms,
            revoked_at_unix_ms: None,
            created_at_unix_ms: now_ms,
        })
    }

    pub async fn list_registration_invites(
        &self,
        token: &str,
    ) -> std::result::Result<Vec<RegistrationInviteRecord>, StoreError> {
        let user = self.authenticate(token).await?;
        if !user.is_admin() {
            return Err(StoreError::Forbidden(
                "Only administrators can view registration invites.".to_owned(),
            ));
        }

        let invites = with_pool!(self, |pool| {
            let rows = sqlx::query(
                "SELECT id, code, created_by_user_id, max_uses, uses_count, expires_at_unix_ms, revoked_at_unix_ms, created_at_unix_ms
                 FROM registration_invites
                 ORDER BY created_at_unix_ms DESC",
            )
            .fetch_all(pool)
            .await?;

            rows.into_iter()
                .map(
                    |r| -> std::result::Result<RegistrationInviteRecord, sqlx::Error> {
                        let max_uses: i32 = r.try_get("max_uses")?;
                        let uses_count: i32 = r.try_get("uses_count")?;
                        let expires: Option<i64> = r.try_get("expires_at_unix_ms")?;
                        let revoked: Option<i64> = r.try_get("revoked_at_unix_ms")?;
                        let created: i64 = r.try_get("created_at_unix_ms")?;
                        Ok(RegistrationInviteRecord {
                            id: r.try_get("id")?,
                            code: r.try_get("code")?,
                            created_by_user_id: r.try_get("created_by_user_id")?,
                            max_uses: u32::try_from(max_uses).unwrap_or_default(),
                            uses_count: u32::try_from(uses_count).unwrap_or_default(),
                            expires_at_unix_ms: expires.and_then(|v| u64::try_from(v).ok()),
                            revoked_at_unix_ms: revoked.and_then(|v| u64::try_from(v).ok()),
                            created_at_unix_ms: u64::try_from(created).unwrap_or_default(),
                        })
                    },
                )
                .collect::<std::result::Result<Vec<_>, _>>()?
        });

        Ok(invites)
    }

    pub async fn revoke_registration_invite(
        &self,
        token: &str,
        invite_id: &str,
    ) -> std::result::Result<(), StoreError> {
        let user = self.authenticate(token).await?;
        if !user.is_admin() {
            return Err(StoreError::Forbidden(
                "Only administrators can revoke registration invites.".to_owned(),
            ));
        }
        let invite_id = invite_id.trim();
        if invite_id.is_empty() {
            return Err(StoreError::BadRequest("Invite ID is required.".to_owned()));
        }
        let now_i64 = to_db_timestamp(unix_now_ms())?;

        let updated = with_pool!(self, |pool| {
            sqlx::query(
                "UPDATE registration_invites
                 SET revoked_at_unix_ms = $1
                 WHERE id = $2 AND revoked_at_unix_ms IS NULL",
            )
            .bind(now_i64)
            .bind(invite_id)
            .execute(pool)
            .await?
            .rows_affected()
        });

        if updated == 0 {
            return Err(StoreError::NotFound(
                "Registration invite not found or already revoked.".to_owned(),
            ));
        }
        Ok(())
    }

    // --- Devices & Device Management ---

    pub async fn heartbeat(
        &self,
        token: &str,
        heartbeat: DeviceHeartbeat,
    ) -> std::result::Result<DeviceRecord, StoreError> {
        let device_id = heartbeat.device_id.trim().to_owned();
        if device_id.is_empty() || device_id.len() > 128 {
            return Err(StoreError::BadRequest(
                "Device ID must be between 1 and 128 characters.".to_owned(),
            ));
        }
        let name = heartbeat.name.trim().to_owned();
        if name.is_empty() || name.len() > 128 {
            return Err(StoreError::BadRequest(
                "Device name must be between 1 and 128 characters.".to_owned(),
            ));
        }
        let platform = heartbeat.platform.trim().to_owned();
        if platform.is_empty() || platform.len() > 64 {
            return Err(StoreError::BadRequest(
                "Device platform must be between 1 and 64 characters.".to_owned(),
            ));
        }

        let token_hash_b64 = hash_token_b64(token)?;
        let now_ms = unix_now_ms();
        let now_i64 = to_db_timestamp(now_ms)?;

        let host_address = heartbeat
            .host_address
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        let pairing_code = heartbeat
            .pairing_code
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        let display_label = heartbeat.display_label.trim().to_owned();
        let mac_address = heartbeat
            .mac_address
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(normalize_mac_address)
            .transpose()?;
        let group_name = heartbeat
            .group_name
            .as_deref()
            .map(normalize_group_name)
            .transpose()?
            .flatten();
        let tags_json = heartbeat
            .tags
            .as_ref()
            .map(|tags| serialize_tags(tags))
            .transpose()?;
        let metrics_json = heartbeat
            .metrics
            .as_ref()
            .map(|m| serde_json::to_string(m).context("Could not serialize device metrics."))
            .transpose()?;
        let iroh_endpoint_id =
            normalize_optional_label(heartbeat.iroh_endpoint_id.as_deref(), 128)?;
        let iroh_relay_url = normalize_iroh_relay_url(heartbeat.iroh_relay_url.as_deref())?;
        let iroh_direct_addrs_json =
            serialize_iroh_direct_addrs(heartbeat.iroh_direct_addrs.as_deref().unwrap_or(&[]))?;

        let user_id = self.active_user_id(&token_hash_b64, now_i64).await?;

        with_pool!(self, |pool| {
            let insert_tags = tags_json.as_deref().unwrap_or("[]");
            let insert_req_approval = heartbeat.require_approval.unwrap_or(false);
            sqlx::query(
                "INSERT INTO devices (
                    user_id, device_id, name, platform, host_address, pairing_code,
                    sharing, view_only, display_label, last_seen_unix_ms,
                    group_name, tags_json, mac_address, metrics_json, require_approval,
                    iroh_endpoint_id, iroh_relay_url, iroh_direct_addrs_json
                 )
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $18, $19, $20)
                 ON CONFLICT (user_id, device_id) DO UPDATE SET
                    name = EXCLUDED.name,
                    platform = EXCLUDED.platform,
                    host_address = EXCLUDED.host_address,
                    pairing_code = EXCLUDED.pairing_code,
                    sharing = EXCLUDED.sharing,
                    view_only = EXCLUDED.view_only,
                    display_label = EXCLUDED.display_label,
                    last_seen_unix_ms = EXCLUDED.last_seen_unix_ms,
                    group_name = COALESCE(EXCLUDED.group_name, devices.group_name),
                    tags_json = CASE WHEN $16 THEN EXCLUDED.tags_json ELSE devices.tags_json END,
                    mac_address = COALESCE(devices.mac_address, EXCLUDED.mac_address),
                    metrics_json = COALESCE(EXCLUDED.metrics_json, devices.metrics_json),
                    require_approval = CASE WHEN $17 THEN EXCLUDED.require_approval ELSE devices.require_approval END,
                    iroh_endpoint_id = EXCLUDED.iroh_endpoint_id,
                    iroh_relay_url = EXCLUDED.iroh_relay_url,
                    iroh_direct_addrs_json = EXCLUDED.iroh_direct_addrs_json",
            )
            .bind(&user_id)
            .bind(&device_id)
            .bind(&name)
            .bind(&platform)
            .bind(&host_address)
            .bind(&pairing_code)
            .bind(heartbeat.sharing)
            .bind(heartbeat.view_only)
            .bind(&display_label)
            .bind(now_i64)
            .bind(&group_name)
            .bind(insert_tags)
            .bind(&mac_address)
            .bind(&metrics_json)
            .bind(insert_req_approval)
            .bind(tags_json.is_some())
            .bind(heartbeat.require_approval.is_some())
            .bind(&iroh_endpoint_id)
            .bind(&iroh_relay_url)
            .bind(&iroh_direct_addrs_json)
            .execute(pool)
            .await?;
        });

        self.fetch_owned_device_row(&user_id, &device_id, now_ms)
            .await?
            .ok_or_else(|| StoreError::Internal(anyhow!("Device disappeared after upsert.")))
    }

    pub async fn update_device(
        &self,
        token: &str,
        device_id: &str,
        req: UpdateDeviceRequest,
    ) -> std::result::Result<DeviceRecord, StoreError> {
        let device_id = device_id.trim();
        if device_id.is_empty() {
            return Err(StoreError::BadRequest("Device ID is required.".to_owned()));
        }
        let now_ms = unix_now_ms();
        let (user, mut device) = self.get_owned_device_at(token, device_id, now_ms).await?;

        if let Some(new_name) = req.name {
            let trimmed = new_name.trim();
            if trimmed.is_empty() || trimmed.len() > 128 {
                return Err(StoreError::BadRequest(
                    "Device name must be between 1 and 128 characters.".to_owned(),
                ));
            }
            device.name = trimmed.to_owned();
        }
        if let Some(new_group) = req.group_name {
            device.group_name = normalize_group_name(&new_group)?;
        }
        if let Some(new_tags) = req.tags {
            let normalized = normalize_tags(&new_tags)?;
            device.tags = normalized;
        }
        if let Some(new_mac) = req.mac_address {
            let trimmed = new_mac.trim();
            device.mac_address = if trimmed.is_empty() {
                None
            } else {
                Some(normalize_mac_address(trimmed)?)
            };
        }
        if let Some(require_approval) = req.require_approval {
            device.require_approval = require_approval;
        }

        let tags_json = serde_json::to_string(&device.tags)
            .context("Could not serialize updated device tags.")?;

        with_pool!(self, |pool| {
            sqlx::query(
                "UPDATE devices
                 SET name = $1, group_name = $2, tags_json = $3, mac_address = $4, require_approval = $5
                 WHERE user_id = $6 AND device_id = $7",
            )
            .bind(&device.name)
            .bind(&device.group_name)
            .bind(&tags_json)
            .bind(&device.mac_address)
            .bind(device.require_approval)
            .bind(&user.id)
            .bind(device_id)
            .execute(pool)
            .await?;
        });

        Ok(device)
    }

    pub async fn list_devices(
        &self,
        token: &str,
    ) -> std::result::Result<Vec<DeviceRecord>, StoreError> {
        self.list_devices_at(token, unix_now_ms()).await
    }

    pub async fn list_devices_at(
        &self,
        token: &str,
        now_ms: u64,
    ) -> std::result::Result<Vec<DeviceRecord>, StoreError> {
        let token_hash_b64 = hash_token_b64(token)?;
        let now_i64 = to_db_timestamp(now_ms)?;
        let user_id = self.active_user_id(&token_hash_b64, now_i64).await?;

        let mut devices = with_pool!(self, |pool| {
            let owned_rows = sqlx::query(
                "SELECT device_id, name, platform, host_address, pairing_code, sharing, view_only,
                        display_label, last_seen_unix_ms, group_name, tags_json, mac_address,
                        metrics_json, require_approval, iroh_endpoint_id, iroh_relay_url,
                        iroh_direct_addrs_json
                 FROM devices
                 WHERE user_id = $1",
            )
            .bind(&user_id)
            .fetch_all(pool)
            .await?;

            let mut out = Vec::with_capacity(owned_rows.len());
            let mut owned_ids = HashSet::new();
            for r in owned_rows {
                let rec = decode_owned_device_row(&r, now_ms)?;
                owned_ids.insert(rec.device_id.clone());
                out.push(rec);
            }

            let shared_rows = sqlx::query(
                "SELECT d.device_id, d.name, d.platform, d.host_address, d.pairing_code, d.sharing,
                        d.view_only AS device_view_only, d.display_label, d.last_seen_unix_ms,
                        d.group_name, d.tags_json, d.mac_address, d.metrics_json,
                        d.require_approval AS device_require_approval,
                        d.iroh_endpoint_id, d.iroh_relay_url, d.iroh_direct_addrs_json,
                        s.permission, s.allow_file_transfer, s.require_approval AS share_require_approval,
                        u.username AS owner_username
                 FROM device_shares s
                 JOIN devices d ON d.user_id = s.owner_user_id AND d.device_id = s.device_id
                 JOIN users u ON u.id = s.owner_user_id
                 WHERE s.grantee_user_id = $1
                   AND (s.expires_at_unix_ms IS NULL OR s.expires_at_unix_ms > $2)",
            )
            .bind(&user_id)
            .bind(now_i64)
            .fetch_all(pool)
            .await?;

            for r in shared_rows {
                let device_id: String = r.try_get("device_id")?;
                if owned_ids.contains(&device_id) {
                    continue;
                }
                let last_seen_i64: i64 = r.try_get("last_seen_unix_ms")?;
                let last_seen_unix_ms = u64::try_from(last_seen_i64).unwrap_or_default();
                let permission: String = r.try_get("permission")?;
                let device_view_only: bool = r.try_get("device_view_only")?;
                let device_require_approval: bool = r.try_get("device_require_approval")?;
                let share_require_approval: bool = r.try_get("share_require_approval")?;
                let effective_view_only = device_view_only || permission == PERM_VIEW_ONLY;
                let effective_require_approval = device_require_approval || share_require_approval;
                let raw_pairing_code: Option<String> = r.try_get("pairing_code")?;
                // Strip owner-only pairing code when share is view_only or approval-gated.
                let exposed_pairing_code = if effective_view_only || effective_require_approval {
                    None
                } else {
                    raw_pairing_code
                };
                let tags_json: String = r.try_get("tags_json")?;
                let metrics_json: Option<String> = r.try_get("metrics_json")?;
                let iroh_direct_addrs_json: String = r.try_get("iroh_direct_addrs_json")?;
                out.push(DeviceRecord {
                    device_id,
                    name: r.try_get("name")?,
                    platform: r.try_get("platform")?,
                    host_address: r.try_get("host_address")?,
                    pairing_code: exposed_pairing_code,
                    sharing: r.try_get("sharing")?,
                    view_only: effective_view_only,
                    display_label: r.try_get("display_label")?,
                    last_seen_unix_ms,
                    online: is_device_online(now_ms, last_seen_unix_ms),
                    group_name: r.try_get("group_name")?,
                    tags: parse_tags_json(&tags_json),
                    mac_address: r.try_get("mac_address")?,
                    metrics: parse_metrics_json(metrics_json.as_deref()),
                    require_approval: effective_require_approval,
                    access_role: ACCESS_ROLE_SHARED.to_owned(),
                    owner_username: Some(r.try_get("owner_username")?),
                    allow_file_transfer: r.try_get("allow_file_transfer")?,
                    control_connected: false,
                    iroh_endpoint_id: r.try_get("iroh_endpoint_id")?,
                    iroh_relay_url: r.try_get("iroh_relay_url")?,
                    iroh_direct_addrs: parse_tags_json(&iroh_direct_addrs_json),
                });
            }

            Ok::<_, sqlx::Error>(out)
        })?;

        sort_devices(&mut devices);
        Ok(devices)
    }

    pub async fn delete_device(
        &self,
        token: &str,
        device_id: &str,
    ) -> std::result::Result<(), StoreError> {
        let device_id = device_id.trim();
        if device_id.is_empty() {
            return Err(StoreError::BadRequest("Device ID is required.".to_owned()));
        }
        let token_hash_b64 = hash_token_b64(token)?;
        let now_i64 = to_db_timestamp(unix_now_ms())?;
        let user_id = self.active_user_id(&token_hash_b64, now_i64).await?;

        let deleted = with_pool!(self, |pool| {
            sqlx::query("DELETE FROM devices WHERE user_id = $1 AND device_id = $2")
                .bind(&user_id)
                .bind(device_id)
                .execute(pool)
                .await?
                .rows_affected()
        });

        if deleted == 0 {
            return Err(StoreError::NotFound("Device not found.".to_owned()));
        }
        Ok(())
    }

    /// Returns the authenticated user and owned device, or `NotFound`/`Forbidden` if not owned.
    pub async fn get_owned_device(
        &self,
        token: &str,
        device_id: &str,
    ) -> std::result::Result<(AccountUser, DeviceRecord), StoreError> {
        self.get_owned_device_at(token, device_id, unix_now_ms())
            .await
    }

    async fn get_owned_device_at(
        &self,
        token: &str,
        device_id: &str,
        now_ms: u64,
    ) -> std::result::Result<(AccountUser, DeviceRecord), StoreError> {
        let device_id = device_id.trim();
        if device_id.is_empty() {
            return Err(StoreError::BadRequest("Device ID is required.".to_owned()));
        }
        let user = self.authenticate(token).await?;
        let Some(device) = self
            .fetch_owned_device_row(&user.id, device_id, now_ms)
            .await?
        else {
            return Err(StoreError::NotFound("Device not found.".to_owned()));
        };
        Ok((user, device))
    }

    /// Authorizes a Bearer token to access `device_id` (either as owner or via active non-expired `device_shares`).
    pub async fn authorize_device_access(
        &self,
        token: &str,
        device_id: &str,
    ) -> std::result::Result<DeviceAccessGrant, StoreError> {
        let device_id = device_id.trim();
        if device_id.is_empty() {
            return Err(StoreError::BadRequest("Device ID is required.".to_owned()));
        }
        let user = self.authenticate(token).await?;
        let now_ms = unix_now_ms();
        let now_i64 = to_db_timestamp(now_ms)?;

        if let Some(device) = self
            .fetch_owned_device_row(&user.id, device_id, now_ms)
            .await?
        {
            let host_pairing_code = device.pairing_code.clone();
            let view_only = device.view_only;
            let require_approval = device.require_approval;
            return Ok(DeviceAccessGrant {
                device,
                owner_user_id: user.id.clone(),
                host_pairing_code,
                access_role: ACCESS_ROLE_OWNER.to_owned(),
                view_only,
                allow_file_transfer: true,
                require_approval,
                actor_user_id: Some(user.id),
                actor_username: Some(user.username),
            });
        }

        let shared = with_pool!(self, |pool| {
            let row = sqlx::query(
                "SELECT s.owner_user_id, d.device_id, d.name, d.platform, d.host_address, d.pairing_code,
                        d.sharing, d.view_only AS device_view_only, d.display_label, d.last_seen_unix_ms,
                        d.group_name, d.tags_json, d.mac_address, d.metrics_json,
                        d.require_approval AS device_require_approval,
                        d.iroh_endpoint_id, d.iroh_relay_url, d.iroh_direct_addrs_json,
                        s.permission, s.allow_file_transfer, s.require_approval AS share_require_approval,
                        u.username AS owner_username
                 FROM device_shares s
                 JOIN devices d ON d.user_id = s.owner_user_id AND d.device_id = s.device_id
                 JOIN users u ON u.id = s.owner_user_id
                 WHERE s.grantee_user_id = $1 AND s.device_id = $2
                   AND (s.expires_at_unix_ms IS NULL OR s.expires_at_unix_ms > $3)
                 LIMIT 1",
            )
            .bind(&user.id)
            .bind(device_id)
            .bind(now_i64)
            .fetch_optional(pool)
            .await?;

            row.map(|r| -> std::result::Result<DeviceAccessGrant, sqlx::Error> {
                let owner_user_id: String = r.try_get("owner_user_id")?;
                let last_seen_i64: i64 = r.try_get("last_seen_unix_ms")?;
                let last_seen_unix_ms = u64::try_from(last_seen_i64).unwrap_or_default();
                let permission: String = r.try_get("permission")?;
                let device_view_only: bool = r.try_get("device_view_only")?;
                let device_require_approval: bool = r.try_get("device_require_approval")?;
                let share_require_approval: bool = r.try_get("share_require_approval")?;
                let effective_view_only = device_view_only || permission == PERM_VIEW_ONLY;
                let effective_require_approval = device_require_approval || share_require_approval;
                let host_pairing_code: Option<String> = r.try_get("pairing_code")?;
                let exposed_pairing_code = if effective_view_only || effective_require_approval {
                    None
                } else {
                    host_pairing_code.clone()
                };
                let allow_file_transfer: bool = r.try_get("allow_file_transfer")?;
                let tags_json: String = r.try_get("tags_json")?;
                let metrics_json: Option<String> = r.try_get("metrics_json")?;
                let iroh_direct_addrs_json: String = r.try_get("iroh_direct_addrs_json")?;
                let device = DeviceRecord {
                    device_id: r.try_get("device_id")?,
                    name: r.try_get("name")?,
                    platform: r.try_get("platform")?,
                    host_address: r.try_get("host_address")?,
                    pairing_code: exposed_pairing_code,
                    sharing: r.try_get("sharing")?,
                    view_only: effective_view_only,
                    display_label: r.try_get("display_label")?,
                    last_seen_unix_ms,
                    online: is_device_online(now_ms, last_seen_unix_ms),
                    group_name: r.try_get("group_name")?,
                    tags: parse_tags_json(&tags_json),
                    mac_address: r.try_get("mac_address")?,
                    metrics: parse_metrics_json(metrics_json.as_deref()),
                    require_approval: effective_require_approval,
                    access_role: ACCESS_ROLE_SHARED.to_owned(),
                    owner_username: Some(r.try_get("owner_username")?),
                    allow_file_transfer,
                    control_connected: false,
                    iroh_endpoint_id: r.try_get("iroh_endpoint_id")?,
                    iroh_relay_url: r.try_get("iroh_relay_url")?,
                    iroh_direct_addrs: parse_tags_json(&iroh_direct_addrs_json),
                };
                Ok(DeviceAccessGrant {
                    device,
                    owner_user_id,
                    host_pairing_code,
                    access_role: ACCESS_ROLE_SHARED.to_owned(),
                    view_only: effective_view_only,
                    allow_file_transfer,
                    require_approval: effective_require_approval,
                    actor_user_id: Some(user.id.clone()),
                    actor_username: Some(user.username.clone()),
                })
            })
            .transpose()?
        });

        shared.ok_or_else(|| {
            StoreError::Forbidden("You do not have access to this device.".to_owned())
        })
    }

    /// Authorizes a Bearer token to connect to `host_address` (by matching owned or shared devices on both IPv4 and port).
    pub async fn authorize_host_address_access(
        &self,
        token: &str,
        host_address: &str,
    ) -> std::result::Result<DeviceAccessGrant, StoreError> {
        let target_addr = extract_socket_addr_v4(host_address).ok_or_else(|| {
            StoreError::BadRequest(
                "Host address must be a valid IPv4 or IPv4:port (non-zero port).".to_owned(),
            )
        })?;
        let user = self.authenticate(token).await?;
        let devices = self.list_devices(token).await?;

        // Prefer owned match over shared match; require exact IPv4 + port equality.
        let matched = devices
            .iter()
            .filter(|d| {
                d.host_address
                    .as_deref()
                    .and_then(extract_socket_addr_v4)
                    .is_some_and(|addr| addr == target_addr)
            })
            .min_by_key(|d| d.access_role != ACCESS_ROLE_OWNER);

        let Some(dev) = matched else {
            return Err(StoreError::Forbidden(format!(
                "User `{}` is not authorized to access host `{host_address}`.",
                user.username
            )));
        };

        self.authorize_device_access(token, &dev.device_id).await
    }

    // --- Device Sharing ---

    pub async fn create_device_share(
        &self,
        token: &str,
        device_id: &str,
        req: CreateDeviceShareRequest,
    ) -> std::result::Result<DeviceShareRecord, StoreError> {
        let (owner, _device) = self.get_owned_device(token, device_id).await?;
        let permission = validate_permission(&req.permission)?;
        let grantee_lower = req.username.trim().to_ascii_lowercase();
        if grantee_lower.is_empty() {
            return Err(StoreError::BadRequest(
                "Target username is required.".to_owned(),
            ));
        }
        let Some(grantee) = self.fetch_user_credentials_by_lower(&grantee_lower).await? else {
            return Err(StoreError::NotFound(format!(
                "User `{}` not found.",
                req.username.trim()
            )));
        };
        if grantee.id == owner.id {
            return Err(StoreError::BadRequest(
                "You cannot share a device with yourself.".to_owned(),
            ));
        }

        let now_ms = unix_now_ms();
        let expires_at_unix_ms = req
            .expires_in_secs
            .filter(|&s| s > 0)
            .map(|secs| now_ms.saturating_add(secs.saturating_mul(1000)));
        let now_i64 = to_db_timestamp(now_ms)?;
        let expires_i64 = expires_at_unix_ms.map(to_db_timestamp).transpose()?;

        with_pool!(self, |pool| {
            sqlx::query(
                "INSERT INTO device_shares (owner_user_id, device_id, grantee_user_id, permission, allow_file_transfer, require_approval, expires_at_unix_ms, created_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                 ON CONFLICT (owner_user_id, device_id, grantee_user_id) DO UPDATE SET
                    permission = EXCLUDED.permission,
                    allow_file_transfer = EXCLUDED.allow_file_transfer,
                    require_approval = EXCLUDED.require_approval,
                    expires_at_unix_ms = EXCLUDED.expires_at_unix_ms,
                    created_at_unix_ms = EXCLUDED.created_at_unix_ms",
            )
            .bind(&owner.id)
            .bind(device_id.trim())
            .bind(&grantee.id)
            .bind(permission)
            .bind(req.allow_file_transfer)
            .bind(req.require_approval)
            .bind(expires_i64)
            .bind(now_i64)
            .execute(pool)
            .await?;
        });

        let _ = self
            .record_audit_log(NewAuditLog {
                user_id: Some(owner.id.clone()),
                owner_user_id: Some(owner.id.clone()),
                actor_username: Some(owner.username),
                device_id: Some(device_id.trim().to_owned()),
                event_type: "device_share_created".to_owned(),
                source_ip: None,
                protocol: Some("http".to_owned()),
                duration_ms: None,
                details: Some(serde_json::json!({
                    "grantee_username": grantee.username,
                    "permission": permission,
                    "allow_file_transfer": req.allow_file_transfer,
                    "require_approval": req.require_approval,
                })),
            })
            .await;

        Ok(DeviceShareRecord {
            device_id: device_id.trim().to_owned(),
            owner_user_id: owner.id,
            grantee_user_id: grantee.id,
            grantee_username: grantee.username,
            grantee_display_name: grantee.display_name,
            permission: permission.to_owned(),
            allow_file_transfer: req.allow_file_transfer,
            require_approval: req.require_approval,
            expires_at_unix_ms,
            created_at_unix_ms: now_ms,
        })
    }

    pub async fn list_device_shares(
        &self,
        token: &str,
        device_id: &str,
    ) -> std::result::Result<Vec<DeviceShareRecord>, StoreError> {
        let (owner, _device) = self.get_owned_device(token, device_id).await?;

        let shares = with_pool!(self, |pool| {
            let rows = sqlx::query(
                "SELECT s.device_id, s.owner_user_id, s.grantee_user_id, u.username AS grantee_username,
                        u.display_name AS grantee_display_name, s.permission, s.allow_file_transfer,
                        s.require_approval, s.expires_at_unix_ms, s.created_at_unix_ms
                 FROM device_shares s
                 JOIN users u ON u.id = s.grantee_user_id
                 WHERE s.owner_user_id = $1 AND s.device_id = $2
                 ORDER BY s.created_at_unix_ms DESC",
            )
            .bind(&owner.id)
            .bind(device_id.trim())
            .fetch_all(pool)
            .await?;

            rows.into_iter()
                .map(|r| -> std::result::Result<DeviceShareRecord, sqlx::Error> {
                    let expires: Option<i64> = r.try_get("expires_at_unix_ms")?;
                    let created: i64 = r.try_get("created_at_unix_ms")?;
                    Ok(DeviceShareRecord {
                        device_id: r.try_get("device_id")?,
                        owner_user_id: r.try_get("owner_user_id")?,
                        grantee_user_id: r.try_get("grantee_user_id")?,
                        grantee_username: r.try_get("grantee_username")?,
                        grantee_display_name: r.try_get("grantee_display_name")?,
                        permission: r.try_get("permission")?,
                        allow_file_transfer: r.try_get("allow_file_transfer")?,
                        require_approval: r.try_get("require_approval")?,
                        expires_at_unix_ms: expires.and_then(|v| u64::try_from(v).ok()),
                        created_at_unix_ms: u64::try_from(created).unwrap_or_default(),
                    })
                })
                .collect::<std::result::Result<Vec<_>, _>>()?
        });

        Ok(shares)
    }

    pub async fn revoke_device_share(
        &self,
        token: &str,
        device_id: &str,
        grantee_user_id: &str,
    ) -> std::result::Result<(), StoreError> {
        let (owner, _device) = self.get_owned_device(token, device_id).await?;
        let grantee_user_id = grantee_user_id.trim();
        if grantee_user_id.is_empty() {
            return Err(StoreError::BadRequest(
                "Grantee user ID is required.".to_owned(),
            ));
        }

        let deleted = with_pool!(self, |pool| {
            sqlx::query(
                "DELETE FROM device_shares
                 WHERE owner_user_id = $1 AND device_id = $2 AND grantee_user_id = $3",
            )
            .bind(&owner.id)
            .bind(device_id.trim())
            .bind(grantee_user_id)
            .execute(pool)
            .await?
            .rows_affected()
        });

        if deleted == 0 {
            return Err(StoreError::NotFound("Device share not found.".to_owned()));
        }

        let _ = self
            .record_audit_log(NewAuditLog {
                user_id: Some(owner.id.clone()),
                owner_user_id: Some(owner.id),
                actor_username: Some(owner.username),
                device_id: Some(device_id.trim().to_owned()),
                event_type: "device_share_revoked".to_owned(),
                source_ip: None,
                protocol: Some("http".to_owned()),
                duration_ms: None,
                details: Some(serde_json::json!({ "grantee_user_id": grantee_user_id })),
            })
            .await;

        Ok(())
    }

    // --- Guest Invites ---

    pub async fn create_guest_invite(
        &self,
        token: &str,
        device_id: &str,
        req: CreateGuestInviteRequest,
    ) -> std::result::Result<GuestInviteRecord, StoreError> {
        let (owner, _device) = self.get_owned_device(token, device_id).await?;
        let permission = validate_permission(&req.permission)?;
        let label = normalize_optional_label(req.label.as_deref(), MAX_LABEL_CHARS)?;
        if req.expires_in_secs == 0 || req.expires_in_secs > 30 * 24 * 60 * 60 {
            return Err(StoreError::BadRequest(
                "Guest invite expiry must be between 1 second and 30 days.".to_owned(),
            ));
        }
        let max_uses_i32 = i32::try_from(req.max_uses)
            .map_err(|_| StoreError::BadRequest("max_uses is too large.".to_owned()))?;

        let now_ms = unix_now_ms();
        let expires_at_unix_ms = now_ms.saturating_add(req.expires_in_secs.saturating_mul(1000));
        let now_i64 = to_db_timestamp(now_ms)?;
        let expires_i64 = to_db_timestamp(expires_at_unix_ms)?;

        let id = random_id("ginv")?;
        let code = random_invite_code(16)?;

        with_pool!(self, |pool| {
            sqlx::query(
                "INSERT INTO guest_invites (id, code, token_hash, device_id, creator_user_id, label, permission, max_uses, uses_count, expires_at_unix_ms, revoked_at_unix_ms, created_at_unix_ms)
                 VALUES ($1, $2, NULL, $3, $4, $5, $6, $7, 0, $8, NULL, $9)",
            )
            .bind(&id)
            .bind(&code)
            .bind(device_id.trim())
            .bind(&owner.id)
            .bind(&label)
            .bind(permission)
            .bind(max_uses_i32)
            .bind(expires_i64)
            .bind(now_i64)
            .execute(pool)
            .await?;
        });

        let _ = self
            .record_audit_log(NewAuditLog {
                user_id: Some(owner.id.clone()),
                owner_user_id: Some(owner.id),
                actor_username: Some(owner.username),
                device_id: Some(device_id.trim().to_owned()),
                event_type: "guest_invite_created".to_owned(),
                source_ip: None,
                protocol: Some("http".to_owned()),
                duration_ms: None,
                details: Some(serde_json::json!({
                    "invite_id": id,
                    "permission": permission,
                    "max_uses": req.max_uses,
                })),
            })
            .await;

        Ok(GuestInviteRecord {
            id,
            code,
            device_id: device_id.trim().to_owned(),
            label,
            permission: permission.to_owned(),
            max_uses: req.max_uses,
            uses_count: 0,
            expires_at_unix_ms,
            revoked_at_unix_ms: None,
            created_at_unix_ms: now_ms,
        })
    }

    pub async fn list_guest_invites(
        &self,
        token: &str,
        device_id: &str,
    ) -> std::result::Result<Vec<GuestInviteRecord>, StoreError> {
        let (owner, _device) = self.get_owned_device(token, device_id).await?;

        let invites = with_pool!(self, |pool| {
            let rows = sqlx::query(
                "SELECT id, code, device_id, label, permission, max_uses, uses_count,
                        expires_at_unix_ms, revoked_at_unix_ms, created_at_unix_ms
                 FROM guest_invites
                 WHERE creator_user_id = $1 AND device_id = $2
                 ORDER BY created_at_unix_ms DESC",
            )
            .bind(&owner.id)
            .bind(device_id.trim())
            .fetch_all(pool)
            .await?;

            rows.into_iter()
                .map(|r| -> std::result::Result<GuestInviteRecord, sqlx::Error> {
                    let max_uses: i32 = r.try_get("max_uses")?;
                    let uses_count: i32 = r.try_get("uses_count")?;
                    let expires: i64 = r.try_get("expires_at_unix_ms")?;
                    let revoked: Option<i64> = r.try_get("revoked_at_unix_ms")?;
                    let created: i64 = r.try_get("created_at_unix_ms")?;
                    Ok(GuestInviteRecord {
                        id: r.try_get("id")?,
                        code: r.try_get("code")?,
                        device_id: r.try_get("device_id")?,
                        label: r.try_get("label")?,
                        permission: r.try_get("permission")?,
                        max_uses: u32::try_from(max_uses).unwrap_or_default(),
                        uses_count: u32::try_from(uses_count).unwrap_or_default(),
                        expires_at_unix_ms: u64::try_from(expires).unwrap_or_default(),
                        revoked_at_unix_ms: revoked.and_then(|v| u64::try_from(v).ok()),
                        created_at_unix_ms: u64::try_from(created).unwrap_or_default(),
                    })
                })
                .collect::<std::result::Result<Vec<_>, _>>()?
        });

        Ok(invites)
    }

    pub async fn revoke_guest_invite(
        &self,
        token: &str,
        device_id: &str,
        invite_id: &str,
    ) -> std::result::Result<(), StoreError> {
        let (owner, _device) = self.get_owned_device(token, device_id).await?;
        let invite_id = invite_id.trim();
        if invite_id.is_empty() {
            return Err(StoreError::BadRequest("Invite ID is required.".to_owned()));
        }
        let now_i64 = to_db_timestamp(unix_now_ms())?;

        let updated = with_pool!(self, |pool| {
            let mut tx = pool.begin().await?;
            let res = sqlx::query(
                "UPDATE guest_invites
                 SET revoked_at_unix_ms = $1
                 WHERE id = $2 AND creator_user_id = $3 AND device_id = $4 AND revoked_at_unix_ms IS NULL",
            )
            .bind(now_i64)
            .bind(invite_id)
            .bind(&owner.id)
            .bind(device_id.trim())
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if res > 0 {
                sqlx::query("DELETE FROM guest_tokens WHERE invite_id = $1")
                    .bind(invite_id)
                    .execute(&mut *tx)
                    .await?;
            }
            tx.commit().await?;
            res
        });

        if updated == 0 {
            return Err(StoreError::NotFound(
                "Guest invite not found or already revoked.".to_owned(),
            ));
        }
        Ok(())
    }

    /// Public safe metadata lookup for a guest invite link (NO pairing codes, NO host addresses).
    pub async fn get_guest_invite_public(
        &self,
        code: &str,
    ) -> std::result::Result<GuestInvitePublicInfo, StoreError> {
        let code = code.trim();
        if code.is_empty() {
            return Err(StoreError::BadRequest(
                "Guest invite code is required.".to_owned(),
            ));
        }
        let now_ms = unix_now_ms();

        let row = with_pool!(self, |pool| {
            sqlx::query(
                "SELECT g.code, g.label, g.permission, g.max_uses, g.uses_count,
                        g.expires_at_unix_ms, g.revoked_at_unix_ms,
                        d.name AS device_name, d.platform, d.sharing, d.last_seen_unix_ms,
                        d.require_approval
                 FROM guest_invites g
                 JOIN devices d ON d.user_id = g.creator_user_id AND d.device_id = g.device_id
                 WHERE g.code = $1",
            )
            .bind(code)
            .fetch_optional(pool)
            .await?
            .map(|r| -> std::result::Result<_, sqlx::Error> {
                let max_uses: i32 = r.try_get("max_uses")?;
                let uses_count: i32 = r.try_get("uses_count")?;
                let expires_i64: i64 = r.try_get("expires_at_unix_ms")?;
                let revoked_i64: Option<i64> = r.try_get("revoked_at_unix_ms")?;
                let last_seen_i64: i64 = r.try_get("last_seen_unix_ms")?;
                Ok((
                    r.try_get::<String, _>("code")?,
                    r.try_get::<Option<String>, _>("label")?,
                    r.try_get::<String, _>("permission")?,
                    u32::try_from(max_uses).unwrap_or_default(),
                    u32::try_from(uses_count).unwrap_or_default(),
                    u64::try_from(expires_i64).unwrap_or_default(),
                    revoked_i64,
                    r.try_get::<String, _>("device_name")?,
                    r.try_get::<String, _>("platform")?,
                    r.try_get::<bool, _>("sharing")?,
                    u64::try_from(last_seen_i64).unwrap_or_default(),
                    r.try_get::<bool, _>("require_approval")?,
                ))
            })
            .transpose()?
        });

        let Some((
            code,
            label,
            permission,
            max_uses,
            uses_count,
            expires_at_unix_ms,
            revoked_i64,
            device_name,
            platform,
            sharing,
            last_seen_unix_ms,
            require_approval,
        )) = row
        else {
            return Err(StoreError::NotFound("Guest invite not found.".to_owned()));
        };

        if revoked_i64.is_some() {
            return Err(StoreError::Forbidden(
                "This guest invite has been revoked.".to_owned(),
            ));
        }
        if expires_at_unix_ms <= now_ms {
            return Err(StoreError::Forbidden(
                "This guest invite has expired.".to_owned(),
            ));
        }
        if max_uses > 0 && uses_count >= max_uses {
            return Err(StoreError::Forbidden(
                "This guest invite has reached its maximum number of uses.".to_owned(),
            ));
        }

        let uses_remaining = if max_uses == 0 {
            None
        } else {
            Some(max_uses.saturating_sub(uses_count))
        };

        Ok(GuestInvitePublicInfo {
            code,
            device_name,
            platform,
            online: is_device_online(now_ms, last_seen_unix_ms),
            sharing,
            permission,
            label,
            require_approval,
            expires_at_unix_ms,
            uses_remaining,
        })
    }

    /// Atomically redeems a guest invite code, enforcing `revoked_at IS NULL`, expiry, and `uses_count < max_uses`.
    pub async fn redeem_guest_invite(
        &self,
        code: &str,
        source_ip: Option<&str>,
    ) -> std::result::Result<GuestRedeemResponse, StoreError> {
        let code = code.trim();
        if code.is_empty() {
            return Err(StoreError::BadRequest(
                "Guest invite code is required.".to_owned(),
            ));
        }
        let now_ms = unix_now_ms();
        let now_i64 = to_db_timestamp(now_ms)?;
        let (raw_guest_token, token_hash) = generate_session_token()?;
        let source_ip = normalize_optional_label(source_ip, 64)?;

        let redeemed = with_pool!(self, |pool| {
            let mut tx = pool.begin().await?;
            let updated = sqlx::query(
                "UPDATE guest_invites
                 SET uses_count = uses_count + 1, token_hash = $1
                 WHERE code = $2
                   AND revoked_at_unix_ms IS NULL
                   AND expires_at_unix_ms > $3
                   AND (max_uses = 0 OR uses_count < max_uses)",
            )
            .bind(&token_hash)
            .bind(code)
            .bind(now_i64)
            .execute(&mut *tx)
            .await?
            .rows_affected();

            if updated == 0 {
                // Distinguish NotFound vs Forbidden (revoked/expired/exhausted).
                let exists: Option<i64> =
                    sqlx::query_scalar("SELECT 1 FROM guest_invites WHERE code = $1")
                        .bind(code)
                        .fetch_optional(&mut *tx)
                        .await?;
                if exists.is_none() {
                    return Err(StoreError::NotFound("Guest invite not found.".to_owned()));
                }
                return Err(StoreError::Forbidden(
                    "Guest invite is revoked, expired, or has no remaining uses.".to_owned(),
                ));
            }

            let row = sqlx::query(
                "SELECT g.id AS invite_id, g.device_id, g.creator_user_id, g.permission,
                        g.expires_at_unix_ms, d.name AS device_name, d.host_address,
                        d.pairing_code, d.view_only AS device_view_only, d.require_approval
                 FROM guest_invites g
                 JOIN devices d ON d.user_id = g.creator_user_id AND d.device_id = g.device_id
                 WHERE g.code = $1",
            )
            .bind(code)
            .fetch_optional(&mut *tx)
            .await?;

            let Some(r) = row else {
                return Err(StoreError::NotFound("Target device not found.".to_owned()));
            };

            let invite_id: String = r.try_get("invite_id")?;
            let device_id: String = r.try_get("device_id")?;
            let owner_user_id: String = r.try_get("creator_user_id")?;
            let permission: String = r.try_get("permission")?;
            let expires_i64: i64 = r.try_get("expires_at_unix_ms")?;
            let expires_at_unix_ms = u64::try_from(expires_i64).unwrap_or_default();
            let device_name: String = r.try_get("device_name")?;
            let host_address: Option<String> = r.try_get("host_address")?;
            let raw_pairing_code: Option<String> = r.try_get("pairing_code")?;
            let device_view_only: bool = r.try_get("device_view_only")?;
            let require_approval: bool = r.try_get("require_approval")?;
            let view_only = device_view_only || permission == PERM_VIEW_ONLY;

            sqlx::query(
                "INSERT INTO guest_tokens (token_hash, invite_id, device_id, owner_user_id, permission, require_approval, expires_at_unix_ms, created_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(&token_hash)
            .bind(&invite_id)
            .bind(&device_id)
            .bind(&owner_user_id)
            .bind(&permission)
            .bind(require_approval)
            .bind(expires_i64)
            .bind(now_i64)
            .execute(&mut *tx)
            .await?;

            tx.commit().await?;

            let exposed_pairing_code = if view_only || require_approval {
                None
            } else {
                raw_pairing_code
            };

            Ok::<_, StoreError>((
                owner_user_id,
                invite_id,
                GuestRedeemResponse {
                    guest_token: raw_guest_token,
                    device_id,
                    device_name,
                    host_address,
                    pairing_code: exposed_pairing_code,
                    permission,
                    view_only,
                    require_approval,
                    expires_at_unix_ms,
                },
            ))
        })?;

        let (owner_user_id, invite_id, response) = redeemed;
        let _ = self
            .record_audit_log(NewAuditLog {
                user_id: None,
                owner_user_id: Some(owner_user_id),
                actor_username: Some("guest".to_owned()),
                device_id: Some(response.device_id.clone()),
                event_type: "guest_redeem".to_owned(),
                source_ip,
                protocol: Some("http".to_owned()),
                duration_ms: None,
                details: Some(serde_json::json!({
                    "invite_id": invite_id,
                    "permission": response.permission,
                })),
            })
            .await;

        Ok(response)
    }

    /// Validates a redeemed `guest_token` against an optional target `device_id` and/or `host_address`.
    pub async fn authorize_guest_token(
        &self,
        guest_token: &str,
        expected_device_id: Option<&str>,
        expected_host_address: Option<&str>,
    ) -> std::result::Result<DeviceAccessGrant, StoreError> {
        let token_hash = hash_token_b64(guest_token)?;
        let now_ms = unix_now_ms();
        let now_i64 = to_db_timestamp(now_ms)?;

        let row = with_pool!(self, |pool| {
            sqlx::query(
                "SELECT t.owner_user_id, t.device_id, t.permission, t.require_approval AS token_require_approval,
                        d.name, d.platform, d.host_address, d.pairing_code, d.sharing,
                        d.view_only AS device_view_only, d.display_label, d.last_seen_unix_ms,
                        d.group_name, d.tags_json, d.mac_address, d.metrics_json,
                        d.require_approval AS device_require_approval,
                        d.iroh_endpoint_id, d.iroh_relay_url, d.iroh_direct_addrs_json
                 FROM guest_tokens t
                 JOIN guest_invites g ON g.id = t.invite_id
                 JOIN devices d ON d.user_id = t.owner_user_id AND d.device_id = t.device_id
                 WHERE t.token_hash = $1
                   AND t.expires_at_unix_ms > $2
                   AND g.revoked_at_unix_ms IS NULL
                   AND g.expires_at_unix_ms > $2",
            )
            .bind(&token_hash)
            .bind(now_i64)
            .fetch_optional(pool)
            .await?
            .map(|r| -> std::result::Result<DeviceAccessGrant, sqlx::Error> {
                let owner_user_id: String = r.try_get("owner_user_id")?;
                let device_id: String = r.try_get("device_id")?;
                let permission: String = r.try_get("permission")?;
                let token_req_app: bool = r.try_get("token_require_approval")?;
                let dev_req_app: bool = r.try_get("device_require_approval")?;
                let dev_view_only: bool = r.try_get("device_view_only")?;
                let effective_view_only = dev_view_only || permission == PERM_VIEW_ONLY;
                let effective_require_approval = token_req_app || dev_req_app;
                let last_seen_i64: i64 = r.try_get("last_seen_unix_ms")?;
                let last_seen_unix_ms = u64::try_from(last_seen_i64).unwrap_or_default();
                let host_pairing_code: Option<String> = r.try_get("pairing_code")?;
                let exposed_pairing_code = if effective_view_only || effective_require_approval {
                    None
                } else {
                    host_pairing_code.clone()
                };
                let tags_json: String = r.try_get("tags_json")?;
                let metrics_json: Option<String> = r.try_get("metrics_json")?;
                let iroh_direct_addrs_json: String = r.try_get("iroh_direct_addrs_json")?;
                let device = DeviceRecord {
                    device_id,
                    name: r.try_get("name")?,
                    platform: r.try_get("platform")?,
                    host_address: r.try_get("host_address")?,
                    pairing_code: exposed_pairing_code,
                    sharing: r.try_get("sharing")?,
                    view_only: effective_view_only,
                    display_label: r.try_get("display_label")?,
                    last_seen_unix_ms,
                    online: is_device_online(now_ms, last_seen_unix_ms),
                    group_name: r.try_get("group_name")?,
                    tags: parse_tags_json(&tags_json),
                    mac_address: r.try_get("mac_address")?,
                    metrics: parse_metrics_json(metrics_json.as_deref()),
                    require_approval: effective_require_approval,
                    access_role: ACCESS_ROLE_GUEST.to_owned(),
                    owner_username: None,
                    allow_file_transfer: false,
                    control_connected: false,
                    iroh_endpoint_id: r.try_get("iroh_endpoint_id")?,
                    iroh_relay_url: r.try_get("iroh_relay_url")?,
                    iroh_direct_addrs: parse_tags_json(&iroh_direct_addrs_json),
                };
                Ok(DeviceAccessGrant {
                    device,
                    owner_user_id,
                    host_pairing_code,
                    access_role: ACCESS_ROLE_GUEST.to_owned(),
                    view_only: effective_view_only,
                    allow_file_transfer: false,
                    require_approval: effective_require_approval,
                    actor_user_id: None,
                    actor_username: Some("guest".to_owned()),
                })
            })
            .transpose()?
        });

        let Some(grant) = row else {
            return Err(StoreError::Unauthorized(
                "Invalid, expired, or revoked guest token.".to_owned(),
            ));
        };

        if let Some(expected_id) = expected_device_id.map(str::trim).filter(|s| !s.is_empty())
            && grant.device.device_id != expected_id
        {
            return Err(StoreError::Forbidden(
                "Guest token is not valid for this device.".to_owned(),
            ));
        }

        if let Some(expected_addr) = expected_host_address
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let expected = extract_socket_addr_v4(expected_addr);
            let actual = grant
                .device
                .host_address
                .as_deref()
                .and_then(extract_socket_addr_v4);
            if expected.is_none() || expected != actual {
                return Err(StoreError::Forbidden(
                    "Guest token does not match the requested host address or port.".to_owned(),
                ));
            }
        }

        Ok(grant)
    }

    // --- Audit Logs ---

    pub async fn record_audit_log(
        &self,
        entry: NewAuditLog,
    ) -> std::result::Result<AuditLogRecord, StoreError> {
        let event_type = entry.event_type.trim().to_owned();
        if event_type.is_empty() || event_type.len() > 64 {
            return Err(StoreError::BadRequest(
                "Audit event_type must be between 1 and 64 characters.".to_owned(),
            ));
        }
        let id = random_id("aud")?;
        let now_ms = unix_now_ms();
        let now_i64 = to_db_timestamp(now_ms)?;
        let duration_i64 = entry.duration_ms.map(to_db_timestamp).transpose()?;
        let details_json = entry
            .details
            .as_ref()
            .map(|v| serde_json::to_string(v).context("Could not serialize audit details."))
            .transpose()?;

        with_pool!(self, |pool| {
            sqlx::query(
                "INSERT INTO audit_logs (id, user_id, owner_user_id, actor_username, device_id, event_type, source_ip, protocol, duration_ms, details_json, created_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
            )
            .bind(&id)
            .bind(&entry.user_id)
            .bind(&entry.owner_user_id)
            .bind(&entry.actor_username)
            .bind(&entry.device_id)
            .bind(&event_type)
            .bind(&entry.source_ip)
            .bind(&entry.protocol)
            .bind(duration_i64)
            .bind(&details_json)
            .bind(now_i64)
            .execute(pool)
            .await?;
        });

        Ok(AuditLogRecord {
            id,
            user_id: entry.user_id,
            actor_username: entry.actor_username,
            device_id: entry.device_id,
            event_type,
            source_ip: entry.source_ip,
            protocol: entry.protocol,
            duration_ms: entry.duration_ms,
            details: entry.details,
            created_at_unix_ms: now_ms,
        })
    }

    pub async fn list_audit_logs(
        &self,
        token: &str,
        device_id_filter: Option<&str>,
        limit: u32,
    ) -> std::result::Result<Vec<AuditLogRecord>, StoreError> {
        let user = self.authenticate(token).await?;
        let clamped_limit = i64::from(limit.clamp(1, MAX_AUDIT_LIMIT));
        let dev_filter = device_id_filter
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let logs = with_pool!(self, |pool| {
            let rows = if user.is_admin() {
                if let Some(dev_id) = &dev_filter {
                    sqlx::query(
                        "SELECT id, user_id, actor_username, device_id, event_type, source_ip,
                                protocol, duration_ms, details_json, created_at_unix_ms
                         FROM audit_logs
                         WHERE device_id = $1
                         ORDER BY created_at_unix_ms DESC
                         LIMIT $2",
                    )
                    .bind(dev_id)
                    .bind(clamped_limit)
                    .fetch_all(pool)
                    .await?
                } else {
                    sqlx::query(
                        "SELECT id, user_id, actor_username, device_id, event_type, source_ip,
                                protocol, duration_ms, details_json, created_at_unix_ms
                         FROM audit_logs
                         ORDER BY created_at_unix_ms DESC
                         LIMIT $1",
                    )
                    .bind(clamped_limit)
                    .fetch_all(pool)
                    .await?
                }
            } else if let Some(dev_id) = &dev_filter {
                sqlx::query(
                    "SELECT a.id, a.user_id, a.actor_username, a.device_id, a.event_type, a.source_ip,
                            a.protocol, a.duration_ms, a.details_json, a.created_at_unix_ms
                     FROM audit_logs a
                     WHERE a.device_id = $1
                       AND (a.user_id = $2 OR a.owner_user_id = $2)
                     ORDER BY a.created_at_unix_ms DESC
                     LIMIT $3",
                )
                .bind(dev_id)
                .bind(&user.id)
                .bind(clamped_limit)
                .fetch_all(pool)
                .await?
            } else {
                sqlx::query(
                    "SELECT a.id, a.user_id, a.actor_username, a.device_id, a.event_type, a.source_ip,
                            a.protocol, a.duration_ms, a.details_json, a.created_at_unix_ms
                     FROM audit_logs a
                     WHERE a.user_id = $1 OR a.owner_user_id = $1
                     ORDER BY a.created_at_unix_ms DESC
                     LIMIT $2",
                )
                .bind(&user.id)
                .bind(clamped_limit)
                .fetch_all(pool)
                .await?
            };

            rows.into_iter()
                .map(|r| -> std::result::Result<AuditLogRecord, sqlx::Error> {
                    let duration: Option<i64> = r.try_get("duration_ms")?;
                    let details_raw: Option<String> = r.try_get("details_json")?;
                    let created: i64 = r.try_get("created_at_unix_ms")?;
                    let details = details_raw
                        .as_deref()
                        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
                    Ok(AuditLogRecord {
                        id: r.try_get("id")?,
                        user_id: r.try_get("user_id")?,
                        actor_username: r.try_get("actor_username")?,
                        device_id: r.try_get("device_id")?,
                        event_type: r.try_get("event_type")?,
                        source_ip: r.try_get("source_ip")?,
                        protocol: r.try_get("protocol")?,
                        duration_ms: duration.and_then(|v| u64::try_from(v).ok()),
                        details,
                        created_at_unix_ms: u64::try_from(created).unwrap_or_default(),
                    })
                })
                .collect::<std::result::Result<Vec<_>, _>>()?
        });

        Ok(logs)
    }

    // --- Internal Helpers ---

    async fn fetch_user_credentials_by_lower(
        &self,
        username_lower: &str,
    ) -> std::result::Result<Option<UserCredentialsRow>, StoreError> {
        let row = with_pool!(self, |pool| {
            sqlx::query(
                "SELECT id, username, display_name, password_salt_b64, password_hash_b64,
                        created_at_unix_ms, role, totp_secret, totp_enabled
                 FROM users WHERE username_lower = $1",
            )
            .bind(username_lower)
            .fetch_optional(pool)
            .await?
            .map(decode_user_credentials_row)
            .transpose()?
        });
        Ok(row)
    }

    async fn fetch_user_credentials_by_id(
        &self,
        user_id: &str,
    ) -> std::result::Result<Option<UserCredentialsRow>, StoreError> {
        let row = with_pool!(self, |pool| {
            sqlx::query(
                "SELECT id, username, display_name, password_salt_b64, password_hash_b64,
                        created_at_unix_ms, role, totp_secret, totp_enabled
                 FROM users WHERE id = $1",
            )
            .bind(user_id)
            .fetch_optional(pool)
            .await?
            .map(decode_user_credentials_row)
            .transpose()?
        });
        Ok(row)
    }

    async fn fetch_owned_device_row(
        &self,
        user_id: &str,
        device_id: &str,
        now_ms: u64,
    ) -> std::result::Result<Option<DeviceRecord>, StoreError> {
        let row = with_pool!(self, |pool| {
            sqlx::query(
                "SELECT device_id, name, platform, host_address, pairing_code, sharing, view_only,
                        display_label, last_seen_unix_ms, group_name, tags_json, mac_address,
                        metrics_json, require_approval, iroh_endpoint_id, iroh_relay_url,
                        iroh_direct_addrs_json
                 FROM devices
                 WHERE user_id = $1 AND device_id = $2",
            )
            .bind(user_id)
            .bind(device_id)
            .fetch_optional(pool)
            .await?
            .map(|r| decode_owned_device_row(&r, now_ms))
            .transpose()?
        });
        Ok(row)
    }

    async fn active_user_id(
        &self,
        token_hash_b64: &str,
        now_i64: i64,
    ) -> std::result::Result<String, StoreError> {
        let user_id = with_pool!(self, |pool| {
            sqlx::query_scalar::<_, String>(
                "SELECT user_id FROM sessions WHERE token_hash_b64 = $1 AND expires_at_unix_ms > $2",
            )
            .bind(token_hash_b64)
            .bind(now_i64)
            .fetch_optional(pool)
            .await?
        });

        user_id
            .ok_or_else(|| StoreError::Unauthorized("Invalid or expired session token.".to_owned()))
    }

    /// Test helper to adjust a stored device's `last_seen_unix_ms` without waiting 45 seconds.
    #[doc(hidden)]
    pub async fn set_device_last_seen_for_test(
        &self,
        username: &str,
        device_id: &str,
        last_seen_unix_ms: u64,
    ) -> Result<()> {
        let username_lower = username.trim().to_ascii_lowercase();
        let last_seen_i64 = i64::try_from(last_seen_unix_ms)
            .context("Timestamp overflows signed 64-bit integer.")?;

        let updated = with_pool!(self, |pool| {
            sqlx::query(
                "UPDATE devices
                 SET last_seen_unix_ms = $1
                 WHERE device_id = $2
                   AND user_id = (SELECT id FROM users WHERE username_lower = $3)",
            )
            .bind(last_seen_i64)
            .bind(device_id)
            .bind(&username_lower)
            .execute(pool)
            .await?
            .rows_affected()
        });

        if updated == 0 {
            anyhow::bail!("User or device not found for test timestamp update.");
        }
        Ok(())
    }
}

fn decode_user_credentials_row<R: Row>(r: R) -> std::result::Result<UserCredentialsRow, sqlx::Error>
where
    for<'a> &'a str: sqlx::ColumnIndex<R>,
    for<'r> String: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
    for<'r> Option<String>: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
    for<'r> i64: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
    for<'r> bool: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
{
    Ok(UserCredentialsRow {
        id: r.try_get("id")?,
        username: r.try_get("username")?,
        display_name: r.try_get("display_name")?,
        password_salt_b64: r.try_get("password_salt_b64")?,
        password_hash_b64: r.try_get("password_hash_b64")?,
        created_at_unix_ms: r.try_get("created_at_unix_ms")?,
        role: r.try_get("role")?,
        totp_secret: r.try_get("totp_secret")?,
        totp_enabled: r.try_get("totp_enabled")?,
    })
}

fn decode_owned_device_row<R: Row>(
    r: &R,
    now_ms: u64,
) -> std::result::Result<DeviceRecord, sqlx::Error>
where
    for<'a> &'a str: sqlx::ColumnIndex<R>,
    for<'r> String: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
    for<'r> Option<String>: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
    for<'r> i64: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
    for<'r> bool: sqlx::Decode<'r, R::Database> + sqlx::Type<R::Database>,
{
    let last_seen_i64: i64 = r.try_get("last_seen_unix_ms")?;
    let last_seen_unix_ms = u64::try_from(last_seen_i64).unwrap_or_default();
    let tags_json: String = r.try_get("tags_json")?;
    let metrics_json: Option<String> = r.try_get("metrics_json")?;
    let iroh_direct_addrs_json: String = r.try_get("iroh_direct_addrs_json")?;
    Ok(DeviceRecord {
        device_id: r.try_get("device_id")?,
        name: r.try_get("name")?,
        platform: r.try_get("platform")?,
        host_address: r.try_get("host_address")?,
        pairing_code: r.try_get("pairing_code")?,
        sharing: r.try_get("sharing")?,
        view_only: r.try_get("view_only")?,
        display_label: r.try_get("display_label")?,
        last_seen_unix_ms,
        online: is_device_online(now_ms, last_seen_unix_ms),
        group_name: r.try_get("group_name")?,
        tags: parse_tags_json(&tags_json),
        mac_address: r.try_get("mac_address")?,
        metrics: parse_metrics_json(metrics_json.as_deref()),
        require_approval: r.try_get("require_approval")?,
        access_role: ACCESS_ROLE_OWNER.to_owned(),
        owner_username: None,
        allow_file_transfer: true,
        control_connected: false,
        iroh_endpoint_id: r.try_get("iroh_endpoint_id")?,
        iroh_relay_url: r.try_get("iroh_relay_url")?,
        iroh_direct_addrs: parse_tags_json(&iroh_direct_addrs_json),
    })
}

fn normalize_iroh_relay_url(raw: Option<&str>) -> std::result::Result<Option<String>, StoreError> {
    let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let trimmed = val.trim_end_matches('/');
    if trimmed.len() > 256 || (!trimmed.starts_with("http://") && !trimmed.starts_with("https://"))
    {
        return Err(StoreError::BadRequest(
            "iroh_relay_url must be an http:// or https:// URL up to 256 characters.".to_owned(),
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

fn serialize_iroh_direct_addrs(addrs: &[String]) -> std::result::Result<String, StoreError> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for addr in addrs {
        let trimmed = addr.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.len() > 64 {
            return Err(StoreError::BadRequest(
                "Each iroh_direct_addrs entry must be at most 64 characters.".to_owned(),
            ));
        }
        if seen.insert(trimmed.to_owned()) {
            out.push(trimmed.to_owned());
        }
        if out.len() > 32 {
            break;
        }
    }
    Ok(serde_json::to_string(&out).context("Could not serialize iroh_direct_addrs.")?)
}

fn parse_tags_json(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

fn parse_metrics_json(raw: Option<&str>) -> Option<DeviceMetrics> {
    raw.and_then(|s| serde_json::from_str::<DeviceMetrics>(s).ok())
}

fn extract_socket_addr_v4(raw: &str) -> Option<SocketAddrV4> {
    let trimmed = raw.trim();
    if let Ok(addr) = trimmed.parse::<SocketAddrV4>() {
        return (addr.port() != 0).then_some(addr);
    }
    trimmed
        .parse::<Ipv4Addr>()
        .ok()
        .map(|ip| SocketAddrV4::new(ip, DEFAULT_PORT))
}

pub fn normalize_mac_address(raw: &str) -> std::result::Result<String, StoreError> {
    let trimmed = raw.trim();
    let sep = if trimmed.contains(':') {
        ':'
    } else if trimmed.contains('-') {
        '-'
    } else {
        return Err(StoreError::BadRequest(
            "MAC address must be formatted like AA:BB:CC:DD:EE:FF.".to_owned(),
        ));
    };
    let parts: Vec<&str> = trimmed.split(sep).collect();
    if parts.len() != 6
        || parts
            .iter()
            .any(|p| p.len() != 2 || u8::from_str_radix(p, 16).is_err())
    {
        return Err(StoreError::BadRequest(
            "MAC address must contain 6 hexadecimal octets (e.g. AA:BB:CC:DD:EE:FF).".to_owned(),
        ));
    }
    Ok(parts
        .into_iter()
        .map(|p| p.to_ascii_uppercase())
        .collect::<Vec<_>>()
        .join(":"))
}

fn normalize_group_name(raw: &str) -> std::result::Result<Option<String>, StoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_GROUP_NAME_CHARS {
        return Err(StoreError::BadRequest(format!(
            "Group name must be at most {MAX_GROUP_NAME_CHARS} characters."
        )));
    }
    Ok(Some(trimmed.to_owned()))
}

fn normalize_tags(tags: &[String]) -> std::result::Result<Vec<String>, StoreError> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for tag in tags {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() > MAX_TAG_CHARS {
            return Err(StoreError::BadRequest(format!(
                "Each tag must be at most {MAX_TAG_CHARS} characters."
            )));
        }
        let lower = trimmed.to_ascii_lowercase();
        if seen.insert(lower) {
            out.push(trimmed.to_owned());
        }
        if out.len() > MAX_TAGS {
            return Err(StoreError::BadRequest(format!(
                "At most {MAX_TAGS} tags are allowed per device."
            )));
        }
    }
    Ok(out)
}

fn serialize_tags(tags: &[String]) -> std::result::Result<String, StoreError> {
    let normalized = normalize_tags(tags)?;
    Ok(serde_json::to_string(&normalized).context("Could not serialize tags.")?)
}

fn validate_permission(raw: &str) -> std::result::Result<&'static str, StoreError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "view_only" => Ok(PERM_VIEW_ONLY),
        "control" => Ok(PERM_CONTROL),
        _ => Err(StoreError::BadRequest(
            "Permission must be `view_only` or `control`.".to_owned(),
        )),
    }
}

fn normalize_optional_label(
    raw: Option<&str>,
    max_chars: usize,
) -> std::result::Result<Option<String>, StoreError> {
    let Some(val) = raw else {
        return Ok(None);
    };
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > max_chars {
        return Err(StoreError::BadRequest(format!(
            "Value exceeds maximum length of {max_chars} characters."
        )));
    }
    Ok(Some(trimmed.to_owned()))
}

fn is_unique_violation(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::Database(db_error) if db_error.is_unique_violation())
}

fn to_db_timestamp(value: u64) -> Result<i64> {
    i64::try_from(value).context("Timestamp exceeds signed 64-bit range.")
}

pub fn is_device_online(now_ms: u64, last_seen_unix_ms: u64) -> bool {
    now_ms.saturating_sub(last_seen_unix_ms) <= ONLINE_WINDOW_MS
}

pub fn sort_devices(devices: &mut [DeviceRecord]) {
    devices.sort_by(|a, b| {
        (
            Reverse(a.online && a.sharing),
            Reverse(a.online),
            a.name.to_ascii_lowercase(),
            &a.name,
            &a.device_id,
        )
            .cmp(&(
                Reverse(b.online && b.sharing),
                Reverse(b.online),
                b.name.to_ascii_lowercase(),
                &b.name,
                &b.device_id,
            ))
    });
}

pub fn validate_username(raw: &str) -> std::result::Result<&str, StoreError> {
    if !(3..=32).contains(&raw.len())
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'@'))
    {
        return Err(StoreError::BadRequest(
            "Username must be 3 to 32 characters using letters, digits, `_`, `-`, `.`, or `@`."
                .to_owned(),
        ));
    }
    Ok(raw)
}

pub fn validate_password(password: &str) -> std::result::Result<(), StoreError> {
    if password.chars().count() < 8 {
        return Err(StoreError::BadRequest(
            "Password must be at least 8 characters.".to_owned(),
        ));
    }
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(StoreError::BadRequest(
            "Password exceeds maximum supported length.".to_owned(),
        ));
    }
    Ok(())
}

fn normalize_display_name(raw: Option<&str>) -> std::result::Result<Option<String>, StoreError> {
    let Some(name) = raw else {
        return Ok(None);
    };
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_DISPLAY_NAME_CHARS {
        return Err(StoreError::BadRequest(format!(
            "Display name must be at most {MAX_DISPLAY_NAME_CHARS} characters."
        )));
    }
    Ok(Some(trimmed.to_owned()))
}

fn hash_password(password: &str) -> Result<(String, String)> {
    let mut salt = [0u8; SALT_BYTES];
    getrandom::fill(&mut salt).map_err(|error| anyhow!("Random salt unavailable: {error}"))?;
    let mut derived = [0u8; HASH_BYTES];
    pbkdf2_hmac::<Sha256>(password.as_bytes(), &salt, PBKDF2_ROUNDS, &mut derived);
    Ok((
        URL_SAFE_NO_PAD.encode(salt),
        URL_SAFE_NO_PAD.encode(derived),
    ))
}

fn verify_password(password: &str, salt_b64: &str, expected_hash_b64: &str) -> Result<bool> {
    if password.len() > MAX_PASSWORD_BYTES {
        return Ok(false);
    }
    let salt = URL_SAFE_NO_PAD
        .decode(salt_b64)
        .context("Stored password salt is corrupt.")?;
    let expected = URL_SAFE_NO_PAD
        .decode(expected_hash_b64)
        .context("Stored password hash is corrupt.")?;
    if expected.len() != HASH_BYTES {
        return Ok(false);
    }
    let mut derived = [0u8; HASH_BYTES];
    pbkdf2_hmac::<Sha256>(password.as_bytes(), &salt, PBKDF2_ROUNDS, &mut derived);
    Ok(bool::from(derived.ct_eq(&expected)))
}

fn generate_session_token() -> Result<(String, String)> {
    let mut raw = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut raw).map_err(|error| anyhow!("Session token RNG unavailable: {error}"))?;
    let token = URL_SAFE_NO_PAD.encode(raw);
    let token_hash_b64 = URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()));
    Ok((token, token_hash_b64))
}

fn hash_token_b64(token: &str) -> std::result::Result<String, StoreError> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err(StoreError::Unauthorized(
            "Missing bearer session token.".to_owned(),
        ));
    }
    Ok(URL_SAFE_NO_PAD.encode(Sha256::digest(trimmed.as_bytes())))
}

fn random_id(prefix: &str) -> Result<String> {
    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes).map_err(|error| anyhow!("Random ID unavailable: {error}"))?;
    Ok(format!("{prefix}_{}", URL_SAFE_NO_PAD.encode(bytes)))
}

fn random_invite_code(num_bytes: usize) -> Result<String> {
    let mut bytes = vec![0u8; num_bytes];
    getrandom::fill(&mut bytes).map_err(|error| anyhow!("Invite code RNG unavailable: {error}"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use remoters_core::account::{
        ACCESS_ROLE_OWNER, ACCESS_ROLE_SHARED, CreateDeviceShareRequest, CreateGuestInviteRequest,
        CreateRegistrationInviteRequest, DeviceHeartbeat, DeviceMetrics, DeviceRecord,
        PERM_CONTROL, PERM_VIEW_ONLY, ROLE_ADMIN, ROLE_MEMBER, UpdateDeviceRequest,
    };
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

    use crate::config::{DatabaseConfig, RegistrationMode};

    use super::{
        AccountStore, PBKDF2_ROUNDS, StoreError, hash_password, is_device_online,
        normalize_mac_address, sort_devices, totp, unix_now_ms, validate_password,
        validate_username, verify_password,
    };

    #[test]
    fn username_password_and_mac_validation() {
        assert!(validate_username("alice_01.dev@local").is_ok());
        assert!(validate_username("ab").is_err());
        assert!(validate_username(&"a".repeat(33)).is_err());
        assert!(validate_username("bad name").is_err());
        assert!(validate_username("bad/name").is_err());

        assert!(validate_password("12345678").is_ok());
        assert!(validate_password("1234567").is_err());

        assert_eq!(
            normalize_mac_address("aa-bb-cc-11-22-33").unwrap(),
            "AA:BB:CC:11:22:33"
        );
        assert!(normalize_mac_address("not-a-mac").is_err());
    }

    #[test]
    fn password_hashing_and_constant_time_verify() {
        assert_eq!(PBKDF2_ROUNDS, 100_000);
        let (salt, hash) = hash_password("correct horse battery staple").unwrap();
        assert!(verify_password("correct horse battery staple", &salt, &hash).unwrap());
        assert!(!verify_password("wrong password", &salt, &hash).unwrap());
    }

    #[test]
    fn online_window_and_device_sorting() {
        assert!(is_device_online(100_000, 55_000));
        assert!(!is_device_online(100_000, 54_999));

        let mut devices = vec![
            DeviceRecord {
                device_id: "d4".into(),
                name: "Zulu-Offline".into(),
                platform: "macOS".into(),
                sharing: true,
                last_seen_unix_ms: 1_000,
                online: false,
                ..Default::default()
            },
            DeviceRecord {
                device_id: "d2".into(),
                name: "Beta-Online-Idle".into(),
                platform: "Windows".into(),
                last_seen_unix_ms: 90_000,
                online: true,
                ..Default::default()
            },
            DeviceRecord {
                device_id: "d3".into(),
                name: "Alpha-Offline".into(),
                platform: "macOS".into(),
                last_seen_unix_ms: 1_000,
                online: false,
                ..Default::default()
            },
            DeviceRecord {
                device_id: "d1".into(),
                name: "Gamma-Sharing".into(),
                platform: "macOS".into(),
                host_address: Some("192.168.1.10:47821".into()),
                pairing_code: Some("abc".into()),
                sharing: true,
                display_label: "Main display".into(),
                last_seen_unix_ms: 95_000,
                online: true,
                ..Default::default()
            },
        ];
        sort_devices(&mut devices);
        let ids: Vec<_> = devices.iter().map(|d| d.device_id.as_str()).collect();
        assert_eq!(ids, vec!["d1", "d2", "d3", "d4"]);
    }

    #[tokio::test]
    async fn migrates_legacy_v1_sqlite_database_without_data_loss() {
        let path = PathBuf::from(format!(
            "{}/remoters-legacy-migration-{}.db",
            std::env::temp_dir().display(),
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);

        // Create legacy pre-upgrade schema directly and seed rows.
        {
            let opts = SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true)
                .foreign_keys(true);
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(opts)
                .await
                .unwrap();

            for ddl in [
                r#"CREATE TABLE users (
                    id TEXT PRIMARY KEY,
                    username TEXT NOT NULL,
                    username_lower TEXT NOT NULL UNIQUE,
                    display_name TEXT,
                    password_salt_b64 TEXT NOT NULL,
                    password_hash_b64 TEXT NOT NULL,
                    created_at_unix_ms BIGINT NOT NULL
                )"#,
                r#"CREATE TABLE sessions (
                    token_hash_b64 TEXT PRIMARY KEY,
                    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                    created_at_unix_ms BIGINT NOT NULL,
                    expires_at_unix_ms BIGINT NOT NULL
                )"#,
                r#"CREATE TABLE devices (
                    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                    device_id TEXT NOT NULL,
                    name TEXT NOT NULL,
                    platform TEXT NOT NULL,
                    host_address TEXT,
                    pairing_code TEXT,
                    sharing BOOLEAN NOT NULL,
                    view_only BOOLEAN NOT NULL,
                    display_label TEXT NOT NULL,
                    last_seen_unix_ms BIGINT NOT NULL,
                    PRIMARY KEY (user_id, device_id)
                )"#,
            ] {
                sqlx::query(ddl).execute(&pool).await.unwrap();
            }

            let (salt, hash) = hash_password("legacy-pass-123").unwrap();
            let now = unix_now_ms() as i64;
            let expires = now + 86_400_000;
            sqlx::query(
                "INSERT INTO users VALUES ('usr_old_1', 'alice', 'alice', 'Alice', $1, $2, $3)",
            )
            .bind(&salt)
            .bind(&hash)
            .bind(now - 5_000)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query("INSERT INTO users VALUES ('usr_old_2', 'bob', 'bob', 'Bob', $1, $2, $3)")
                .bind(&salt)
                .bind(&hash)
                .bind(now)
                .execute(&pool)
                .await
                .unwrap();
            let legacy_token = "legacy_raw_token_value";
            let legacy_hash = super::hash_token_b64(legacy_token).unwrap();
            sqlx::query("INSERT INTO sessions VALUES ($1, 'usr_old_1', $2, $3)")
                .bind(&legacy_hash)
                .bind(now - 1_000)
                .bind(expires)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO devices VALUES ('usr_old_1', 'dev_legacy', 'Mac Mini', 'macOS', '192.168.1.50:47821', '123456', 1, 0, 'Main', $1)",
            )
            .bind(now)
            .execute(&pool)
            .await
            .unwrap();
            pool.close().await;
        }

        // Open through upgraded AccountStore and verify migration + data preservation.
        let store = AccountStore::open(&DatabaseConfig::Sqlite {
            path: path.clone(),
            in_memory: false,
        })
        .await
        .unwrap();

        let alice = store.authenticate("legacy_raw_token_value").await.unwrap();
        assert_eq!(alice.id, "usr_old_1");
        assert_eq!(alice.role, ROLE_ADMIN);
        assert!(!alice.totp_enabled);

        let bob_session = store.login("bob", "legacy-pass-123").await.unwrap();
        assert_eq!(bob_session.user.role, ROLE_MEMBER);

        let sessions = store.list_sessions("legacy_raw_token_value").await.unwrap();
        assert_eq!(sessions.len(), 1);
        assert!(sessions[0].session_id.starts_with("ses_"));
        assert!(sessions[0].current);

        let devices = store.list_devices("legacy_raw_token_value").await.unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].device_id, "dev_legacy");
        assert_eq!(devices[0].access_role, ACCESS_ROLE_OWNER);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn totp_sessions_password_and_registration_modes() {
        let store = AccountStore::open_url(":memory:").await.unwrap();

        // First user becomes admin
        let admin = store
            .register("alice", "password1234", Some("Alice"))
            .await
            .unwrap();
        assert_eq!(admin.user.role, ROLE_ADMIN);

        // Closed registration blocks new users
        let closed_err = store
            .register_with_options(
                "charlie",
                "password1234",
                None,
                RegistrationMode::Closed,
                None,
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(closed_err, StoreError::Forbidden(_)));

        // Invite mode requires valid invite
        let no_inv = store
            .register_with_options(
                "bob",
                "password1234",
                None,
                RegistrationMode::Invite,
                None,
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(no_inv, StoreError::Forbidden(_)));

        let reg_inv = store
            .create_registration_invite(
                &admin.token,
                CreateRegistrationInviteRequest {
                    max_uses: Some(1),
                    expires_in_secs: Some(3600),
                },
            )
            .await
            .unwrap();

        let bob = store
            .register_with_options(
                "bob",
                "password1234",
                None,
                RegistrationMode::Invite,
                Some(&reg_inv.code),
                Some("Bob Mac"),
                Some("127.0.0.1"),
            )
            .await
            .unwrap();
        assert_eq!(bob.user.role, ROLE_MEMBER);

        // Second use of single-use invite fails
        let exhausted = store
            .register_with_options(
                "dave",
                "password1234",
                None,
                RegistrationMode::Invite,
                Some(&reg_inv.code),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(exhausted, StoreError::Forbidden(_)));

        // Member cannot create registration invites
        assert!(matches!(
            store
                .create_registration_invite(&bob.token, CreateRegistrationInviteRequest::default())
                .await
                .unwrap_err(),
            StoreError::Forbidden(_)
        ));

        // 2FA TOTP setup -> enable -> login requires code -> disable
        let setup = store.setup_totp(&admin.token).await.unwrap();
        assert!(
            setup
                .qr_code_data_url
                .as_deref()
                .is_some_and(|u| u.starts_with("data:image/png;base64,"))
        );
        let code = totp::code_at(&setup.secret, unix_now_ms() / 1000).unwrap();
        store.enable_totp(&admin.token, &code).await.unwrap();

        let missing_totp = store.login("alice", "password1234").await.unwrap_err();
        assert!(matches!(missing_totp, StoreError::TotpRequired(_)));

        let bad_totp = store
            .login_with_options("alice", "password1234", Some("000000"), None, None)
            .await
            .unwrap_err();
        assert!(matches!(bad_totp, StoreError::Unauthorized(_)));

        let alice_s2 = store
            .login_with_options(
                "alice",
                "password1234",
                Some(&code),
                Some("iPad"),
                Some("10.0.0.5"),
            )
            .await
            .unwrap();
        assert!(alice_s2.user.totp_enabled);

        // Sessions list & revoke & change_password
        let sessions = store.list_sessions(&alice_s2.token).await.unwrap();
        assert_eq!(sessions.len(), 2);
        assert!(sessions.iter().all(|s| s.session_id.starts_with("ses_")));

        store
            .change_password(&alice_s2.token, "password1234", "new-strong-password")
            .await
            .unwrap();
        // Original session revoked; current session stays valid
        assert!(store.authenticate(&admin.token).await.is_err());
        assert!(store.authenticate(&alice_s2.token).await.is_ok());

        // Disable TOTP with new password
        store
            .disable_totp(&alice_s2.token, Some("new-strong-password"), None)
            .await
            .unwrap();
        assert!(
            !store
                .authenticate(&alice_s2.token)
                .await
                .unwrap()
                .totp_enabled
        );
    }

    #[tokio::test]
    async fn device_shares_authorization_and_atomic_guest_invites() {
        let store = Arc::new(AccountStore::open_url(":memory:").await.unwrap());
        let alice = store.register("alice", "password1234", None).await.unwrap();
        let bob = store.register("bob", "password1234", None).await.unwrap();

        let dev = store
            .heartbeat(
                &alice.token,
                DeviceHeartbeat {
                    device_id: "dev-studio".into(),
                    name: "Studio Mac".into(),
                    platform: "macOS".into(),
                    host_address: Some("192.168.1.50:47821".into()),
                    pairing_code: Some("SECRET-CODE".into()),
                    sharing: true,
                    view_only: false,
                    display_label: "4K".into(),
                    mac_address: Some("aa:bb:cc:dd:ee:ff".into()),
                    metrics: Some(DeviceMetrics {
                        cpu_percent: Some(12.5),
                        memory_mb: Some(512),
                        encoder: Some("VideoToolbox".into()),
                        viewer_count: 1,
                        service_mode: Some("daemon".into()),
                        uptime_secs: Some(3600),
                    }),
                    group_name: Some("Office".into()),
                    tags: Some(vec!["mac".into(), "4k".into()]),
                    require_approval: Some(false),
                    iroh_endpoint_id: Some("node_abc123".into()),
                    iroh_relay_url: Some("https://relay.example.com/".into()),
                    iroh_direct_addrs: Some(vec![
                        "192.168.1.50:47821".into(),
                        "100.64.0.10:47821".into(),
                    ]),
                },
            )
            .await
            .unwrap();
        assert_eq!(dev.mac_address.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
        assert_eq!(dev.iroh_endpoint_id.as_deref(), Some("node_abc123"));
        assert_eq!(
            dev.iroh_relay_url.as_deref(),
            Some("https://relay.example.com")
        );
        assert_eq!(
            dev.iroh_direct_addrs,
            vec!["192.168.1.50:47821", "100.64.0.10:47821"]
        );
        assert_eq!(dev.group_name.as_deref(), Some("Office"));

        // PATCH updates metadata without being wiped by subsequent heartbeat lacking optional fields
        let patched = store
            .update_device(
                &alice.token,
                "dev-studio",
                UpdateDeviceRequest {
                    group_name: Some("Lab".into()),
                    require_approval: Some(false),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(patched.group_name.as_deref(), Some("Lab"));
        let after_hb = store
            .heartbeat(
                &alice.token,
                DeviceHeartbeat {
                    device_id: "dev-studio".into(),
                    name: "Studio Mac".into(),
                    platform: "macOS".into(),
                    host_address: Some("192.168.1.50:47821".into()),
                    pairing_code: Some("SECRET-CODE".into()),
                    sharing: true,
                    view_only: false,
                    display_label: "4K".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(after_hb.group_name.as_deref(), Some("Lab"));
        assert_eq!(after_hb.mac_address.as_deref(), Some("AA:BB:CC:DD:EE:FF"));

        // Before sharing, Bob is rejected
        assert!(matches!(
            store
                .authorize_device_access(&bob.token, "dev-studio")
                .await
                .unwrap_err(),
            StoreError::Forbidden(_)
        ));
        assert!(matches!(
            store
                .get_owned_device(&bob.token, "dev-studio")
                .await
                .unwrap_err(),
            StoreError::NotFound(_)
        ));

        // Share view_only with Bob -> pairing_code stripped from list_devices, but available in server grant
        store
            .create_device_share(
                &alice.token,
                "dev-studio",
                CreateDeviceShareRequest {
                    username: "bob".into(),
                    permission: PERM_VIEW_ONLY.into(),
                    allow_file_transfer: false,
                    require_approval: false,
                    expires_in_secs: Some(3600),
                },
            )
            .await
            .unwrap();

        let bob_devices = store.list_devices(&bob.token).await.unwrap();
        assert_eq!(bob_devices.len(), 1);
        assert_eq!(bob_devices[0].access_role, ACCESS_ROLE_SHARED);
        assert_eq!(bob_devices[0].owner_username.as_deref(), Some("alice"));
        assert!(bob_devices[0].view_only);
        assert!(bob_devices[0].pairing_code.is_none());

        let grant = store
            .authorize_host_address_access(&bob.token, "192.168.1.50:47821")
            .await
            .unwrap();
        assert!(grant.view_only);
        assert_eq!(grant.host_pairing_code.as_deref(), Some("SECRET-CODE"));

        // Different port on the same IP must be rejected
        assert!(matches!(
            store
                .authorize_host_address_access(&bob.token, "192.168.1.50:9999")
                .await
                .unwrap_err(),
            StoreError::Forbidden(_)
        ));

        // Upgrade share to control -> pairing_code exposed
        store
            .create_device_share(
                &alice.token,
                "dev-studio",
                CreateDeviceShareRequest {
                    username: "bob".into(),
                    permission: PERM_CONTROL.into(),
                    allow_file_transfer: true,
                    require_approval: false,
                    expires_in_secs: Some(1),
                },
            )
            .await
            .unwrap();
        let bob_devices = store.list_devices(&bob.token).await.unwrap();
        assert!(!bob_devices[0].view_only);
        assert_eq!(bob_devices[0].pairing_code.as_deref(), Some("SECRET-CODE"));

        // Share expiry hides device
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert!(store.list_devices(&bob.token).await.unwrap().is_empty());

        // Atomic guest invite redemption under concurrency (max_uses = 2 across 8 tasks)
        let ginv = store
            .create_guest_invite(
                &alice.token,
                "dev-studio",
                CreateGuestInviteRequest {
                    label: Some("Support".into()),
                    permission: PERM_VIEW_ONLY.into(),
                    max_uses: 2,
                    expires_in_secs: 3600,
                },
            )
            .await
            .unwrap();

        let pub_info = store.get_guest_invite_public(&ginv.code).await.unwrap();
        assert_eq!(pub_info.device_name, "Studio Mac");
        assert_eq!(pub_info.uses_remaining, Some(2));

        let mut handles = Vec::new();
        for _ in 0..8 {
            let s = store.clone();
            let c = ginv.code.clone();
            handles.push(tokio::spawn(async move {
                s.redeem_guest_invite(&c, Some("203.0.113.9")).await
            }));
        }
        let mut successes = Vec::new();
        for h in handles {
            if let Ok(Ok(res)) = h.await {
                successes.push(res);
            }
        }
        assert_eq!(successes.len(), 2);
        for res in &successes {
            assert!(res.view_only);
            assert!(res.pairing_code.is_none());
            let g = store
                .authorize_guest_token(
                    &res.guest_token,
                    Some("dev-studio"),
                    Some("192.168.1.50:47821"),
                )
                .await
                .unwrap();
            assert!(g.view_only);
            assert_eq!(g.host_pairing_code.as_deref(), Some("SECRET-CODE"));

            // Different port on the same IP must be rejected for guest tokens too
            assert!(matches!(
                store
                    .authorize_guest_token(
                        &res.guest_token,
                        Some("dev-studio"),
                        Some("192.168.1.50:9999"),
                    )
                    .await
                    .unwrap_err(),
                StoreError::Forbidden(_)
            ));
        }

        // Revoking guest invite immediately invalidates redeemed guest tokens
        store
            .revoke_guest_invite(&alice.token, "dev-studio", &ginv.id)
            .await
            .unwrap();
        assert!(
            store
                .authorize_guest_token(&successes[0].guest_token, Some("dev-studio"), None)
                .await
                .is_err()
        );

        // Audit logs recorded and strictly scoped: even if Bob registers a colliding `device_id`,
        // Bob must NOT see Alice's device audit events (guest_redeem, device_share_created, etc.).
        store
            .heartbeat(
                &bob.token,
                DeviceHeartbeat {
                    device_id: "dev-studio".into(),
                    name: "Bob Spoofed".into(),
                    platform: "Linux".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let admin_logs = store.list_audit_logs(&alice.token, None, 50).await.unwrap();
        assert!(admin_logs.iter().any(|l| l.event_type == "guest_redeem"));
        let bob_logs = store.list_audit_logs(&bob.token, None, 50).await.unwrap();
        assert!(
            bob_logs
                .iter()
                .all(|l| l.user_id.as_deref() == Some(bob.user.id.as_str()))
        );
        assert!(!bob_logs.iter().any(|l| l.event_type == "guest_redeem"));
        let bob_dev_logs = store
            .list_audit_logs(&bob.token, Some("dev-studio"), 50)
            .await
            .unwrap();
        assert!(bob_dev_logs.is_empty());
    }
}
