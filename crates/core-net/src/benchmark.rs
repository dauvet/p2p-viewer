//! Paired LAN measurements. Only the diagnostic host enables raw UDP.
use crate::{identity, Session};
use anyhow::{ensure, Context, Result};
use bytes::Bytes;
use protocol::{DatagramHeader, Kind, HEADER, MTU};
use quinn::{
    udp::{RecvMeta, Transmit},
    AsyncUdpSocket, Endpoint, UdpPoller,
};
use ring::rand::{SecureRandom, SystemRandom};
use std::{
    io::{self, IoSliceMut},
    net::SocketAddr,
    path::Path,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context as Task, Poll},
    time::{Duration, Instant},
};
use tokio::{net::UdpSocket, time::timeout};

pub const TIMEOUT_MS: u64 = 250;
const MAGIC: &[u8; 4] = b"\0PV1";
const START: &[u8; 4] = b"BM01";
const STAMP: usize = HEADER + 16;
pub const MIN_BYTES: usize = STAMP + 8;

struct Permit {
    source: SocketAddr,
    nonce: [u8; 16],
    limit: usize,
}
type Gate = Arc<Mutex<Option<Permit>>>;

pub struct Host(Gate, crate::stress::optimize::link::Pending);
struct Registration(Gate);
impl Drop for Registration {
    fn drop(&mut self) {
        *self.0.lock().unwrap() = None;
    }
}

struct SharedPort {
    socket: Arc<dyn AsyncUdpSocket>,
    gate: Gate,
}
impl std::fmt::Debug for SharedPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SharedPort")
    }
}

fn stamp(packet: &mut [u8], start: Instant) {
    let ns = (start.elapsed().as_nanos() as u64).max(1);
    packet[STAMP..MIN_BYTES].copy_from_slice(&ns.to_be_bytes());
}

impl SharedPort {
    fn raw(&self, packet: &mut [u8], meta: &RecvMeta) {
        let start = Instant::now();
        if !(MIN_BYTES..=MTU).contains(&packet.len()) || packet[STAMP..MIN_BYTES] != [0; 8] {
            return;
        }
        let allowed = self.gate.lock().unwrap().as_ref().is_some_and(|p| {
            p.source == meta.addr && packet.len() <= p.limit && packet[HEADER..STAMP] == p.nonce
        });
        if !allowed {
            return;
        }
        stamp(packet, start);
        // A blocked send is loss. Never stall QUIC or retry a UDP measurement.
        let _ = self.socket.try_send(&Transmit {
            destination: meta.addr,
            src_ip: meta.dst_ip,
            contents: packet,
            ecn: None,
            segment_size: None,
        });
    }
}
impl AsyncUdpSocket for SharedPort {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        self.socket.clone().create_io_poller()
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }
    fn try_send(&self, t: &Transmit<'_>) -> io::Result<()> {
        self.socket.try_send(t)
    }
    fn may_fragment(&self) -> bool {
        self.socket.may_fragment()
    }
    fn max_transmit_segments(&self) -> usize {
        // Windows loopback lost chunks when the diagnostic host batched UDP segments.
        if cfg!(windows) {
            1
        } else {
            self.socket.max_transmit_segments()
        }
    }
    fn max_receive_segments(&self) -> usize {
        self.socket.max_receive_segments()
    }
    fn poll_recv(
        &self,
        cx: &mut Task<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let n = std::task::ready!(self.socket.poll_recv(cx, bufs, meta))?;
        for (buf, m) in bufs.iter_mut().zip(meta).take(n) {
            if buf[..m.len].starts_with(MAGIC) {
                for segment in buf[..m.len].chunks_mut(m.stride.max(1)) {
                    if segment.starts_with(MAGIC) {
                        self.raw(segment, m)
                    }
                }
                m.len = 0;
            }
        }
        Poll::Ready(Ok(n))
    }
}

pub fn host(dir: &Path, port: u16) -> Result<(Endpoint, String, Host)> {
    let (cfg, hash) = identity::server_config(dir)?;
    let runtime = quinn::default_runtime().context("missing QUIC runtime")?;
    let socket = runtime.wrap_udp_socket(std::net::UdpSocket::bind(("0.0.0.0", port))?)?;
    let gate = Gate::default();
    let shared = SharedPort {
        socket,
        gate: gate.clone(),
    };
    let ep = Endpoint::new_with_abstract_socket(
        Default::default(),
        Some(cfg),
        Arc::new(shared),
        runtime,
    )?;
    Ok((ep, hash, Host(gate, Default::default())))
}

