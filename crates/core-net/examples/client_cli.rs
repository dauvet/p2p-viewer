mod suite;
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
    let mut target = args.next().unwrap_or_else(|| "auto".into());
    if target == "--help" {
        println!("client_cli [auto|IPv4:port] [samples=500] [bytes=64]");
        println!("client_cli tune [auto|IPv4:port]");
        println!("client_cli live [auto|IPv4:port]");
        println!("client_cli receive [auto|IPv4:port] [seconds=30]");
        println!("client_cli benchmark [auto|IPv4:port] [samples=200] [bytes=64,512,1100] [gap_ms=0,1,5,10,16]");
        println!("client_cli stress [auto|IPv4:port] [Mbps=50] [FPS=60] [seconds=10]\nclient_cli stress auto all [seconds=10]");
        println!("client_cli optimize [auto|IPv4:port] [seconds=5] [all|125|500|1000] [Mbps=50]");
        return Ok(());
    }
    let benchmark = target == "benchmark";
    let stress = target == "stress";
    let optimize = target == "optimize";
    let receive = target == "receive";
    let tune = target == "tune";
    let live = target == "live" || tune;
    if benchmark || stress || optimize || receive || live {
        target = args.next().unwrap_or_else(|| "auto".into());
    }
    enum Command {
        Optimize(suite::optimize::Plan),
        Stress(suite::stress::Plan),
        Benchmark(suite::Plan),
        Live,
        Tune,
        Receive(u64),
        Ping(u32, usize),
    }
    let command = if live {
        ensure!(args.next().is_none(), "duration is set by win-host");
        if tune {
            Command::Tune
        } else {
            Command::Live
        }
    } else if receive {
        let secs = args.next().unwrap_or_else(|| "30".into()).parse()?;
        ensure!(
            (1..=3600).contains(&secs) && args.next().is_none(),
            "expected 1..3600 seconds"
        );
        Command::Receive(secs)
    } else if optimize {
        Command::Optimize(suite::optimize::Plan::parse(args)?)
    } else if stress {
        Command::Stress(suite::stress::Plan::parse(args)?)
    } else {
        let count = args
            .next()
            .map(|s| s.parse::<u32>())
            .transpose()?
            .unwrap_or(if benchmark { 200 } else { 500 });
        ensure!((1..=100000).contains(&count), "expected 1..100000 samples");
        let command = if benchmark {
            Command::Benchmark(suite::Plan::parse(count, args.next(), args.next())?)
        } else {
            let n = args
                .next()
                .unwrap_or_else(|| "64".into())
                .parse::<usize>()?;
            ensure!(
                (protocol::HEADER..=protocol::MTU).contains(&n),
                "expected 12..1200 bytes"
            );
            Command::Ping(count, n)
        };
        ensure!(args.next().is_none(), "too many arguments. See --help");
        command
    };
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
        let input = read("Enter the host PIN (six digits or test PIN 1): ")?;
        if input == "1" {
            return Ok(*b"000001");
        }
        ensure!(
            input.len() == 6 && input.bytes().all(|b| b.is_ascii_digit()),
            "expected six digits"
        );
        Ok(input.as_bytes().try_into().unwrap())
    })
    .await?;
    let result = match command {
        Command::Optimize(plan) => plan.run(&session, &ep, &dir, target == "auto").await,
        Command::Stress(plan) => plan.run(&session, &dir, target == "auto").await,
        Command::Benchmark(plan) => plan.run(&session, &dir, target == "auto").await,
        Command::Tune => core_net::live::tune::run(&session, &ep, &dir).await,
        Command::Live => core_net::live::run(&session, &dir).await,
        Command::Receive(secs) => receive_video(&session, secs).await,
        Command::Ping(count, size) => ping(&session, count, size).await,
    };
    session.close();
    ep.wait_idle().await;
    result
}

async fn ping(session: &core_net::Session, count: u32, size: usize) -> Result<()> {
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

async fn receive_video(session: &core_net::Session, secs: u64) -> Result<()> {
    use tokio::time::{timeout_at, Instant};
    let mut state = core_net::video::Depacketizer::default();
    let mut start = None;
    let mut deadline = Instant::now() + Duration::from_secs(10);
    let (mut frames, mut bytes, mut keys, mut gaps, mut next) = (0u64, 0usize, 0u64, 0u64, 0u32);
    loop {
        let frame = match timeout_at(deadline, session.recv_video(&mut state)).await {
            Err(_) => break,
            Ok(Err(e)) if frames > 0 && session.disconnected() => {
                println!("Host closed: {e}");
                break;
            }
            Ok(r) => r?,
        };
        let first = &frame.chunks[0];
        ensure!(
            first.starts_with(&[0, 0, 1]) || first.starts_with(&[0, 0, 0, 1]),
            "invalid Annex B prefix"
        );
        if start.is_none() {
            println!(
                "Receiving {} (no decoding or recording)",
                if frame.flags & 2 != 0 {
                    "HEVC"
                } else {
                    "H.264"
                }
            );
            let now = Instant::now();
            start = Some(now);
            deadline = now + Duration::from_secs(secs);
        }
        gaps += u64::from(frame.id.wrapping_sub(next));
        next = frame.id.wrapping_add(1);
        bytes += frame.chunks.iter().map(|c| c.len()).sum::<usize>();
        frames += 1;
        keys += u64::from(frame.flags & 1);
    }
    let elapsed = start
        .context("no complete video frame within 10s")?
        .elapsed()
        .as_secs_f64()
        .max(0.001);
    println!(
        "{elapsed:.2}s | complete {frames} | gaps {gaps} | IDR {keys} | {:.2} fps | {:.2} Mbps",
        frames as f64 / elapsed,
        bytes as f64 * 8e-6 / elapsed
    );
    ensure!(keys > 0, "no complete IDR received");
    Ok(())
}
