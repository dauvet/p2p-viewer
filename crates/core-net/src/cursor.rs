//! One optional host-initiated QUIC stream. Coalesce positions before writing,
//! and retain the shape with the position so coalescing cannot lose an update.
use super::Session;
use anyhow::{ensure, Result};
use std::sync::Arc;
use tokio::sync::watch;

#[derive(Clone, Default)]
pub struct Cursor {
    pub x: i32,
    pub y: i32,
    pub screen: [u32; 2],
    pub shape: Option<Arc<Shape>>,
}

pub struct Shape {
    pub width: u32,
    pub height: u32,
    pub masked: bool,
    pub bgra: Vec<u8>,
}

const MAGIC: &[u8; 4] = b"CU01";
pub const MAX_SIDE: u32 = 512;

fn size(w: u32, h: u32) -> Result<usize> {
    ensure!(
        (1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h),
        "bad cursor size"
    );
    Ok((w * h * 4) as usize)
}

impl Session {
    pub async fn send_cursor(&self, mut latest: watch::Receiver<Cursor>) -> Result<()> {
        let (mut tx, mut rx) = self.conn.open_bi().await?;
        tx.write_all(MAGIC).await?;
        let mut ack = [0; 4];
        rx.read_exact(&mut ack).await?;
        ensure!(&ack == MAGIC, "cursor acknowledgement");
        let mut previous: Option<Arc<Shape>> = None;
        loop {
            let c = latest.borrow_and_update().clone();
            let mut header = [0u8; 25];
            let mut pixels = None;
            if let Some(shape) = &c.shape {
                header[0] = 1;
                header[1..5].copy_from_slice(&c.x.to_be_bytes());
                header[5..9].copy_from_slice(&c.y.to_be_bytes());
                header[9..13].copy_from_slice(&c.screen[0].to_be_bytes());
                header[13..17].copy_from_slice(&c.screen[1].to_be_bytes());
                if !previous.as_ref().is_some_and(|old| Arc::ptr_eq(old, shape)) {
                    ensure!(
                        shape.bgra.len() == size(shape.width, shape.height)?,
                        "bad cursor pixels"
                    );
                    header[0] = if shape.masked { 3 } else { 2 };
                    header[17..21].copy_from_slice(&shape.width.to_be_bytes());
                    header[21..25].copy_from_slice(&shape.height.to_be_bytes());
                    pixels = Some(&shape.bgra);
                    previous = Some(shape.clone());
                }
            }
            tx.write_all(&header).await?;
            if let Some(data) = pixels {
                tx.write_all(data).await?;
            }
            if latest.changed().await.is_err() {
                tx.finish()?;
                return Ok(());
            }
        }
    }

    pub async fn receive_cursor(&self, mut publish: impl FnMut(Cursor)) -> Result<()> {
        let (mut tx, mut rx) = self.conn.accept_bi().await?;
        let mut magic = [0; 4];
        rx.read_exact(&mut magic).await?;
        ensure!(&magic == MAGIC, "cursor offer");
        tx.write_all(MAGIC).await?;
        tx.finish()?;
        let mut shape = None;
        loop {
            let mut h = [0; 25];
            rx.read_exact(&mut h).await?;
            if h[0] == 0 {
                publish(Cursor::default());
                continue;
            }
            let word = |i: usize| u32::from_be_bytes(h[i..i + 4].try_into().unwrap());
            let screen = [word(9), word(13)];
            ensure!(
                h[0] <= 3 && screen.iter().all(|v| (1..=65536).contains(v)),
                "invalid cursor header"
            );
            if h[0] >= 2 {
                let (width, height) = (word(17), word(21));
                let mut bgra = vec![0; size(width, height)?];
                rx.read_exact(&mut bgra).await?;
                shape = Some(Arc::new(Shape {
                    width,
                    height,
                    masked: h[0] == 3,
                    bgra,
                }));
            }
            ensure!(shape.is_some(), "cursor missing shape");
            publish(Cursor {
                x: word(1) as i32,
                y: word(5) as i32,
                screen,
                shape: shape.clone(),
            });
        }
    }
}

#[test]
fn cursor_bounds_before_allocation() {
    assert_eq!(size(512, 512).unwrap(), 1048576);
    assert!(size(u32::MAX, 2).is_err());
    assert!(size(1, 0).is_err());
}
