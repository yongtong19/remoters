use anyhow::Result;
use remoters_server::{AccountServer, ServerConfig};

#[tokio::main]
async fn main() -> Result<()> {
    let Some(config) = ServerConfig::from_env_and_args(std::env::args())? else {
        println!(
            "remoters-server {}\n\nUSAGE:\n  remoters-server [OPTIONS]\n\nOPTIONS:\n  --bind <addr>                     HTTP listen socket (default: {})\n  --db <path-or-url>                SQLite file/`:memory:` or PostgreSQL URL (aliases: --database-url, --data)\n  --registration-mode <mode>        Account sign-up policy: open | invite | closed (default: open)\n  --relay-bind <addr|disabled>      Optional UDP NAT/relay listen socket (e.g. 0.0.0.0:{})\n  --public-host <host>              Public hostname or IP advertised for UDP relay\n  --relay-secret <secret>           HMAC signing secret for relay tickets (random if omitted)\n  --allow-anonymous-webrtc-proxy    Allow unauthenticated /api/v1/webrtc/offer (default: false)\n\nENV:\n  REMOTERS_SERVER_BIND                 Default: {}\n  REMOTERS_DATABASE_URL                Default: {} (also checks DATABASE_URL, REMOTERS_SERVER_DATA)\n  REMOTERS_REGISTRATION_MODE           open | invite | closed\n  REMOTERS_RELAY_BIND                  Optional UDP relay bind socket\n  REMOTERS_PUBLIC_HOST                 Optional public relay hostname/IP\n  REMOTERS_RELAY_SECRET                Optional relay HMAC secret\n  REMOTERS_ALLOW_ANONYMOUS_WEBRTC_PROXY true | false",
            env!("CARGO_PKG_VERSION"),
            remoters_server::DEFAULT_BIND,
            remoters_server::DEFAULT_RELAY_PORT,
            remoters_server::DEFAULT_BIND,
            remoters_server::DEFAULT_DATABASE_URL,
        );
        return Ok(());
    };

    let db_display = config.database.redacted_display();
    let reg_mode = config.registration_mode.as_str().to_owned();
    let server = AccountServer::bind(config).await?;
    if let Some(relay_addr) = server.relay_addr() {
        println!(
            "remoters-server listening on http://{} (udp-relay: {}, db: {}, backend: {}, registration: {})",
            server.local_addr(),
            relay_addr,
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
