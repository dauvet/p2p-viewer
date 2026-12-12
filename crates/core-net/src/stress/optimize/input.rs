use super::*;
use bytes::Bytes;
use quinn::Connection;

pub(super) const KEY_HZ: u32 = 50;
pub(super) fn mouse_id(packet: &[u8]) -> Option<u32> {
    if packet.len() != 20
        || packet[0] != Kind::MouseMove as u8
        || packet[5..12] != [0, 0, 0, 1, 0, 0, 0]
    {
        return None;
    }
    Some(u32::from_be_bytes(packet[1..5].try_into().ok()?))
}

async fn echo_mouse(c: &Connection) -> Result<()> {
    loop {
        let data = c.read_datagram().await?;
        if mouse_id(&data).is_some() {
            c.send_datagram(data)?;
        }
    }
}
async fn echo_keys(c: &Connection) -> Result<()> {
    loop {
        let data = c.accept_uni().await?.read_to_end(7).await?;
        ensure!(
            data.len() == 7 && matches!(InputEvent::decode(&data[4..])?, InputEvent::Key { .. }),
            "invalid key probe"
        );
        send_key(c, &data).await?;
    }
}
pub(super) async fn echo(c: &Connection) -> Result<()> {
    tokio::select! {
        result=echo_keys(c)=>result,
        result=echo_mouse(c)=>result,
    }
}
async fn send_key(c: &Connection, data: &[u8]) -> Result<()> {
    let mut stream = c.open_uni().await?;
    stream.set_priority(10)?;
    stream.write_all(data).await?;
    stream.finish()?;
    Ok(())
}

pub(super) struct Arrivals {
    base: u32,
    pub times: Vec<Option<Instant>>,
}
impl Arrivals {
    pub fn new(case: Case, hz: u32) -> Self {
        Self {
            base: case.base(),
            times: vec![None; case.seconds as usize * hz as usize],
        }
    }
    fn record(&mut self, id: u32, now: Instant) {
        if let Some(slot) = self.times.get_mut(id.wrapping_sub(self.base) as usize) {
            slot.get_or_insert(now);
        }
    }
    pub fn mouse(&mut self, data: &[u8], now: Instant) {
        if let Some(id) = mouse_id(data) {
            self.record(id, now)
        }
    }
    pub async fn receive(&mut self, c: &Connection, end: Instant, keys: bool) -> Result<()> {
        let read = async {
            while Instant::now() < end {
                if keys {
                    let data = c.accept_uni().await?.read_to_end(7).await?;
                    ensure!(data.len() == 7, "bad input reply");
                    let id = u32::from_be_bytes(data[..4].try_into()?);
                    if data[4..] == key_probe(id)[4..] {
                        self.record(id, Instant::now())
                    }
                } else {
                    let packet = c.read_datagram().await?;
                    self.mouse(&packet, Instant::now());
                }
            }
            Ok::<_, anyhow::Error>(())
        };
        timeout_at(end, read).await.unwrap_or(Ok(()))
    }
}

fn key_probe(id: u32) -> [u8; 7] {
    let mut packet = [0; 7];
    packet[..4].copy_from_slice(&id.to_be_bytes());
    packet[4..].copy_from_slice(
        &InputEvent::Key {
            scan_code: 30,
            down: id.is_multiple_of(2),
        }
        .encode(),
    );
    packet
}
fn mouse_probe(id: u32) -> Result<Bytes> {
    Ok(DatagramHeader {
        kind: Kind::MouseMove,
        ..DatagramHeader::ping(id)
    }
    .encode(&[0, 0, 0, 1, 0, 0, 0, 1])?)
}

fn offset(seq: usize, hz: u32) -> Duration {
    Duration::from_nanos(seq as u64 * 1_000_000_000 / hz as u64)
}

