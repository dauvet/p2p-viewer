// A datagram link for environments without UDP. Quinn and TLS are unchanged.
use quinn::{
    udp::{RecvMeta, Transmit},
    AsyncUdpSocket, Endpoint, UdpPoller,
};
use std::{
    io::{self, IoSliceMut},
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

#[derive(Debug)]
struct Link {
    addr: SocketAddr,
    peer: SocketAddr,
    tx: UnboundedSender<Vec<u8>>,
    rx: Mutex<UnboundedReceiver<Vec<u8>>>,
}

pub fn client(server: &Endpoint, simulated: bool) -> io::Result<Endpoint> {
    let client = Endpoint::client(([127, 0, 0, 1], 0).into())?;
    if simulated {
        let a = SocketAddr::from(([127, 0, 0, 1], server.local_addr()?.port()));
        let b = client.local_addr()?;
        let (tx1, rx1) = unbounded_channel();
        let (tx2, rx2) = unbounded_channel();
        server.rebind_abstract(Arc::new(Link {
            addr: a,
            peer: b,
            tx: tx1,
            rx: Mutex::new(rx2),
        }))?;
        client.rebind_abstract(Arc::new(Link {
            addr: b,
            peer: a,
            tx: tx2,
            rx: Mutex::new(rx1),
        }))?;
    }
    Ok(client)
}

#[derive(Debug)]
struct Ready;
impl UdpPoller for Ready {
    fn poll_writable(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}
impl AsyncUdpSocket for Link {
    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.addr)
    }
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(Ready)
    }
    fn try_send(&self, t: &Transmit<'_>) -> io::Result<()> {
        if t.destination == self.peer {
            let _ = self.tx.send(t.contents.to_vec());
        }
        Ok(())
    }
    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let Poll::Ready(Some(data)) = self.rx.lock().unwrap().poll_recv(cx) else {
            return Poll::Pending;
        };
        let len = data.len();
        bufs[0][..len].copy_from_slice(&data);
        meta[0] = RecvMeta {
            addr: self.peer,
            len,
            stride: len,
            ecn: None,
            dst_ip: Some(self.addr.ip()),
        };
        Poll::Ready(Ok(1))
    }
}
