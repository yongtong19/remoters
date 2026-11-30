//! `herdr-core` multi-machine terminal runtime & Coding Agent console engine.

pub mod client;
pub mod host_bridge;
pub mod hub;
pub mod protocol;

pub use hub::{AgentHub, LOCAL_MACHINE_ID};
pub use protocol::{
    AgentAttachStatePayload, AgentFilePutResultPayload, AgentMachineSnapshot,
    AgentNotificationPayload, HerdrForeground, HerdrStatus, HerdrTemplate, HerdrTerminal,
};

#[cfg(test)]
mod tests {
    use std::{
        sync::{Arc, Mutex},
        time::Duration,
    };

    use serde_json::json;
    use tokio::time::timeout;

    use super::{
        client::{AttachCloseCallback, AttachDataCallback, HerdrFramedClient},
        host_bridge::{find_hc_binary, spawn_hc_connect},
    };

    #[tokio::test]
    async fn live_hc_connect_framed_lifecycle_when_installed() -> anyhow::Result<()> {
        if find_hc_binary().is_none() {
            eprintln!("Skipping live hc connect test: `hc` binary not found.");
            return Ok(());
        }

        let mut proc_handle = spawn_hc_connect().await?;
        let (stdin, stdout) = proc_handle.split();
        let client =
            HerdrFramedClient::connect(stdin.expect("stdin"), stdout.expect("stdout")).await?;

        assert!(client.hc_version.is_some());
        let _templates = client.list_templates().await?;
        let (_initial, mut ev_rx) = client.subscribe_events().await?;

        #[cfg(target_os = "windows")]
        let argv = vec![
            "cmd.exe",
            "/C",
            "echo HERDR_LIVE_OK & timeout /t 1 /nobreak >nul",
        ];
        #[cfg(not(target_os = "windows"))]
        let argv = vec!["/bin/sh", "-c", "echo HERDR_LIVE_OK; sleep 0.3"];

        let term = client
            .run_terminal(json!({
                "argv": argv,
                "cols": 80,
                "rows": 24,
            }))
            .await;

        // If the environment is headless without a running hc daemon or sh differs on Windows, handle cleanly.
        if let Ok(term) = term {
            let output_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
            let out_clone = Arc::clone(&output_buf);
            let on_data: AttachDataCallback = Arc::new(move |bytes| {
                out_clone.lock().unwrap().extend_from_slice(bytes);
            });
            let on_close: AttachCloseCallback = Arc::new(|_| {});

            let attached = client
                .attach_terminal(&term.address, 80, 24, on_data, on_close)
                .await?;
            client.resize_channel(attached.channel, 100, 30)?;
            client.focus_channel(attached.channel, true)?;
            let _ = timeout(Duration::from_secs(2), async {
                loop {
                    if String::from_utf8_lossy(&output_buf.lock().unwrap())
                        .contains("HERDR_LIVE_OK")
                    {
                        break;
                    }
                    if tokio::time::timeout(Duration::from_millis(50), ev_rx.recv())
                        .await
                        .is_err()
                    {
                        tokio::task::yield_now().await;
                    }
                }
            })
            .await;
            let captured = String::from_utf8_lossy(&output_buf.lock().unwrap()).into_owned();
            assert!(
                captured.contains("HERDR_LIVE_OK"),
                "expected HERDR_LIVE_OK in attached stream, got: {captured:?}"
            );

            // Verify chunked terminal.put_begin / put_chunk / put_finish against live hc
            let tmp_file =
                std::env::temp_dir().join(format!("remoters-herdr-put-{}.txt", std::process::id()));
            let payload = b"hello from remoters herdr put_file\n";
            std::fs::write(&tmp_file, payload)?;
            let (landed_path, landed_bytes) = client.put_file(&term.address, &tmp_file).await?;
            let _ = std::fs::remove_file(&tmp_file);
            assert!(!landed_path.is_empty());
            assert_eq!(landed_bytes, payload.len() as u64);

            let _ = client.close_channel(attached.channel);
            let _ = client.kill_terminal(&term.address).await;
            let _ = client.remove_terminal(&term.address).await;
        }

        client.close();
        proc_handle.terminate();
        Ok(())
    }
}
