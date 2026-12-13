use bytes::Bytes;
use protocol::{DatagramHeader, InvalidPacket, Kind, HEADER, MTU};

// Keep at most one frame per receiver, including when the sender stalls.
const MAX_CHUNKS: usize = 8192;

pub fn packetize(
    data: &[u8],
    id: u32,
    flags: u8,
    limit: usize,
) -> Result<impl Iterator<Item = Bytes> + '_, InvalidPacket> {
    let budget = limit.min(MTU).saturating_sub(HEADER);
    if budget == 0 || data.is_empty() || data.len().div_ceil(budget) > MAX_CHUNKS || flags & !3 != 0
    {
        return Err(InvalidPacket);
    }
    let total_chunks = data.len().div_ceil(budget) as u16;
    Ok(data.chunks(budget).enumerate().map(move |(i, chunk)| {
        DatagramHeader {
            kind: Kind::Video,
            frame_id: id,
            chunk_idx: i as u16,
            total_chunks,
            flags,
        }
        .encode(chunk)
        .expect("validated video chunk")
    }))
}

#[derive(Debug)]
pub struct Frame {
    pub id: u32,
    pub flags: u8,
    pub chunks: Vec<Bytes>,
}

#[derive(Default, Debug)]
pub struct Update {
    pub frame: Option<Frame>,
    pub request_idr: bool,
}

#[derive(Default)]
pub struct Depacketizer {
    last: Option<u32>,
    flags: u8,
    chunks: Vec<Bytes>,
    missing: usize,
}

impl Depacketizer {
    /// A newer delta frame will signal a fresh gap if this IDR never completes.
    pub(crate) fn current_is_idr(&self) -> bool {
        self.flags & 1 != 0
    }

    pub fn push(&mut self, packet: Bytes) -> Result<Update, InvalidPacket> {
        let (h, payload) = DatagramHeader::parse(packet)?;
        let count = usize::from(h.total_chunks);
        if h.kind != Kind::Video || count > MAX_CHUNKS {
            return Err(InvalidPacket);
        }
        let mut update = Update::default();
        if let Some(last) = self.last {
            let diff = h.frame_id.wrapping_sub(last);
            if diff >= 1 << 31 || (diff == 0 && self.missing == 0) {
                return Ok(update);
            }
            if diff > 0 {
                update.request_idr = self.missing != 0 || diff > 1;
            }
        }
        if self.last != Some(h.frame_id) {
            self.last = Some(h.frame_id);
            self.chunks = vec![Bytes::new(); count];
            self.missing = count;
            self.flags = h.flags;
        }
        if self.flags != h.flags || self.chunks.len() != count {
            return Err(InvalidPacket);
        }
        let slot = &mut self.chunks[h.chunk_idx as usize];
        if slot.is_empty() {
            *slot = payload;
            self.missing -= 1;
        }
        if self.missing == 0 {
            update.frame = Some(Frame {
                id: h.frame_id,
                flags: h.flags,
                chunks: std::mem::take(&mut self.chunks),
            });
        }
        Ok(update)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn incomplete_recovery_rearms_refresh() {
        for codec in [0u8, 2] {
            let mut d = Depacketizer::default();
            let packet = |id, flags: u8| {
                packetize(&[9; 1200], id, codec | flags, 1100)
                    .unwrap()
                    .next()
                    .unwrap()
            };
            d.push(packet(1, 0)).unwrap();
            assert!(d.push(packet(3, 1)).unwrap().request_idr);
            assert!(d.current_is_idr());
            assert!(d.push(packet(4, 0)).unwrap().request_idr);
            assert!(!d.current_is_idr());
        }
    }

    #[test]
    fn reorder_duplicate_and_loss() {
        let data = vec![8; 2377];
        let packets: Vec<_> = packetize(&data, u32::MAX, 0, 1200).unwrap().collect();
        assert_eq!(packets.len(), 3);
        assert_eq!(packets[0].len(), 1200);
        let mut d = Depacketizer::default();
        for i in [2, 0, 2] {
            assert!(d.push(packets[i].clone()).unwrap().frame.is_none())
        }
        let frame = d.push(packets[1].clone()).unwrap().frame.unwrap();
        assert_eq!(frame.chunks.concat(), data);
        let next = |id| packetize(&data, id, 0, 1100).unwrap().next().unwrap();
        assert!(!d.push(next(0)).unwrap().request_idr);
        assert!(d.push(next(1)).unwrap().request_idr);
        assert!(!d.push(next(0)).unwrap().request_idr);
        assert!(d.push(next(3)).unwrap().request_idr);
        assert!(packetize(&data, 1, 0, HEADER).is_err());
    }
}
