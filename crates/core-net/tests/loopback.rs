use anyhow::Result;
use core_net::{accept, benchmark, connect_on, host, stress, video};
use protocol::InputEvent;
use std::{net::SocketAddr, time::Duration};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authenticated_loopback() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(20), run(true)).await?
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires OS UDP loopback"]
async fn udp_loopback() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(20), run(false)).await?
}
mod support;
async fn run(simulated: bool) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (server, hash, diagnostic) = benchmark::host(dir.path(), 0)?;
    let diagnostic = std::sync::Arc::new(diagnostic);
    let addr = SocketAddr::from(([127, 0, 0, 1], server.local_addr()?.port()));
    for attempt in 0..4 {
        let (tx, rx) = std::sync::mpsc::channel();
        let ep = server.clone();
        let task = tokio::spawn(async move {
            let c = ep.accept().await.unwrap().await?;
            if attempt == 3 {
                core_net::accept_test_peer(c, std::net::Ipv4Addr::LOCALHOST, |pin| {
                    tx.send(pin).unwrap()
                })
                .await
            } else {
                accept(c, |pin| tx.send(pin).unwrap()).await
            }
        });
        let result = connect_on(
            support::client(&server, simulated)?,
            addr,
            dir.path(),
            |fp, first| {
                assert_eq!(fp, hash);
                assert_eq!(first, attempt < 2);
                let mut pin = rx.recv_timeout(Duration::from_secs(2))?;
                if attempt == 3 {
                    assert_eq!(pin, *b"000001");
                }
                if attempt == 0 {
                    pin[0] = if pin[0] == b'0' { b'1' } else { b'0' }
                }
                Ok(pin)
            },
        )
        .await;
        let remote = task.await?;
        if attempt == 0 {
            assert!(result.is_err() && remote.is_err());
            assert!(!dir.path().join("peer.sha256").exists());
            continue;
        }
        let (ep, client) = result?;
        let host = remote?;
        if attempt == 3 {
            let mut state = video::Depacketizer::default();
            for id in [1, 3] {
                host.send_video(&[1; 3000], id, 1).await?;
                assert_eq!(client.recv_viewer_video(&mut state).await?.id, id);
            }
            assert!(
                tokio::time::timeout(Duration::from_millis(100), host.recv_control())
                    .await
                    .is_err()
            );
            host.send_video(&[1; 3000], 5, 0).await?;
            assert_eq!(client.recv_viewer_video(&mut state).await?.id, 5);
            assert!(host.recv_control().await? == protocol::ControlMessage::RequestIDR);
            host.close();
            let error = client
                .recv_video(&mut video::Depacketizer::default())
                .await
                .unwrap_err();
            assert!(core_net::is_stream_end(&error));
            assert!(!core_net::is_stream_end(&anyhow::anyhow!(
                "closed by peer: done (code 0)"
            )));
            continue;
        }
        if attempt == 1 {
            use core_net::desktop::Action::*;
            exercise_cursor(&host, &client).await?;
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let (status, updates) = tokio::sync::watch::channel(0);
            let sender = async {
                client.wait_for_control().await?;
                client.wait_for_relative().await?;
                let (publish, mut feedback) = tokio::sync::mpsc::unbounded_channel();
                let check = async {
                    assert_eq!(feedback.recv().await, Some(0));
                    for flags in [1, 5, 34, 16, 0] {
                        status.send_replace(flags);
                        assert_eq!(feedback.recv().await, Some(flags));
                    }
                };
                tokio::select! {
                    _=check=>{},
                    result=client.read_input_status(|mask|publish.send(mask).unwrap())=>panic!("unexpected status end {result:?}")
                }
                // Dropping the optional feedback stream must not stop input.
                client.desktop_send(1, Heartbeat).await?;
                client.desktop_send(2, Button(1, true, 30, 40)).await?;
                assert_eq!(rx.recv().await, Some(Button(1, true, 30, 40)));
                client.desktop_send(4, Move(90, 60)).await?;
                assert_eq!(rx.recv().await, Some(Move(90, 60)));
                client.desktop_send(3, Move(1, 1)).await?;
                client
                    .desktop_send(
                        5,
                        Event(InputEvent::Key {
                            scan_code: 0xe04b,
                            down: true,
                        }),
                    )
                    .await?;
                client.desktop_send(6, Release).await?;
                assert_eq!(
                    rx.recv().await,
                    Some(Event(InputEvent::Key {
                        scan_code: 0xe04b,
                        down: true
                    }))
                );
                assert_eq!(rx.recv().await, Some(Release));
                client.desktop_send(7, RelativeLease(0, 0)).await?;
                client
                    .desktop_send(8, RelativeButton(1, true, 0, 0))
                    .await?;
                assert_eq!(
                    rx.recv().await,
                    Some(Event(InputEvent::MouseButton {
                        button: 1,
                        down: true
                    }))
                );
                client.desktop_send(10, Relative(5, 65533)).await?;
                assert_eq!(rx.recv().await, Some(Delta(5, -3)));
                client.desktop_send(9, Relative(2, 1)).await?;
                client
                    .desktop_send(12, RelativeButton(1, false, 3, 1))
                    .await?;
                assert_eq!(rx.recv().await, Some(Delta(-2, 4)));
                assert_eq!(
                    rx.recv().await,
                    Some(Event(InputEvent::MouseButton {
                        button: 1,
                        down: false
                    }))
                );
                client
                    .desktop_send(
                        13,
                        Event(InputEvent::Key {
                            scan_code: 42,
                            down: true,
                        }),
                    )
                    .await?;
                assert_eq!(
                    rx.recv().await,
                    Some(Event(InputEvent::Key {
                        scan_code: 42,
                        down: true
                    }))
                );
                Ok::<(), anyhow::Error>(())
            };
            let mut leases = Vec::new();
            let (sent, received) = tokio::join!(
                sender,
                host.desktop_host_with_status(
                    updates,
                    |event| {
                        tx.send(event)?;
                        Ok(())
                    },
                    |relative| leases.push(relative)
                )
            );
            sent?;
            assert_eq!(leases, [false, true]);
            assert_eq!(received.unwrap_err().to_string(), "control lease expired");
        }
        let key = InputEvent::Key {
            scan_code: 42,
            down: false,
        };
        client.send_input(&key).await?;
        assert_eq!(host.recv_input().await?, key);
        let data = vec![9; 3000];
        let mut state = video::Depacketizer::default();
        for id in [1, 3] {
            host.send_video(&data, id, 1).await?;
            assert_eq!(client.recv_video(&mut state).await?.chunks.concat(), data);
        }
        assert!(host.recv_control().await? == protocol::ControlMessage::RequestIDR);
        assert!(client
            .ping(6, 64, Duration::from_millis(30))
            .await?
            .is_none());
        let responder = diagnostic.clone();
        let echo = tokio::spawn(async move { responder.serve(&host).await });
        let rtt = client
            .ping(7, client.limit(), Duration::from_secs(1))
            .await?;
        assert!(rtt.is_some());
        if !simulated {
            println!("UDP loopback RTT {rtt:?}");
        }
        if attempt == 1 {
            let result = stress::run(&client, stress::Case::new(1, 10, 30, 1)?).await?;
            assert_eq!(result.target_frames, 30);
            assert!(result.receiver.complete_frames > 0);
            assert_eq!(result.receiver.invalid_chunks, 0);
            assert!(result.receiver.complete_frames <= result.sender.queued_frames);
            assert!(result.input_ms.iter().any(Option::is_some));
        }
        if attempt == 2 {
            use stress::optimize::{Link, Pacing, Trial};
            let (link, route) = tokio::join!(Link::open(&client, &ep), async {
                let incoming = server.accept().await.unwrap();
                diagnostic.route_input(incoming)
            });
            assert!(route.is_none());
            let link = link?;
            for (id, dual) in [(1, false), (2, true)] {
                let trial = Trial {
                    case: stress::Case::new(id, 10, 60, 1)?,
                    pacing: Pacing::Group8,
                    dual,
                    mouse_hz: 125,
                };
                let result = link.measure(trial).await?;
                assert_eq!(result.mouse.len(), 125);
                assert_eq!(result.keyboard.len(), 50);
                assert!(result.mouse.iter().any(|e| e.status == "ok"));
                assert!(result.keyboard.iter().any(|e| e.status == "ok"));
                assert!(result.receiver.complete_frames > 0);
            }
        }
        let mut suite = benchmark::Client::start(&client).await?;
        for size in [54, 64, 512, 1100] {
            assert!(suite.probe(benchmark::Mode::Quic, size).await?.is_some());
            if !simulated {
                assert!(suite.probe(benchmark::Mode::Udp, size).await?.is_some());
            }
        }
        client.close();
        echo.await??;
        ep.wait_idle().await;
    }
    let (_, same) = host(dir.path(), 0)?;
    assert_eq!(hash, same);
    let other = tempfile::tempdir()?;
    let (changed, _) = host(other.path(), 0)?;
    let target = SocketAddr::from(([127, 0, 0, 1], changed.local_addr()?.port()));
    let ep = support::client(&changed, simulated)?;
    let worker = tokio::spawn(async move {
        let _ = changed.accept().await.unwrap().await;
    });
    let result = connect_on(ep, target, dir.path(), |_, _| {
        panic!("changed certificate must fail before PIN")
    })
    .await;
    assert!(result.is_err());
    worker.await?;
    Ok(())
}

