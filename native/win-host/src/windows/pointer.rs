use super::{c_void, hw_stats, Arc, Session};
use core_net::cursor::{Cursor, Shape, MAX_SIDE};
use tokio::sync::watch;

#[repr(C)]
#[derive(Default)]
struct Raw {
    x: i32,
    y: i32,
    visible: u32,
    kind: u32,
    width: u32,
    height: u32,
    pitch: u32,
    length: u32,
    pixels: *const u8,
}
extern "C" {
    fn hw_track_pointer(ctx: *mut c_void);
    fn hw_pointer(ctx: *const c_void, out: *mut Raw) -> i32;
}

// Convert the two stacked monochrome planes to masked BGRA. Alpha 255
// means XOR with the desktop, alpha 0 replaces the desktop pixel.
fn normalize(raw: &Raw, data: &[u8]) -> Option<Shape> {
    let mono = raw.kind == 1;
    let width = raw.width;
    let height = if mono { raw.height / 2 } else { raw.height };
    if !matches!(raw.kind, 1 | 2 | 4)
        || (mono && raw.height & 1 != 0)
        || !(1..=MAX_SIDE).contains(&width)
        || !(1..=MAX_SIDE).contains(&height)
    {
        return None;
    }
    let stride = raw.pitch as usize;
    let min = if mono { width.div_ceil(8) } else { width * 4 };
    if raw.pitch < min || stride.checked_mul(raw.height as usize)? > data.len() {
        return None;
    }
    let mut bgra = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height as usize {
        let row = y * stride;
        if mono {
            for x in 0..width as usize {
                let mask = 0x80 >> (x % 8);
                let bit = |offset: usize| {
                    if data[row + offset + x / 8] & mask == 0 {
                        0
                    } else {
                        255
                    }
                };
                let xor = bit(height as usize * stride);
                bgra.extend_from_slice(&[xor, xor, xor, bit(0)]);
            }
        } else {
            bgra.extend_from_slice(&data[row..row + min as usize]);
        }
    }
    Some(Shape {
        width,
        height,
        masked: raw.kind != 2,
        bgra,
    })
}

pub(super) struct Tracker {
    tx: watch::Sender<Cursor>,
    shape: Option<Arc<Shape>>,
    screen: [u32; 2],
}

impl Tracker {
    pub(super) fn start(ctx: *mut c_void, peer: Arc<Session>) -> Self {
        let (tx, rx) = watch::channel(Cursor::default());
        tokio::spawn(async move {
            if let Err(e) = peer.send_cursor(rx).await {
                if !peer.disconnected() {
                    eprintln!("Cursor stream ended: {e}");
                }
            }
        });
        let mut tracker = Self {
            tx,
            shape: None,
            screen: [0; 2],
        };
        tracker.enable(ctx);
        tracker
    }
    pub(super) fn enable(&mut self, ctx: *mut c_void) {
        let stats = unsafe {
            hw_track_pointer(ctx);
            hw_stats(ctx)
        };
        self.screen = [stats.width, stats.height];
    }
    pub(super) fn reset(&mut self) {
        self.shape = None;
        self.tx.send_replace(Cursor::default());
    }
    pub(super) fn poll(&mut self, ctx: *mut c_void) {
        let mut raw = Raw::default();
        if unsafe { hw_pointer(ctx, &mut raw) } == 0 {
            return;
        }
        if raw.kind != 0 {
            let data = if raw.pixels.is_null() || raw.length == 0 {
                &[][..]
            } else {
                // Borrow only until the next acquire. normalize owns its copy.
                unsafe { std::slice::from_raw_parts(raw.pixels, raw.length as usize) }
            };
            self.shape = normalize(&raw, data).map(Arc::new);
            if self.shape.is_none() {
                eprintln!("DXGI cursor shape unavailable");
            }
        }
        if raw.visible == 0 && self.tx.borrow().shape.is_none() {
            return;
        }
        self.tx.send_replace(Cursor {
            x: raw.x,
            y: raw.y,
            screen: self.screen,
            shape: if raw.visible != 0 {
                self.shape.clone()
            } else {
                None
            },
        });
    }
}

#[test]
fn mono_transparent_invert_black_white_with_padding() {
    let raw = Raw {
        kind: 1,
        width: 4,
        height: 2,
        pitch: 2,
        ..Default::default()
    };
    let shape = normalize(&raw, &[0xc0, 0xff, 0x50, 0xff]).unwrap();
    assert!(shape.masked);
    assert_eq!(shape.height, 1);
    assert_eq!(
        shape.bgra,
        [0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 0, 255, 255, 255, 0]
    );
}

#[test]
fn color_pitch_and_malformed_buffers() {
    let mut raw = Raw {
        kind: 2,
        width: 1,
        height: 2,
        pitch: 5,
        ..Default::default()
    };
    let data = [1, 2, 3, 4, 0, 5, 6, 7, 8, 0];
    let shape = normalize(&raw, &data).unwrap();
    assert!(!shape.masked);
    assert_eq!(shape.bgra, [1, 2, 3, 4, 5, 6, 7, 8]);
    raw.kind = 4;
    assert!(normalize(&raw, &data).unwrap().masked);
    assert!(normalize(&raw, &data[..8]).is_none());
    raw.pitch = 3;
    assert!(normalize(&raw, &data).is_none());
}
