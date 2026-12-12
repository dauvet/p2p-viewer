#[cfg(windows)]
mod windows;

#[cfg(windows)]
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    windows::run().await
}

#[cfg(not(windows))]
fn main() {
    eprintln!("win-host requires Windows and an AMD display");
    std::process::exit(1);
}
