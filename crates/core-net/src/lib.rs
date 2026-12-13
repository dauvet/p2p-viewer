pub mod benchmark;
pub mod cursor;
pub mod desktop;
pub mod discovery;
mod identity;
pub mod live;
pub mod stress;
pub mod video;
pub use identity::host;

use anyhow::{ensure, Context, Result};
use bytes::Bytes;
use protocol::{
    Capabilities, ControlMessage as Control, DatagramHeader, InputEvent, Kind, HEADER, MTU,
};
use quinn::{Connection, Endpoint, RecvStream};
use ring::rand::{SecureRandom, SystemRandom};
use std::{net::SocketAddr, path::Path, time::Duration};
use tokio::time::{timeout, Instant};

pub const PIN_TTL: Duration = Duration::from_secs(60);
const SETUP: Duration = Duration::from_secs(8);

fn new_pin() -> Result<[u8; 6]> {
    let random = SystemRandom::new();
    let mut pin = [0; 6];
    for digit in &mut pin {
        loop {
            let mut b = [0];
            random
                .fill(&mut b)
                .map_err(|_| anyhow::anyhow!("OS randomness unavailable"))?;
            if b[0] < 250 {
                *digit = b'0' + b[0] % 10;
                break;
            }
        }
    }
    Ok(pin)
}

async fn read_control(rx: &mut RecvStream, len: usize) -> Result<Control> {
    let mut data = vec![0; len];
    rx.read_exact(&mut data).await?;
    Ok(Control::decode(&data)?)
}

fn capabilities(c: &Connection) -> Result<Capabilities> {
    let n = c
        .max_datagram_size()
        .context("peer has no datagram support")?
        .min(MTU);
    ensure!(n > HEADER, "insufficient MTU");
    Ok(Capabilities {
        version: 1,
        max_datagram: n as u16,
    })
}

fn negotiate(local: Capabilities, remote: Control) -> Result<usize> {
    let Control::Capabilities(peer) = remote else {
        anyhow::bail!("expected capabilities")
    };
    ensure!(
        local.version == peer.version && (peer.max_datagram as usize) > HEADER,
        "incompatible peer"
    );
    Ok(local.max_datagram.min(peer.max_datagram) as usize)
}

pub struct Session {
    conn: Connection,
    limit: usize,
}

fn valid_pin(pin: [u8; 6], reply: Control, deadline: Instant) -> bool {
    Instant::now() < deadline && reply == Control::Pair(pin)
}

/// Normal hosts always issue a fresh challenge.
pub async fn accept(c: Connection, display: impl FnOnce([u8; 6])) -> Result<Session> {
    pair(c, new_pin()?, display).await
}

/// Only for explicit LAN tests. Never allow the fixed PIN for arbitrary peers.
pub async fn accept_test_peer(
    c: Connection,
    peer: std::net::Ipv4Addr,
    display: impl FnOnce([u8; 6]),
) -> Result<Session> {
    ensure!(
        peer.is_private() || peer.is_loopback(),
        "expected private IPv4 or loopback"
    );
    ensure!(c.remote_address().ip() == peer, "unexpected test peer");
    pair(c, *b"000001", display).await
}

async fn pair(c: Connection, pin: [u8; 6], display: impl FnOnce([u8; 6])) -> Result<Session> {
    let (mut tx, mut rx) = timeout(SETUP, c.accept_bi()).await??;
    let remote = timeout(SETUP, read_control(&mut rx, 4)).await??;
    let local = capabilities(&c)?;
    let limit = negotiate(local, remote)?;
    tx.write_all(&Control::Capabilities(local).encode()?)
        .await?;
    let deadline = Instant::now() + PIN_TTL;
    display(pin);
    let reply = tokio::time::timeout_at(deadline, read_control(&mut rx, 7))
        .await
        .context("PIN expired")??;
    let ok = valid_pin(pin, reply, deadline);
    tx.write_all(&Control::PairResult(ok).encode()?).await?;
    tx.finish()?;
    if !ok {
        let _ = timeout(Duration::from_secs(1), tx.stopped()).await;
        anyhow::bail!("invalid PIN")
    }
    Ok(Session { conn: c, limit })
}