async fn exercise_cursor(host: &core_net::Session, client: &core_net::Session) -> Result<()> {
    use core_net::cursor::{Cursor, Shape};
    use std::sync::Arc;
    let (out, updates) = tokio::sync::watch::channel(Cursor::default());
    let (publish, mut incoming) = tokio::sync::mpsc::unbounded_channel();
    let check = async {
        assert!(incoming
            .recv()
            .await
            .unwrap_or_else(Cursor::default)
            .shape
            .is_none());
        let mut pos = Cursor {
            x: -4,
            y: 42,
            screen: [2560, 1440],
            shape: Some(Arc::new(Shape {
                width: 64,
                height: 64,
                masked: false,
                bgra: vec![77; 64 * 64 * 4],
            })),
        };
        out.send_replace(pos.clone());
        let first = incoming.recv().await.unwrap();
        assert_eq!(first.x, -4);
        let image = first.shape.unwrap();
        assert_eq!(image.bgra.len(), 64 * 64 * 4);
        out.send_replace(Cursor::default());
        assert!(incoming.recv().await.unwrap().shape.is_none());
        pos.y = 100;
        out.send_replace(pos.clone());
        let moved = incoming.recv().await.unwrap();
        assert_eq!(moved.y, 100);
        assert!(Arc::ptr_eq(&image, moved.shape.as_ref().unwrap()));
        pos.screen = [1920, 1080];
        pos.shape = Some(Arc::new(Shape {
            width: 1,
            height: 1,
            masked: true,
            bgra: vec![0, 0, 0, 255],
        }));
        out.send_replace(pos);
        let new = incoming.recv().await.unwrap();
        assert_eq!(new.screen, [1920, 1080]);
        assert!(new.shape.unwrap().masked);
        Ok::<(), anyhow::Error>(())
    };
    tokio::select! {
        r=check=>r,
        r=host.send_cursor(updates)=>panic!("cursor sender ended early {r:?}"),
        r=client.receive_cursor(|p|publish.send(p).unwrap())=>panic!("cursor receiver ended early {r:?}"),
    }
}

