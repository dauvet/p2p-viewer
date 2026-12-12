use anyhow::{ensure, Context, Result};
use core_net::{accept, benchmark, discovery::Discovery};
use std::{env, time::Duration};

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let arg = args.next().unwrap_or_else(|| "45321".into());
    if arg == "--help" {
        println!("host_cli [port]");
        return Ok(());
    }
    ensure!(args.next().is_none(), "usage: host_cli [port]");
    let dir = core_net::state_dir()?;
    let (ep, hash, diagnostic) = benchmark::host(&dir, arg.parse()?)?;
    let port = ep.local_addr()?.port();
    let name = format!("p2p-{}", &hash[..12]);
    println!(
        "Host {name} | UDP {port} | benchmark v1 | stress ST01 | optimize OP12\nSHA-256 {hash}"
    );
    let mdns = Discovery::new()
        .and_then(|d| {
            d.advertise(&name, port)?;
            Ok(d)
        })
        .map_err(|e| eprintln!("mDNS unavailable ({e}), use IP:{port}"))
        .ok();
    if mdns.is_some() {
        println!("Advertising {} via {}", name, core_net::discovery::SERVICE)
    }
    println!("Waiting for a client. Press Ctrl+C to stop.");
    tokio::select! {
        signal = tokio::signal::ctrl_c() => signal?,
        _ = listen(&ep,&diagnostic) => {}
    }
    ep.close(0u32.into(), b"shutdown");
    ep.wait_idle().await;
    Ok(())
}

// Serial sessions keep the displayed challenge unambiguous.
async fn listen(ep: &quinn::Endpoint, diagnostic: &benchmark::Host) {
    while let Some(incoming) = ep.accept().await {
        let addr = incoming.remote_address();
        println!("QUIC Initial received from {addr}");
        let active = serve(incoming, diagnostic);
        tokio::pin!(active);
        loop {
            tokio::select! {
                biased;
                result = &mut active => {
                    match result {
                        Ok(()) => println!("Client disconnected"),
                        Err(error) => eprintln!("{addr}: {error:#}"),
                    }
                    break;
                }
                next = ep.accept() => {
                    let Some(next) = next else { return };
                    let next=if next.remote_address().ip()==addr.ip(){
                        match diagnostic.route_input(next){None=>continue,Some(other)=>other}
                    }else{next};
                    eprintln!("Host busy with {addr}. Refusing {}", next.remote_address());
                    next.refuse();
                }
            }
        }
        println!("Waiting for a client. Press Ctrl+C to stop.");
    }
}

async fn serve(incoming: quinn::Incoming, diagnostic: &benchmark::Host) -> Result<()> {
    let addr = incoming.remote_address();
    let conn = tokio::time::timeout(Duration::from_secs(8), incoming)
        .await
        .context("QUIC handshake timed out after 8s")??;
    println!("QUIC handshake complete with {addr}. Waiting for pairing.");
    let session = accept(conn, |pin| {
        println!(
            "Client {addr} | PIN {} (one use, 60s)",
            String::from_utf8_lossy(&pin)
        );
    })
    .await?;
    println!("Paired {addr} | datagram limit {} B", session.limit());
    diagnostic.serve(&session).await
}