/// The callback verifies the first host fingerprint before asking for a PIN.
/// Keep the returned endpoint alive until the benchmark ends.
pub async fn connect(
    addr: SocketAddr,
    dir: &Path,
    ask: impl FnOnce(&str, bool) -> Result<[u8; 6]>,
) -> Result<(Endpoint, Session)> {
    connect_on(Endpoint::client(([0, 0, 0, 0], 0).into())?, addr, dir, ask).await
}

/// Use an existing endpoint (e.g. a custom transport in tests).
pub async fn connect_on(
    mut ep: Endpoint,
    addr: SocketAddr,
    dir: &Path,
    ask: impl FnOnce(&str, bool) -> Result<[u8; 6]>,
) -> Result<(Endpoint, Session)> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("peer.sha256");
    let first = identity::client(&mut ep, &path)?;
    let c = timeout(SETUP, ep.connect(addr, "p2pviewer.local")?)
        .await
        .context("QUIC connect timeout")??;
    let hash = identity::peer(&c)?;
    let (mut tx, mut rx) = c.open_bi().await?;
    let local = capabilities(&c)?;
    tx.write_all(&Control::Capabilities(local).encode()?)
        .await?;
    let limit = negotiate(local, timeout(SETUP, read_control(&mut rx, 4)).await??)?;
    let pin = ask(&hash, first)?;
    tx.write_all(&Control::Pair(pin).encode()?).await?;
    tx.finish()?;
    ensure!(
        timeout(SETUP, read_control(&mut rx, 2))
            .await
            .context("pairing timeout")??
            == Control::PairResult(true),
        "incorrect PIN"
    );
    if first {
        identity::create(&path, hash.as_bytes())?;
    }
    Ok((ep, Session { conn: c, limit }))
}

/// Recognize our peer's explicit end marker only after pairing.
pub fn is_stream_end(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<quinn::ConnectionError>(),
        Some(quinn::ConnectionError::ApplicationClosed(close))
            if close.error_code.into_inner() == 0 && close.reason.as_ref() == b"done"
    )
}

impl Session {
    pub fn video_space(&self) -> usize {
        self.conn.datagram_send_buffer_space()
    }

