#[cfg(windows)]
mod windows;

#[cfg(windows)]
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("agent") {
        return windows::agent::run().await;
    }
    windows::run(None).await
}

#[cfg(not(windows))]
fn main() {
    eprintln!("win-host requires Windows and an AMD display");
    std::process::exit(1);
}