#[tokio::test]
async fn control_watchdog_only_runs_during_active_lease() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (server, hash) = host(dir.path(), 0)?;
    let addr = SocketAddr::from(([127, 0, 0, 1], server.local_addr()?.port()));
    let ep = support::client(&server, true)?;
    let (accepted, connected) = tokio::join!(
        async {
            core_net::accept_test_peer(
                server.accept().await.unwrap().await?,
                std::net::Ipv4Addr::LOCALHOST,
                |_| {},
            )
            .await
        },
        connect_on(ep, addr, dir.path(), |fp, _| {
            assert_eq!(fp, hash);
            Ok(*b"000001")
        })
    );
    let host = accepted?;
    let (_ep, client) = connected?;
    let (tx, rx) = tokio::sync::watch::channel(false);
    let monitor = client.watch_control_link(rx);
    tokio::pin!(monitor);
    // A static video with active reliable lease traffic still produces ACKs.
    let healthy = async {
        tx.send_replace(true);
        for n in 1..=10 {
            client
                .desktop_send(n, core_net::desktop::Action::Heartbeat)
                .await?;
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        tx.send_replace(false);
        tokio::time::sleep(Duration::from_millis(3200)).await;
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        _=&mut monitor=>panic!("healthy or inactive session ended"),
        r=healthy=>r?,
    }
    // Replace the in-memory link with a different peer, losing both directions.
    let _unused = support::client(&server, true)?;
    tx.send_replace(true);
    let start = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(5), &mut monitor).await?;
    assert!(start.elapsed() >= Duration::from_secs(3));
    host.close();
    Ok(())
}