// The millisecond resolution of an async timer can batch 1 kHz samples.
// Use a dedicated sleeping worker with an absolute deadline per event.
pub(super) async fn send_mouse(
    c: &Connection,
    case: Case,
    start: Instant,
    hz: u32,
) -> Result<Vec<Option<Instant>>> {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    struct Cancel(Arc<AtomicBool>);
    impl Drop for Cancel {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let flag = Arc::new(AtomicBool::new(false));
    let _cancel = Cancel(flag.clone());
    let c = c.clone();
    tokio::task::spawn_blocking(move || {
        let mut times = vec![None; case.seconds as usize * hz as usize];
        for (i, slot) in times.iter_mut().enumerate() {
            let packet = mouse_probe(case.base() + i as u32)?;
            let due = start + offset(i, hz);
            let wait = due.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                std::thread::sleep(wait)
            }
            if flag.load(Ordering::Relaxed) {
                break;
            }
            let now = Instant::now();
            if now >= start + offset(i + 1, hz) {
                continue;
            }
            c.send_datagram(packet)?;
            *slot = Some(now);
        }
        Ok(times)
    })
    .await?
}

pub(super) async fn send_keys(
    c: &Connection,
    case: Case,
    start: Instant,
) -> Result<Vec<Option<Instant>>> {
    let mut times = vec![None; case.seconds as usize * KEY_HZ as usize];
    for (i, slot) in times.iter_mut().enumerate() {
        let due = start + offset(i, KEY_HZ);
        if due > Instant::now() {
            sleep_until(due).await
        }
        let now = Instant::now();
        if now >= start + offset(i + 1, KEY_HZ) {
            continue;
        }
        let packet = key_probe(case.base() + i as u32);
        match timeout_at(start + case.duration(), send_key(c, &packet)).await {
            Ok(result) => result?,
            Err(_) => break,
        }
        *slot = Some(now)
    }
    Ok(times)
}

#[derive(Serialize, Debug)]
pub struct Event {
    pub status: &'static str,
    pub schedule_lag_ms: Option<f64>,
    pub rtt_ms: Option<f64>,
}

pub(super) fn events(
    sent: Vec<Option<Instant>>,
    arrivals: Arrivals,
    start: Instant,
    hz: u32,
) -> Vec<Event> {
    sent.into_iter()
        .zip(arrivals.times)
        .enumerate()
        .map(|(i, (at, reply))| {
            let lag = at.map(|t| {
                t.saturating_duration_since(start + offset(i, hz))
                    .as_secs_f64()
                    * 1000.0
            });
            let rtt = at.zip(reply).and_then(|(a, b)| b.checked_duration_since(a));
            let status = match (at, rtt) {
                (None, _) => "skipped",
                (_, None) => "missing",
                (_, Some(d)) if d >= PROBE_TIMEOUT => "late",
                _ => "ok",
            };
            Event {
                status,
                schedule_lag_ms: lag,
                rtt_ms: rtt.map(|t| t.as_secs_f64() * 1000.0),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mouse_match_is_case_scoped_and_first_reply_wins() {
        let case = Case::new(2, 50, 60, 1).unwrap();
        let mut a = Arrivals::new(case, 125);
        let now = Instant::now();
        a.mouse(&mouse_probe(case.base() - 1).unwrap(), now);
        a.mouse(&mouse_probe(case.base() + 125).unwrap(), now);
        a.mouse(&[3; 4], now);
        assert!(a.times.iter().all(Option::is_none));
        let packet = mouse_probe(case.base() + 1).unwrap();
        a.mouse(&packet, now);
        a.mouse(&packet, now + Duration::from_millis(5));
        assert_eq!(a.times[1], Some(now));
        assert_eq!(offset(1000, 1000), Duration::from_secs(1));
    }
    #[test]
    fn split_skips_late_and_missing() {
        let t = Instant::now();
        let a = Arrivals {
            base: 0,
            times: vec![
                None,
                None,
                Some(t + PROBE_TIMEOUT),
                Some(t + Duration::from_millis(5)),
            ],
        };
        let e = events(vec![None, Some(t), Some(t), Some(t)], a, t, 125);
        assert_eq!(
            e.iter().map(|x| x.status).collect::<Vec<_>>(),
            ["skipped", "missing", "late", "ok"]
        );
        assert_eq!(e[3].rtt_ms, Some(5.));
    }
}
