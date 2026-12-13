//! RC04 is offered only by an explicitly interactive, already paired host.
use crate::Session;
use anyhow::{ensure, Result};
use protocol::{DatagramHeader, InputEvent, Kind};
use tokio::time::{Duration, Instant};

const OFFER: &[u8] = b"RC04";

#[derive(Debug, PartialEq)]
pub enum Action {
    Move(u16, u16),
    // Wrapping totals on the wire. Only Delta reaches the OS.
    Relative(u16, u16),
    Delta(i16, i16),
    RelativeButton(u8, bool, u16, u16),
    RelativeLease(u16, u16),
    Button(u8, bool, u16, u16),
    Event(InputEvent),
    Release,
    Heartbeat,
}

impl Action {
    fn encode(&self) -> Vec<u8> {
        match *self {
            Self::Event(ref e) => e.encode().to_vec(),
            Self::Button(button, down, x, y) => {
                let mut v = InputEvent::MouseButton { button, down }.encode().to_vec();
                v.extend(x.to_be_bytes());
                v.extend(y.to_be_bytes());
                v
            }
            Self::RelativeButton(button, down, x, y) => vec![if down { 9 } else { 10 }, button]
                .into_iter()
                .chain(x.to_be_bytes())
                .chain(y.to_be_bytes())
                .collect(),
            Self::RelativeLease(x, y) => [8]
                .into_iter()
                .chain(x.to_be_bytes())
                .chain(y.to_be_bytes())
                .collect(),
            Self::Release => vec![6],
            Self::Heartbeat => vec![7],
            Self::Move(..) | Self::Relative(..) | Self::Delta(..) => unreachable!(),
        }
    }
    fn decode(data: &[u8]) -> Result<Self> {
        Ok(match data {
            [8, a, b, c, d] => {
                Self::RelativeLease(u16::from_be_bytes([*a, *b]), u16::from_be_bytes([*c, *d]))
            }
            [op @ (9 | 10), b @ 1..=3, a, c, d, e] => Self::RelativeButton(
                *b,
                *op == 9,
                u16::from_be_bytes([*a, *c]),
                u16::from_be_bytes([*d, *e]),
            ),
            [6] => Self::Release,
            [7] => Self::Heartbeat,
            [op @ (3 | 4), b @ 1..=3, a, c, d, e] => Self::Button(
                *b,
                *op == 3,
                u16::from_be_bytes([*a, *c]),
                u16::from_be_bytes([*d, *e]),
            ),
            _ => {
                let event = InputEvent::decode(data)?;
                ensure!(
                    matches!(event,InputEvent::Key{scan_code:1..=0x7f|0xe001..=0xe07f,..}|InputEvent::MouseWheel{delta:-12000..=12000}),
                    "invalid desktop event"
                );
                Self::Event(event)
            }
        })
    }
}

#[derive(Default)]
struct Pointer {
    latest: u32,
    totals: Option<(u16, u16)>,
}
impl Pointer {
    fn update(&mut self, seq: u32, x: u16, y: u16) -> Option<Action> {
        if seq <= self.latest {
            return None;
        }
        self.latest = seq;
        match self.totals {
            None => Some(Action::Move(x, y)),
            Some((a, b)) => {
                self.totals = Some((x, y));
                let dx = x.wrapping_sub(a) as i16;
                let dy = y.wrapping_sub(b) as i16;
                (dx != 0 || dy != 0).then_some(Action::Delta(dx, dy))
            }
        }
    }
}

impl Session {
    /// A desktop lease generates reliable traffic even with a static image.
    /// Watch authenticated transport acknowledgements, never video FPS.
    pub async fn watch_control_link(&self, mut active: tokio::sync::watch::Receiver<bool>) {
        loop {
            if !*active.borrow_and_update() {
                if active.changed().await.is_err() {
                    return;
                }
                continue;
            }
            let mut last = self.conn.stats().frame_rx.acks;
            let mut since = Instant::now();
            loop {
                tokio::select! {
                    changed=active.changed()=> {
                        if changed.is_err(){return;}
                        break;
                    }
                    _=tokio::time::sleep(Duration::from_millis(200))=>{
                        let acks=self.conn.stats().frame_rx.acks;
                        if last!=acks {
                            last=acks;
                            since=Instant::now();
                        } else if since.elapsed()>=Duration::from_secs(3){
                            return;
                        }
                    }
                }
            }
        }
    }

    async fn uni(&self, data: &[u8]) -> Result<()> {
        let mut tx = self.conn.open_uni().await?;
        tx.write_all(data).await?;
        tx.finish()?;
        Ok(())
    }
    pub async fn wait_for_control(&self) -> Result<()> {
        ensure!(
            self.conn.accept_uni().await?.read_to_end(4).await? == OFFER,
            "missing RC04"
        );
        Ok(())
    }
    pub async fn wait_for_relative(&self) -> Result<()> {
        ensure!(
            self.conn.accept_uni().await?.read_to_end(4).await? == b"RM01",
            "missing RM01"
        );
        Ok(())
    }
    pub async fn desktop_send(&self, seq: u32, action: Action) -> Result<()> {
        if let Action::Move(x, y) | Action::Relative(x, y) = action {
            let h = DatagramHeader {
                kind: Kind::MouseMove,
                ..DatagramHeader::ping(seq)
            };
            let [a, b] = x.to_be_bytes();
            let [c, d] = y.to_be_bytes();
            let payload = [a, b, c, d, 1];
            let len = if matches!(action, Action::Relative(..)) {
                5
            } else {
                4
            };
            self.conn.send_datagram(h.encode(&payload[..len])?)?;
        } else {
            let mut bytes = seq.to_be_bytes().to_vec();
            bytes.extend(action.encode());
            self.uni(&bytes).await?;
        }
        Ok(())
    }

