use anyhow::{ensure, Context, Result};
use core_net::{connect, discovery::Discovery};
use std::{
    env,
    io::{self, Write},
    net::SocketAddr,
    time::Duration,
};

fn read(prompt: &str) -> Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut s = String::new();
    io::stdin().read_line(&mut s)?;
    Ok(s.trim().to_owned())
}

async fn discover() -> Result<SocketAddr> {
    println!(
        "Browsing {} for up to 6 seconds...",
        core_net::discovery::SERVICE
    );
    let hosts = Discovery::new()?.browse(Duration::from_secs(6)).await?;
    ensure!(
        !hosts.is_empty(),
        "no IPv4 host found via mDNS. Try client_cli <host-ip>:45321"
    );
    for (i, (name, addr)) in hosts.iter().enumerate() {
        println!("[{}] {name} {addr}", i + 1)
    }
    let index = if hosts.len() == 1 {
        1
    } else {
        read("Select host number: ")?.parse::<usize>()?
    };
    Ok(hosts
        .get(index.checked_sub(1).context("invalid number")?)
        .context("invalid number")?
        .1)
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = env::args().skip(1);
    let target = args.next().unwrap_or_else(|| "auto".into());
    if target == "--help" {
        println!("client_cli [auto|IPv4:port] [samples=500] [bytes=64]");
        return Ok(());
    }
    let count = args.next().unwrap_or_else(|| "500".into()).parse::<u32>()?;
    let size = args
        .next()
        .unwrap_or_else(|| "64".into())
        .parse::<usize>()?;
    ensure!(
        (1..=100000).contains(&count)
            && (protocol::HEADER..=protocol::MTU).contains(&size)
            && args.next().is_none(),
        "expected 1..100000 samples and 12..1200 bytes"
    );
    let addr = if target == "auto" {
        discover().await?
    } else {
        target.parse()?
    };
    ensure!(addr.is_ipv4(), "IPv4 required");
    println!("Connecting to {addr}");
    let dir = core_net::state_dir()?;
    let (ep, session) = connect(addr, &dir, |hash, first| {
        println!("Host SHA-256 {hash}");
        if first {
            ensure!(
                read("Compare with host. Type yes only if identical: ")? == "yes",
                "fingerprint not confirmed"
            )
        } else {
            println!("Stored fingerprint matched.")
        }
        let input = read("Enter the 6-digit PIN shown on host: ")?;
        ensure!(
            input.len() == 6 && input.bytes().all(|b| b.is_ascii_digit()),
            "expected six digits"
        );
        Ok(input.as_bytes().try_into().unwrap())
    })
    .await?;
    ensure!(
        size <= session.limit(),
        "negotiated maximum is {} bytes",
        session.limit()
    );
    println!("Paired | {size} B | 10 warm-up probes | {count} measured probes");
    let mut samples = Vec::new();
    for id in 0..count + 10 {
        let result = session.ping(id, size, Duration::from_millis(250)).await?;
        if id >= 10 {
            if let Some(rtt) = result {
                samples.push(rtt.as_secs_f64() * 1000.0)
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    session.close();
    ep.wait_idle().await;
    samples.sort_unstable_by(f64::total_cmp);
    let n = samples.len();
    let lost = count as usize - n;
    println!(
        "Received {n}/{count} | lost/late {lost} ({:.2}%)",
        100.0 * lost as f64 / count as f64
    );
    ensure!(n > 0, "no datagram replies within 250 ms");
    let percentile = |p: usize| samples[(p * n).div_ceil(100) - 1];
    println!(
        "RTT ms | min {:.3} | mean {:.3} | p50 {:.3} | p95 {:.3} | p99 {:.3} | max {:.3}",
        samples[0],
        samples.iter().sum::<f64>() / n as f64,
        percentile(50),
        percentile(95),
        percentile(99),
        samples[n - 1]
    );
    println!(
        "RTT < 2 ms: {}/{} measured probes",
        samples.iter().filter(|&&ms| ms < 2.0).count(),
        count
    );
    Ok(())
}
