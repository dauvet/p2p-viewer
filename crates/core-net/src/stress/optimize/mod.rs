use super::*;
mod input;
pub(crate) mod link;
pub use input::Event;
use input::{Arrivals, KEY_HZ};
pub use link::Link;
use quinn::Connection;

pub(crate) const MAGIC: &[u8; 4] = b"OP12";

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[repr(u8)]
pub enum Pacing {
    Burst,
    Group32,
    Group16,
    Group8,
    Adaptive,
}
impl Pacing {
    pub const ALL: [Self; 5] = [
        Self::Burst,
        Self::Group32,
        Self::Group16,
        Self::Group8,
        Self::Adaptive,
    ];
    pub(super) fn plan(self, backlog: usize, wire: usize) -> (usize, f64) {
        match self {
            Self::Burst => (0, 0.0),
            Self::Group32 => (32, 0.4),
            Self::Group16 => (16, 0.4),
            Self::Group8 => (8, 0.4),
            Self::Adaptive if backlog > wire / 2 => (8, 0.55),
            Self::Adaptive if backlog > 0 => (16, 0.4),
            Self::Adaptive => (32, 0.25),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Trial {
    pub case: Case,
    pub pacing: Pacing,
    pub dual: bool,
    pub mouse_hz: u32,
}

#[derive(Debug, Serialize)]
pub struct Measurement {
    pub trial: Trial,
    pub sender: SenderStats,
    pub receiver: ReceiverStats,
    pub client_resources: Resources,
    #[serde(skip)]
    pub mouse: Vec<Event>,
    #[serde(skip)]
    pub keyboard: Vec<Event>,
}

pub(crate) async fn serve(
    primary: &Session,
    side: &Connection,
    req: &[u8],
    mut tx: quinn::SendStream,
) -> Result<()> {
    ensure!(req.len() == 9 && req[8] <= 1, "invalid OP12 parameters");
    let case = Case::new(req[4], req[5], 60, req[6])?;
    let pacing = *Pacing::ALL.get(req[7] as usize).context("unknown pacing")?;
    let input = if req[8] == 1 { side } else { &primary.conn };
    #[cfg(windows)]
    let _timer = resources::Timer::start();
    tx.write_all(MAGIC).await?;
    let start = Instant::now();
    let media = async {
        let stats = generate(primary, case, start, pacing).await?;
        tx.write_all(&serde_json::to_vec(&stats)?).await?;
        tx.finish()?;
        sleep_until(start + case.duration() + DRAIN).await;
        Ok(())
    };
    tokio::select! {
        biased;
        result=input::echo(input)=>result,
        result=media=>result,
        _=primary.conn.closed()=>anyhow::bail!("primary session closed"),
    }
}

impl Link<'_> {
    pub async fn measure(&self, trial: Trial) -> Result<Measurement> {
        let Trial {
            case,
            pacing,
            dual,
            mouse_hz,
        } = trial;
        let case = Case::new(case.id, case.mbps, case.fps, case.seconds)?;
        ensure!(
            case.fps == 60 && matches!(mouse_hz, 125 | 500 | 1000),
            "invalid OP12 workload"
        );
        let mut rx = timeout(SETUP, async {
            let (mut tx, mut rx) = self.primary.conn.open_bi().await?;
            tx.write_all(MAGIC).await?;
            tx.write_all(&[case.id, case.mbps, case.seconds, pacing as u8, dual as u8])
                .await?;
            tx.finish()?;
            let mut ack = [0; 4];
            rx.read_exact(&mut ack).await?;
            ensure!(&ack == MAGIC, "expected OP12");
            Ok::<_, anyhow::Error>(rx)
        })
        .await??;
        #[cfg(windows)]
        let _timer = resources::Timer::start();
        let start = Instant::now();
        let end = start + case.duration() + DRAIN;
        let c = if dual { &self.side } else { &self.primary.conn };
        let mut mouse = Arrivals::new(case, mouse_hz);
        let mut keys = Arrivals::new(case, KEY_HZ);
        let media = async {
            if dual {
                let (received, _) = tokio::try_join!(
                    collect(self.primary, case, end, |_, _| {}),
                    mouse.receive(c, end, false)
                )?;
                Ok::<_, anyhow::Error>(received)
            } else {
                collect(self.primary, case, end, |data, now| mouse.mouse(data, now)).await
            }
        };
        let cpu = async {
            let meter = Meter::start();
            sleep_until(start + case.duration()).await;
            Ok::<_, anyhow::Error>(meter.finish())
        };
        let (receiver, mouse_sent, key_sent, _, client_resources) = tokio::try_join!(
            media,
            input::send_mouse(c, case, start, mouse_hz),
            input::send_keys(c, case, start),
            keys.receive(c, end, true),
            cpu
        )?;
        let sender: SenderStats =
            serde_json::from_slice(&timeout(SETUP, rx.read_to_end(4096)).await??)?;
        ensure!(
            sender.queued_frames as u64
                + sender.partial_frames as u64
                + sender.skipped_late as u64
                + sender.skipped_backpressure as u64
                == case.frames() as u64,
            "invalid frame totals"
        );
        Ok(Measurement {
            trial,
            sender,
            receiver,
            client_resources,
            mouse: input::events(mouse_sent, mouse, start, mouse_hz),
            keyboard: input::events(key_sent, keys, start, KEY_HZ),
        })
    }
}
