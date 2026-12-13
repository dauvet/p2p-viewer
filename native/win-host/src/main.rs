#[cfg(windows)]
mod windows;

#[cfg(windows)]
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("agent") => windows::agent::run(true).await,
        Some("control") => windows::agent::run(false).await,
        Some("doctor") => {
            let mode = args.next();
            anyhow::ensure!(
                matches!(mode.as_deref(), None | Some("agent")) && args.next().is_none(),
                "win-host doctor [agent]"
            );
            windows::agent::doctor(mode.is_some())
        }
        _ => windows::run(None).await,
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("win-host requires Windows and an AMD display");
    std::process::exit(1);
}