impl Host {
    pub fn route_input(&self, incoming: quinn::Incoming) -> Option<quinn::Incoming> {
        match self.1.lock().unwrap().take() {
            Some(sender) => sender.send(incoming).err(),
            None => Some(incoming),
        }
    }
    /// The CLI serves one paired peer at a time. Ignore raw packets until
    /// that peer requests a measurement over its authenticated stream.
    pub async fn serve(&self, session: &Session) -> Result<()> {
        let c = &session.conn;
        enum Event {
            Setup(quinn::SendStream, quinn::RecvStream),
            Probe(Bytes),
        }
        let mut registration = None;
        let mut side = None;
        loop {
            let event = tokio::select! {
                stream = c.accept_bi(), if registration.is_none() => stream.map(|(tx,rx)| Event::Setup(tx,rx)),
                datagram = c.read_datagram() => datagram.map(Event::Probe),
            };
            let event = match event {
                Ok(e) => e,
                Err(quinn::ConnectionError::ApplicationClosed(_)) => return Ok(()),
                Err(e) => return Err(e.into()),
            };
            match event {
                Event::Setup(mut tx, mut rx) => {
                    let req = timeout(crate::SETUP, rx.read_to_end(9)).await??;
                    use crate::stress::optimize;
                    if req == optimize::link::LINK {
                        ensure!(side.is_none(), "duplicate input link");
                        side = Some(optimize::link::accept(session, &self.1, tx).await?);
                        continue;
                    }
                    if req.starts_with(optimize::MAGIC) {
                        optimize::serve(
                            session,
                            side.as_ref().context("missing input connection")?,
                            &req,
                            tx,
                        )
                        .await?;
                        continue;
                    }
                    if req.starts_with(crate::stress::MAGIC) {
                        crate::stress::serve(session, &req, tx).await?;
                        continue;
                    }
                    ensure!(
                        req.len() == 6 && req.starts_with(START),
                        "unknown benchmark version"
                    );
                    let port = u16::from_be_bytes([req[4], req[5]]);
                    ensure!(port != 0, "missing UDP port");
                    let mut token = [0; 16];
                    SystemRandom::new()
                        .fill(&mut token)
                        .map_err(|_| anyhow::anyhow!("no OS randomness"))?;
                    let source = SocketAddr::new(c.remote_address().ip(), port);
                    *self.0.lock().unwrap() = Some(Permit {
                        source,
                        nonce: token,
                        limit: session.limit,
                    });
                    registration = Some((Registration(self.0.clone()), token));
                    tx.write_all(&token).await?;
                    tx.finish()?;
                }
                Event::Probe(data) => {
                    let start = Instant::now();
                    if data.len() > session.limit
                        || !matches!(DatagramHeader::parse(data.clone()),Ok((h,_)) if h.kind==Kind::PingPong)
                    {
                        continue;
                    }
                    if let Some((_, token)) = &registration {
                        if data.len() < MIN_BYTES
                            || data[HEADER..STAMP] != *token
                            || data[STAMP..MIN_BYTES] != [0; 8]
                        {
                            continue;
                        }
                        let mut reply = data.try_into_mut().unwrap_or_else(|b| b.as_ref().into());
                        stamp(&mut reply, start);
                        c.send_datagram(reply.freeze())?;
                    } else {
                        c.send_datagram(data)?;
                    }
                }
            }
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Udp,
    Quic,
}

pub struct Client<'a> {
    session: &'a Session,
    raw: UdpSocket,
    token: [u8; 16],
    seq: u32,
}
pub struct Sample {
    pub rtt: Duration,
    pub host: Duration,
}

impl<'a> Client<'a> {
    pub async fn start(session: &'a Session) -> Result<Self> {
        let raw = UdpSocket::bind("0.0.0.0:0").await?;
        raw.connect(session.conn.remote_address()).await?;
        let mut req = [0; 6];
        req[..4].copy_from_slice(START);
        req[4..].copy_from_slice(&raw.local_addr()?.port().to_be_bytes());
        let token = timeout(crate::SETUP, async {
            let (mut tx, mut rx) = session.conn.open_bi().await?;
            tx.write_all(&req).await?;
            tx.finish()?;
            let mut token = [0; 16];
            rx.read_exact(&mut token).await?;
            Ok::<_, anyhow::Error>(token)
        })
        .await
        .context("benchmark setup timed out. Update and restart host_diag.exe")??;
        Ok(Self {
            session,
            raw,
            token,
            seq: 0,
        })
    }

