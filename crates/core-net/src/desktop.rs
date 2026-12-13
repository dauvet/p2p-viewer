//! RC04 is offered only by an explicitly interactive, already paired host.
use crate::Session;
use anyhow::{ensure, Result};
use protocol::{DatagramHeader, InputEvent, Kind};
use tokio::time::{Duration, Instant};

const OFFER: &[u8] = b"RC04";

#[derive(Debug, PartialEq)]
pub enum Action {
    Move(u16, u16),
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
            Self::Release => vec![6],
            Self::Heartbeat => vec![7],
            Self::Move(..) => unreachable!(),
        }
    }
    fn decode(data: &[u8]) -> Result<Self> {
        Ok(match data {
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

impl Session {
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
    pub async fn desktop_send(&self, seq: u32, action: Action) -> Result<()> {
        if let Action::Move(x, y) = action {
            let h = DatagramHeader {
                kind: Kind::MouseMove,
                ..DatagramHeader::ping(seq)
            };
            self.conn
                .send_datagram(h.encode(&[x.to_be_bytes(), y.to_be_bytes()].concat())?)?;
        } else {
            let mut bytes = seq.to_be_bytes().to_vec();
            bytes.extend(action.encode());
            self.uni(&bytes).await?;
        }
        Ok(())
    }

    pub async fn desktop_host(&self, mut apply: impl FnMut(Action) -> Result<()>) -> Result<()> {
        self.uni(OFFER).await?;
        let mut latest = 0;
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
                        ensure!(h.kind==Kind::MouseMove && b.len()==4,"invalid pointer");
                        if active && !self.disconnected() && h.frame_id>latest {
                            latest=h.frame_id;
                            apply(Action::Move(u16::from_be_bytes([b[0],b[1]]),u16::from_be_bytes([b[2],b[3]])))?;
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
                    if !active {
                        latest = seq;
                    }
                    active = true;
                    deadline = Instant::now() + Duration::from_secs(2);
                }
                Action::Release => {
                    active = false;
                    apply(action)?;
                }
                _ => {
                    ensure!(active, "control disabled");
                    latest = latest.max(seq);
                    apply(action)?;
                }
            }
        }
    }
}