    pub async fn desktop_host(&self, apply: impl FnMut(Action) -> Result<()>) -> Result<()> {
        self.desktop_host_observed(apply, |_| {}).await
    }

    /// Report validated lease renewals separately from OS input (true for relative motion).
    pub async fn desktop_host_observed(
        &self,
        apply: impl FnMut(Action) -> Result<()>,
        lease: impl FnMut(bool),
    ) -> Result<()> {
        self.offer_desktop().await?;
        self.read_actions(apply, lease).await
    }

    async fn offer_desktop(&self) -> Result<()> {
        self.uni(OFFER).await?;
        self.uni(b"RM01").await
    }

    /// IE01 is optional. A legacy or slow viewer must never stall reliable input.
    pub async fn desktop_host_with_status(
        &self,
        status: tokio::sync::watch::Receiver<u8>,
        apply: impl FnMut(Action) -> Result<()>,
        lease: impl FnMut(bool),
    ) -> Result<()> {
        self.offer_desktop().await?;
        let actions = self.read_actions(apply, lease);
        tokio::pin!(actions);
        tokio::select! {
            result=&mut actions=>result,
            _=self.write_status(status)=>actions.await,
        }
    }

    async fn write_status(&self, mut status: tokio::sync::watch::Receiver<u8>) -> Result<()> {
        let mut tx = self.conn.open_uni().await?;
        tx.write_all(b"IE01").await?;
        loop {
            let mask = *status.borrow_and_update();
            tx.write_all(&[mask]).await?;
            if status.changed().await.is_err() {
                tx.finish()?;
                return Ok(());
            }
        }
    }
    /// Only call after receiving RM01. Opaque, bounded snapshots, no input values.
    pub async fn read_input_status(&self, mut publish: impl FnMut(u8)) -> Result<()> {
        let mut rx = self.conn.accept_uni().await?;
        let mut magic = [0; 4];
        rx.read_exact(&mut magic).await?;
        ensure!(&magic == b"IE01", "invalid input status offer");
        let mut mask = [0];
        loop {
            rx.read_exact(&mut mask).await?;
            ensure!(mask[0] & 0xc0 == 0, "invalid input status flags");
            publish(mask[0]);
        }
    }

    async fn read_actions(
        &self,
        mut apply: impl FnMut(Action) -> Result<()>,
        mut lease: impl FnMut(bool),
    ) -> Result<()> {
        let mut pointer = Pointer::default();
        let mut active = false;
        let mut deadline = Instant::now();
        loop {
            // Keep the same ordered stream read alive while datagrams arrive.
            let receive = async {
                self.conn
                    .accept_uni()
                    .await?
                    .read_to_end(10)
                    .await
                    .map_err(anyhow::Error::from)
            };
            tokio::pin!(receive);
            let data = loop {
                tokio::select! {
                    biased;
                    _=tokio::time::sleep_until(deadline), if active=>anyhow::bail!("control lease expired"),
                    data=&mut receive=>break data?,
                    packet=self.conn.read_datagram()=>{
                        let (h,b)=DatagramHeader::parse(packet?)?;
                        ensure!(h.kind==Kind::MouseMove && (b.len()==4 || (b.len()==5 && b[4]==1)),"invalid pointer");
                        if active && !self.disconnected() && (b.len()==5)==pointer.totals.is_some() {
                            if let Some(motion)=pointer.update(h.frame_id,u16::from_be_bytes([b[0],b[1]]),u16::from_be_bytes([b[2],b[3]])){
                                apply(motion)?;
                            }
                        }
                    }
                }
            };
            ensure!(!self.disconnected(), "desktop session closed");
            ensure!(data.len() >= 5, "short desktop record");
            let seq = u32::from_be_bytes(data[..4].try_into()?);
            let action = Action::decode(&data[4..])?;
            match action {
                Action::Heartbeat => {
                    ensure!(
                        !active || pointer.totals.is_none(),
                        "mode change requires release"
                    );
                    if !active {
                        pointer = Pointer {
                            latest: seq,
                            totals: None,
                        };
                    }
                    active = true;
                    deadline = Instant::now() + Duration::from_secs(2);
                    lease(false);
                }
                Action::RelativeLease(x, y) => {
                    if !active {
                        pointer = Pointer {
                            latest: seq,
                            totals: Some((x, y)),
                        };
                    } else {
                        ensure!(pointer.totals.is_some(), "mode change requires release");
                        if let Some(delta) = pointer.update(seq, x, y) {
                            apply(delta)?;
                        }
                    }
                    active = true;
                    deadline = Instant::now() + Duration::from_secs(2);
                    lease(true);
                }
                Action::RelativeButton(b, down, x, y) => {
                    ensure!(active && pointer.totals.is_some(), "relative mode required");
                    if let Some(delta) = pointer.update(seq, x, y) {
                        apply(delta)?;
                    }
                    apply(Action::Event(InputEvent::MouseButton { button: b, down }))?;
                }
                Action::Release => {
                    active = false;
                    apply(action)?;
                }
                _ => {
                    ensure!(active, "control disabled");
                    if matches!(action, Action::Button(..)) {
                        ensure!(pointer.totals.is_none(), "absolute mode required");
                        pointer.latest = pointer.latest.max(seq);
                    }
                    apply(action)?;
                }
            }
        }
    }
}