    pub fn limit(&self) -> usize {
        self.session.limit
    }
    pub async fn probe(&mut self, mode: Mode, size: usize) -> Result<Option<Sample>> {
        ensure!(
            (MIN_BYTES..=self.limit()).contains(&size),
            "invalid probe size"
        );
        self.seq = self.seq.wrapping_add(1);
        let mut buf = [0; MTU];
        let packet = &mut buf[..size];
        match mode {
            Mode::Udp => {
                packet[..4].copy_from_slice(MAGIC);
                packet[4..8].copy_from_slice(&self.seq.to_be_bytes());
            }
            Mode::Quic => {
                packet[..HEADER].copy_from_slice(&DatagramHeader::ping(self.seq).encode(&[])?)
            }
        }
        packet[HEADER..STAMP].copy_from_slice(&self.token);
        let encoded = (mode == Mode::Quic).then(|| Bytes::copy_from_slice(packet));
        let mut recv = [0; MTU + 1];
        let start = Instant::now();
        let wait = Duration::from_millis(TIMEOUT_MS);
        let response = timeout(wait, async {
            if let Some(data) = encoded {
                self.session.conn.send_datagram(data)?
            } else {
                self.raw.send(packet).await?;
            }
            loop {
                let data;
                let reply = match mode {
                    Mode::Udp => {
                        let n = self.raw.recv(&mut recv).await?;
                        &recv[..n]
                    }
                    Mode::Quic => {
                        data = self.session.conn.read_datagram().await?;
                        data.as_ref()
                    }
                };
                let rtt = start.elapsed();
                if rtt >= wait {
                    return Ok::<_, anyhow::Error>(None);
                }
                if let Some(host) = match_reply(packet, reply) {
                    return Ok(Some(Sample { rtt, host }));
                }
            }
        })
        .await;
        response.unwrap_or(Ok(None))
    }
}

fn match_reply(sent: &[u8], reply: &[u8]) -> Option<Duration> {
    if reply.len() != sent.len()
        || reply[..STAMP] != sent[..STAMP]
        || reply[MIN_BYTES..] != sent[MIN_BYTES..]
    {
        return None;
    }
    let ns = u64::from_be_bytes(reply[STAMP..MIN_BYTES].try_into().ok()?);
    (ns > 0).then_some(Duration::from_nanos(ns))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ignore_unstamped_stale_or_corrupt_probes() {
        let sent = [0; 64];
        let mut reply = sent;
        assert!(match_reply(&sent, &reply).is_none());
        reply[STAMP..MIN_BYTES].copy_from_slice(&1234u64.to_be_bytes());
        assert_eq!(match_reply(&sent, &reply), Some(Duration::from_nanos(1234)));
        assert!(match_reply(&sent, &reply[..8]).is_none());
        for offset in [4, HEADER, MIN_BYTES] {
            reply[offset] ^= 1;
            assert!(match_reply(&sent, &reply).is_none());
            reply[offset] ^= 1;
        }
    }

    #[tokio::test]
    #[ignore = "requires OS UDP loopback"]
    async fn raw_probe_requires_active_permit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (ep, _, host) = host(dir.path(), 0)?;
        let raw = UdpSocket::bind("127.0.0.1:0").await?;
        raw.connect(("127.0.0.1", ep.local_addr()?.port())).await?;
        let mut req = [0; 64];
        req[..4].copy_from_slice(MAGIC);
        let mut buf = [0; 64];
        async fn rejected(raw: &UdpSocket, req: &[u8]) -> Result<()> {
            raw.send(req).await?;
            let mut buf = [0; 64];
            assert!(timeout(Duration::from_millis(50), raw.recv(&mut buf))
                .await
                .is_err());
            Ok(())
        }
        rejected(&raw, &req).await?;
        let guard = Registration(host.0.clone());
        *host.0.lock().unwrap() = Some(Permit {
            source: raw.local_addr()?,
            nonce: [1; 16],
            limit: 64,
        });
        rejected(&raw, &req).await?;
        req[HEADER..STAMP].fill(1);
        raw.send(&req).await?;
        assert_eq!(
            timeout(Duration::from_secs(1), raw.recv(&mut buf)).await??,
            64
        );
        assert!(match_reply(&req, &buf).is_some());
        drop(guard);
        rejected(&raw, &req).await?;
        Ok(())
    }
}