    pub fn disconnected(&self) -> bool {
        self.conn.close_reason().is_some()
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Revoke a paired desktop without disclosing local user or service details.
    pub fn end_desktop(&self) {
        self.conn.close(
            4u32.into(),
            b"Desktop unavailable. Check the Windows console and pair again.",
        );
    }

    pub fn close(&self) {
        self.conn.close(0u32.into(), b"done");
    }

    pub async fn send_input(&self, event: &InputEvent) -> Result<()> {
        let mut stream = self.conn.open_uni().await?;
        stream.write_all(&event.encode()).await?;
        stream.finish()?;
        Ok(())
    }

    pub async fn recv_input(&self) -> Result<InputEvent> {
        let data = self.conn.accept_uni().await?.read_to_end(5).await?;
        Ok(InputEvent::decode(&data)?)
    }

    pub async fn send_video(&self, data: &[u8], id: u32, flags: u8) -> Result<()> {
        self.send_counted(data, id, flags, &mut 0).await
    }

    /// Count admitted chunks, including partial frames if the caller times out.
    pub async fn send_counted(
        &self,
        data: &[u8],
        id: u32,
        flags: u8,
        queued: &mut u64,
    ) -> Result<()> {
        for packet in video::packetize(data, id, flags, self.limit)? {
            self.conn.send_datagram_wait(packet).await?;
            *queued += 1;
        }
        Ok(())
    }
    pub async fn request_idr(&self) -> Result<()> {
        let (mut tx, _) = self.conn.open_bi().await?;
        tx.write_all(&Control::RequestIDR.encode()?).await?;
        tx.finish()?;
        Ok(())
    }

    /// Only use on a session dedicated to video datagrams.
    pub async fn recv_video(&self, state: &mut video::Depacketizer) -> Result<video::Frame> {
        self.receive_frame(state, false).await
    }

    /// The viewer can report a decoder failure, so let an arriving IDR repair
    /// a gap before asking the encoder to produce another large access unit.
    pub async fn recv_viewer_video(&self, state: &mut video::Depacketizer) -> Result<video::Frame> {
        self.receive_frame(state, true).await
    }

    async fn receive_frame(
        &self,
        state: &mut video::Depacketizer,
        reuse_idr: bool,
    ) -> Result<video::Frame> {
        loop {
            let packet = self.conn.read_datagram().await?;
            ensure!(packet.len() <= self.limit, "oversized datagram");
            let update = state.push(packet)?;
            if update.request_idr && !(reuse_idr && state.current_is_idr()) {
                self.request_idr().await?;
            }
            if let Some(frame) = update.frame {
                return Ok(frame);
            }
        }
    }
    pub async fn recv_control(&self) -> Result<Control> {
        let (_, mut rx) = self.conn.accept_bi().await?;
        Ok(Control::decode(&rx.read_to_end(10_000_000).await?)?)
    }

    pub async fn echo(&self) -> Result<()> {
        loop {
            let data = match self.conn.read_datagram().await {
                Ok(d) => d,
                Err(quinn::ConnectionError::ApplicationClosed(_)) => return Ok(()),
                Err(e) => return Err(e.into()),
            };
            if data.len() <= self.limit
                && matches!(DatagramHeader::parse(data.clone()),Ok((h,_)) if h.kind==Kind::PingPong)
            {
                self.conn.send_datagram(data)?;
            }
        }
    }

    pub async fn ping(&self, id: u32, size: usize, wait: Duration) -> Result<Option<Duration>> {
        ensure!((HEADER..=self.limit).contains(&size), "invalid ping size");
        let packet = DatagramHeader::ping(id).encode(&[0; MTU][..size - HEADER])?;
        let start = std::time::Instant::now();
        self.conn.send_datagram(packet.clone())?;
        let response = timeout(wait, async {
            loop {
                let reply: Bytes = self.conn.read_datagram().await?;
                if reply == packet {
                    return Ok::<_, quinn::ConnectionError>(start.elapsed());
                }
            }
        })
        .await;
        Ok(response.ok().transpose()?)
    }
}

pub fn state_dir() -> Result<std::path::PathBuf> {
    use std::{env, path::PathBuf};
    if let Some(p) = env::var_os("P2P_VIEWER_DIR") {
        return Ok(PathBuf::from(p));
    }
    let home = env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .context("set P2P_VIEWER_DIR")?;
    Ok(PathBuf::from(home).join(".p2p-viewer"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pin_expires_and_preserves_zeroes() {
        let pin = *b"000001";
        let now = Instant::now();
        assert_eq!(PIN_TTL, Duration::from_secs(60));
        assert!(!valid_pin(pin, Control::Pair(pin), now));
        assert!(valid_pin(pin, Control::Pair(pin), now + PIN_TTL));
        assert!(!valid_pin(pin, Control::Pair(*b"000002"), now + PIN_TTL));
    }

    #[test]
    fn negotiate_smaller_datagram() {
        let local = Capabilities {
            version: 1,
            max_datagram: 1200,
        };
        let peer = |version, max_datagram| {
            Control::Capabilities(Capabilities {
                version,
                max_datagram,
            })
        };
        assert_eq!(negotiate(local, peer(1, 1162)).unwrap(), 1162);
        assert!(negotiate(local, peer(2, 1200)).is_err());
        assert!(negotiate(local, peer(1, 12)).is_err());
    }
}
