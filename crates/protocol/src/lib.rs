//! Phase 1 wire primitives. Multi-byte values use network byte order.
use bytes::{Buf, BufMut, Bytes, BytesMut};

pub const HEADER: usize = 12;
pub const MTU: usize = 1200;
pub const KEYFRAME: u8 = 1;
pub const H265: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Video = 1,
    Audio,
    MouseMove,
    PingPong,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DatagramHeader {
    pub kind: Kind,
    pub frame_id: u32,
    pub chunk_idx: u16,
    pub total_chunks: u16,
    pub flags: u8,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid datagram size, header or chunk metadata")]
pub struct InvalidPacket;

impl DatagramHeader {
    fn validate(&self, size: usize) -> Result<(), InvalidPacket> {
        if !(HEADER..=MTU).contains(&size)
            || self.chunk_idx >= self.total_chunks
            || self.flags & !(KEYFRAME | H265) != 0
            || (self.kind != Kind::Video && (self.flags != 0 || self.total_chunks != 1))
            || (self.kind == Kind::Video && size == HEADER)
        {
            return Err(InvalidPacket);
        }
        Ok(())
    }

    pub fn encode(self, payload: &[u8]) -> Result<Bytes, InvalidPacket> {
        self.validate(HEADER + payload.len())?;
        let mut out = BytesMut::with_capacity(HEADER + payload.len());
        out.put_u8(self.kind as u8);
        out.put_u32(self.frame_id);
        out.put_u16(self.chunk_idx);
        out.put_u16(self.total_chunks);
        out.put_u8(self.flags);
        out.put_u16(0);
        out.extend_from_slice(payload);
        Ok(out.freeze())
    }
    pub fn parse(mut packet: Bytes) -> Result<(Self, Bytes), InvalidPacket> {
        let size = packet.len();
        if size < HEADER {
            return Err(InvalidPacket);
        }
        let kind = match packet.get_u8() {
            1 => Kind::Video,
            2 => Kind::Audio,
            3 => Kind::MouseMove,
            4 => Kind::PingPong,
            _ => return Err(InvalidPacket),
        };
        let h = Self {
            kind,
            frame_id: packet.get_u32(),
            chunk_idx: packet.get_u16(),
            total_chunks: packet.get_u16(),
            flags: packet.get_u8(),
        };
        if packet.get_u16() != 0 {
            return Err(InvalidPacket);
        }
        h.validate(size)?;
        Ok((h, packet))
    }
    pub fn ping(id: u32) -> Self {
        Self {
            kind: Kind::PingPong,
            frame_id: id,
            chunk_idx: 0,
            total_chunks: 1,
            flags: 0,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum MouseMove {
    Absolute { x: u16, y: u16 },
    Relative { dx: i32, dy: i32 },
}
#[derive(Debug, PartialEq, Eq)]
pub enum InputEvent {
    Key { scan_code: u16, down: bool },
    MouseButton { button: u8, down: bool },
    MouseWheel { delta: i32 },
}
impl InputEvent {
    pub fn encode(&self) -> Bytes {
        let mut b = BytesMut::with_capacity(5);
        match *self {
            Self::Key { scan_code, down } => {
                b.put_u8(if down { 1 } else { 2 });
                b.put_u16(scan_code)
            }
            Self::MouseButton { button, down } => {
                b.put_u8(if down { 3 } else { 4 });
                b.put_u8(button)
            }
            Self::MouseWheel { delta } => {
                b.put_u8(5);
                b.put_i32(delta)
            }
        }
        b.freeze()
    }
    pub fn decode(b: &[u8]) -> Result<Self, InvalidPacket> {
        Ok(match b {
            [op @ (1 | 2), a, b] => Self::Key {
                scan_code: u16::from_be_bytes([*a, *b]),
                down: *op == 1,
            },
            [op @ (3 | 4), button] => Self::MouseButton {
                button: *button,
                down: *op == 3,
            },
            [5, a, b, c, d] => Self::MouseWheel {
                delta: i32::from_be_bytes([*a, *b, *c, *d]),
            },
            _ => return Err(InvalidPacket),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub version: u8,
    pub max_datagram: u16,
}
#[derive(PartialEq, Eq)]
pub enum ControlMessage {
    Capabilities(Capabilities),
    Pair([u8; 6]),
    PairResult(bool),
    RequestIDR,
    SwitchMonitor(u16),
    Clipboard { image: bool, data: Bytes },
}

impl ControlMessage {
    pub fn encode(&self) -> Result<Bytes, InvalidPacket> {
        let mut b = BytesMut::new();
        match self {
            Self::Capabilities(c) => {
                b.put_u8(1);
                b.put_u8(c.version);
                b.put_u16(c.max_datagram)
            }
            Self::Pair(pin) if pin.iter().all(u8::is_ascii_digit) => {
                b.put_u8(2);
                b.extend_from_slice(pin)
            }
            Self::PairResult(ok) => {
                b.put_u8(3);
                b.put_u8(*ok as u8)
            }
            Self::RequestIDR => b.put_u8(4),
            Self::SwitchMonitor(id) => {
                b.put_u8(5);
                b.put_u16(*id)
            }
            Self::Clipboard { image, data } if data.len() < 10_000_000 => {
                b.put_u8(if *image { 7 } else { 6 });
                b.extend_from_slice(data)
            }
            _ => return Err(InvalidPacket),
        }
        Ok(b.freeze())
    }
    pub fn decode(b: &[u8]) -> Result<Self, InvalidPacket> {
        Ok(match b {
            [1, v, a, b] => Self::Capabilities(Capabilities {
                version: *v,
                max_datagram: u16::from_be_bytes([*a, *b]),
            }),
            [2, pin @ ..] if pin.len() == 6 && pin.iter().all(u8::is_ascii_digit) => {
                Self::Pair(pin.try_into().unwrap())
            }
            [3, ok @ 0..=1] => Self::PairResult(*ok == 1),
            [4] => Self::RequestIDR,
            [5, a, b] => Self::SwitchMonitor(u16::from_be_bytes([*a, *b])),
            [op @ (6 | 7), data @ ..] if data.len() < 10_000_000 => Self::Clipboard {
                image: *op == 7,
                data: Bytes::copy_from_slice(data),
            },
            _ => return Err(InvalidPacket),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn golden_header() {
        let h = DatagramHeader {
            kind: Kind::Video,
            frame_id: 0x01020304,
            chunk_idx: 1,
            total_chunks: 2,
            flags: 3,
        };
        let p = h.encode(&[42]).unwrap();
        assert_eq!(&p[..], &[1, 1, 2, 3, 4, 0, 1, 0, 2, 3, 0, 0, 42]);
        assert_eq!(
            DatagramHeader::parse(p).unwrap(),
            (h, Bytes::from_static(&[42]))
        );
        for i in [0, 5, 7, 9, 11] {
            let mut p = h.encode(&[42]).unwrap().to_vec();
            p[i] = 255;
            if i == 7 {
                p[7] = 0;
                p[8] = 0;
            }
            assert!(DatagramHeader::parse(p.into()).is_err());
        }
        assert!(h.encode(&[0; 1189]).is_err());
        assert!(DatagramHeader::parse(Bytes::new()).is_err());
    }
    #[test]
    fn streams() {
        for e in [
            InputEvent::Key {
                scan_code: 0xe01d,
                down: false,
            },
            InputEvent::MouseButton {
                button: 1,
                down: true,
            },
            InputEvent::MouseWheel { delta: -120 },
        ] {
            assert_eq!(InputEvent::decode(&e.encode()).unwrap(), e);
        }
        for m in [
            ControlMessage::Pair(*b"000042"),
            ControlMessage::RequestIDR,
            ControlMessage::PairResult(false),
        ] {
            assert!(ControlMessage::decode(&m.encode().unwrap()).unwrap() == m);
        }
        assert!(ControlMessage::decode(b"\x02abcdef").is_err());
    }
}
