use super::*;
use crate::identity;
use quinn::{Connection, Endpoint, Incoming};
use std::sync::Mutex;
use tokio::sync::oneshot;

pub(crate) const LINK: &[u8; 4] = b"LK12";
pub(crate) type Pending = Mutex<Option<oneshot::Sender<Incoming>>>;

// Derive a proof bound to both TLS handshakes. A different QUIC connection
// cannot reuse the same proof, even when it originates at the same address.
fn proof(primary: &Connection, side: &Connection) -> Result<[u8; 32]> {
    let mut context = [0; 32];
    let mut result = [0; 32];
    side.export_keying_material(&mut context, b"EXPORTER-p2pv-side", &[])
        .map_err(|_| anyhow::anyhow!("side channel binding failed"))?;
    primary
        .export_keying_material(&mut result, b"EXPORTER-p2pv-bind", &context)
        .map_err(|_| anyhow::anyhow!("paired channel binding failed"))?;
    Ok(result)
}
pub(crate) async fn accept(
    primary: &Session,
    slot: &Pending,
    mut ready: quinn::SendStream,
) -> Result<Connection> {
    let (tx, rx) = oneshot::channel();
    *slot.lock().unwrap() = Some(tx);
    let result = timeout(SETUP, async {
        ready.write_all(LINK).await?;
        ready.finish()?;
        let incoming = rx.await?;
        verify(primary, incoming).await
    })
    .await;
    slot.lock().unwrap().take();
    result.context("input connection timeout")?
}

pub struct Link<'a> {
    pub(super) primary: &'a Session,
    pub(crate) side: Connection,
}
impl Drop for Link<'_> {
    fn drop(&mut self) {
        self.side.close(0u32.into(), b"complete");
    }
}
impl<'a> Link<'a> {
    pub async fn open(primary: &'a Session, ep: &Endpoint) -> Result<Self> {
        timeout(SETUP, async {
            let c = &primary.conn;
            let (mut tx, mut rx) = c.open_bi().await?;
            tx.write_all(LINK).await?;
            tx.finish()?;
            ensure!(rx.read_to_end(4).await? == LINK, "expected LK12");
            let side = ep.connect(c.remote_address(), "p2pviewer.local")?.await?;
            ensure!(
                identity::peer(&side)? == identity::peer(c)?,
                "host identity changed"
            );
            let (mut tx, mut rx) = side.open_bi().await?;
            tx.write_all(&proof(c, &side)?).await?;
            tx.finish()?;
            ensure!(rx.read_to_end(4).await? == LINK, "side channel rejected");
            Ok::<_, anyhow::Error>(Self { primary, side })
        })
        .await
        .context("second connection timeout")?
        .context("OP12 setup failed, check the Windows host version")
    }
}

pub(crate) async fn accept_direct(
    primary: &Session,
    ep: &Endpoint,
    mut ready: quinn::SendStream,
) -> Result<Connection> {
    ready.write_all(LINK).await?;
    ready.finish()?;
    verify(primary, ep.accept().await.context("endpoint closed")?).await
}

async fn verify(primary: &Session, incoming: Incoming) -> Result<Connection> {
    ensure!(
        incoming.remote_address().ip() == primary.conn.remote_address().ip(),
        "different peer IP"
    );
    let side = incoming.await?;
    let (mut ack, mut input) = side.accept_bi().await?;
    let received = input.read_to_end(32).await?;
    ensure!(
        received == proof(&primary.conn, &side)?,
        "invalid side channel binding"
    );
    ack.write_all(LINK).await?;
    ack.finish()?;
    Ok(side)
}
