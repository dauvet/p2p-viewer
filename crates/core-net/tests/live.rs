mod support;
use anyhow::Result;
use core_net::{
    accept, connect_on, host,
    live::{self, Host, Sender},
};
use protocol::ControlMessage;
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paired_live_recovers_gaps_and_counts_tail_loss() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(12), run()).await?
}
async fn run() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (ep, hash) = host(root.path(), 0)?;
    let addr = ([127, 0, 0, 1], ep.local_addr()?.port()).into();
    let client = support::client(&ep, true)?;
    let (tx, rx) = std::sync::mpsc::channel();
    let server = tokio::spawn(async move {
        let c = ep.accept().await.unwrap().await?;
        let s = std::sync::Arc::new(accept(c, |pin| tx.send(pin).unwrap()).await?);
        let mut ch = Host::accept(&s, 1, true).await?;
        let echo = s.clone();
        let task = tokio::spawn(async move {
            while let Ok(e) = echo.recv_input().await {
                if echo.send_input(&e).await.is_err() {
                    break;
                }
            }
        });
        for hevc in [false, true] {
            ch.start(hevc).await?;
            let base = if hevc { 1 << 31 } else { 0 };
            let flags = if hevc { 2 } else { 0 };
            // Absent ID 1 forces a refresh. ID 4 never arrives before the drain ends.
            s.send_video(&[0, 0, 1, 5], base, flags | 1).await?;
            s.send_video(&[0, 0, 1, 1], base + 2, flags).await?;
            assert!(matches!(
                s.recv_control().await?,
                ControlMessage::RequestIDR
            ));
            s.send_video(&[0, 0, 1, 5], base + 3, flags | 1).await?;
            ch.finish(&Sender {
                width: 2560,
                height: 1440,
                target_fps: 60,
                elapsed: 1.,
                encoded: 5,
                bytes: 20,
                queued: 4,
                drops: 1,
                keys: 2,
                cpu_pct: Some(1.),
                encode_p95_ms: 2.,
                pointer_only: 0,
                merged: 0,
                timeouts: 0,
                late: 0,
                skipped: 0,
                over_budget: 0,
                final_mbps: 25,
            })
            .await?;
        }
        ch.complete().await?;
        task.abort();
        Ok::<_, anyhow::Error>(())
    });
    let (_ep, client) = connect_on(client, addr, root.path(), |fp, _| {
        assert_eq!(fp, hash);
        Ok(rx.recv_timeout(Duration::from_secs(2))?)
    })
    .await?;
    live::run(&client, root.path()).await?;
    server.await??;
    let dir = std::fs::read_dir(root.path())?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().starts_with("live-"))
        .unwrap()
        .path();
    let data: Vec<serde_json::Value> =
        serde_json::from_slice(&std::fs::read(dir.join("live.json"))?)?;
    assert_eq!(data.len(), 2);
    for (r, name) in data.iter().zip(["h264", "hevc"]) {
        assert_eq!(r["codec"], name);
        assert_eq!(r["complete_pct"], 60.);
        assert_eq!(r["missing_datagrams"], 1);
        assert_eq!(r["idr_requests"], 1);
        assert_eq!(r["recovery_ms"].as_array().unwrap().len(), 1);
        assert!(r["input_p95_ms"].is_number());
        assert_eq!(r["meets_targets"], false);
        assert_eq!(
            std::fs::read_to_string(dir.join(format!("{name}-frames.csv")))?
                .lines()
                .count(),
            4
        );
    }
    Ok(())
}
