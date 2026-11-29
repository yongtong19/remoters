use anyhow::Result;
use remoters_server::{AccountServer, ServerConfig};

#[tokio::main]
async fn main() -> Result<()> {
    let Some(config) = ServerConfig::from_env_and_args(std::env::args())? else {
        println!(
            "remoters-server {}\n\nUSAGE:\n  remoters-server [OPTIONS]\n\nOPTIONS:\n  --bind <addr>                     HTTP listen socket (default: {})\n  --db <path-or-url>                SQLite file/`:memory:` or PostgreSQL URL (aliases: --database-url, --data)\n  --registration-mode <mode>        Account sign-up policy: open | invite | closed (default: open)\n  --relay-bind <addr|disabled>      Optional embedded iroh-relay listen socket (e.g. 0.0.0.0:{})\n  --iroh-relay-url <url>            Optional external/custom iroh-relay URL (http:// or https://)\n  --public-host <host>              Public hostname or URL advertised for embedded iroh-relay\n  --relay-secret <secret>           Optional relay secret\n  --allow-anonymous-webrtc-proxy    Allow unauthenticated /api/v1/webrtc/offer (default: false)\n  --cf-turn-token-id <id>           Cloudflare Realtime TURN token ID\n  --cf-turn-api-token <token>       Cloudflare Realtime TURN API token\n  --ice-stun-urls <urls|disabled>   Comma-separated STUN URLs (default: {})\n  --ice-turn-url <urls>             Comma-separated TURN URL(s) (coturn HMAC or static fallback)\n  --ice-turn-secret <secret>        Shared coturn `static-auth-secret` for ephemeral HMAC-SHA1 TURN credentials\n  --ice-turn-ttl-secs <secs>        Ephemeral TURN credential TTL in seconds (default: {}, clamped 60..=86400)\n  --ice-turn-username <user>        Optional static TURN username\n  --ice-turn-credential <pass>      Optional static TURN credential\n\nENV:\n  REMOTERS_SERVER_BIND                 Default: {}\n  REMOTERS_DATABASE_URL                Default: {} (also checks DATABASE_URL, REMOTERS_SERVER_DATA)\n  REMOTERS_REGISTRATION_MODE           open | invite | closed\n  REMOTERS_RELAY_BIND                  Optional embedded iroh-relay bind socket\n  REMOTERS_IROH_RELAY_URL              Optional external iroh-relay URL\n  REMOTERS_PUBLIC_HOST                 Optional public relay hostname/URL\n  REMOTERS_RELAY_SECRET                Optional relay secret\n  REMOTERS_ALLOW_ANONYMOUS_WEBRTC_PROXY true | false\n  REMOTERS_CF_TURN_TOKEN_ID            Cloudflare Realtime TURN token ID\n  REMOTERS_CF_TURN_API_TOKEN           Cloudflare Realtime TURN API token\n  REMOTERS_ICE_STUN_URLS               Comma-separated STUN URLs (default: {})\n  REMOTERS_ICE_TURN_URL                Comma-separated TURN URL(s) (coturn HMAC or static fallback)\n  REMOTERS_ICE_TURN_SECRET             Shared coturn `static-auth-secret` for ephemeral HMAC-SHA1 TURN credentials\n  REMOTERS_ICE_TURN_TTL_SECS           Ephemeral TURN credential TTL seconds (default: {}, clamped 60..=86400)\n  REMOTERS_ICE_TURN_USERNAME           Optional static TURN username\n  REMOTERS_ICE_TURN_CREDENTIAL         Optional static TURN credential",
            env!("CARGO_PKG_VERSION"),
            remoters_server::DEFAULT_BIND,
            remoters_server::DEFAULT_RELAY_PORT,
            remoters_server::DEFAULT_ICE_STUN_URL,
            remoters_server::DEFAULT_ICE_TURN_TTL_SECS,
            remoters_server::DEFAULT_BIND,
            remoters_server::DEFAULT_DATABASE_URL,
            remoters_server::DEFAULT_ICE_STUN_URL,
            remoters_server::DEFAULT_ICE_TURN_TTL_SECS,
        );
        return Ok(());
    };

    let db_display = config.database.redacted_display();
    let reg_mode = config.registration_mode.as_str().to_owned();
    let server = AccountServer::bind(config).await?;
    if let Some(relay_url) = server.relay_url() {
        println!(
            "remoters-server listening on http://{} (iroh-relay: {}, db: {}, backend: {}, registration: {})",
            server.local_addr(),
            relay_url,
            db_display,
            server.store().backend_name(),
            reg_mode,
        );
    } else {
        println!(
            "remoters-server listening on http://{} (db: {}, backend: {}, registration: {})",
            server.local_addr(),
            db_display,
            server.store().backend_name(),
            reg_mode,
        );
    }

    wait_for_shutdown_signal().await;
    server.shutdown().await;
    Ok(())
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut term) = sigterm {
                    term.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
