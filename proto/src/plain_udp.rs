//! A UDP socket for QUIC that uses nothing beyond send and receive.
//!
//! quinn's own socket needs segmentation offload, ECN and packet-info options.
//! Some drivers, VPN filters and Wine lack them and refuse the socket. This one
//! always works; it costs some CPU and keeps packets at 1200 bytes.

use std::future::Future;
use std::io::{self, IoSliceMut};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{ready, Context, Poll};

use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, Runtime, TokioRuntime, UdpPoller};
use tokio::io::ReadBuf;

#[derive(Debug)]
struct Plain(tokio::net::UdpSocket);

type Ready = Pin<Box<dyn Future<Output = io::Result<()>> + Send + Sync>>;

struct Poller {
    socket: Arc<Plain>,
    wait: Option<Ready>,
}

impl std::fmt::Debug for Poller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Poller")
    }
}

impl UdpPoller for Poller {
    fn poll_writable(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<io::Result<()>> {
        let s = self.socket.clone();
        let w = self
            .wait
            .get_or_insert_with(|| Box::pin(async move { s.0.writable().await }));
        let r = ready!(w.as_mut().poll(cx));
        self.wait = None;
        Poll::Ready(r)
    }
}

impl AsyncUdpSocket for Plain {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(Poller {
            socket: self,
            wait: None,
        })
    }
    fn try_send(&self, t: &Transmit) -> io::Result<()> {
        match self.0.try_send_to(t.contents, t.destination) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Err(e),
            // As on any lossy network: an unreachable moment is a lost packet.
            _ => Ok(()),
        }
    }
    fn poll_recv(
        &self,
        cx: &mut Context,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut b = ReadBuf::new(&mut bufs[0]);
        let addr = ready!(self.0.poll_recv_from(cx, &mut b))?;
        let len = b.filled().len();
        let ip = self.0.local_addr()?.ip();
        meta[0] = RecvMeta {
            addr,
            len,
            stride: len.max(1),
            ecn: None,
            dst_ip: (!ip.is_unspecified()).then_some(ip),
        };
        Poll::Ready(Ok(1))
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.0.local_addr()
    }
}

/// The fast socket where the system supports it, the plain one otherwise.
pub fn wrap(s: std::net::UdpSocket) -> io::Result<Arc<dyn AsyncUdpSocket>> {
    let copy = s.try_clone()?;
    match TokioRuntime.wrap_udp_socket(s) {
        Ok(x) if std::env::var_os("HOMEWIRE_PLAIN_UDP").is_none() => Ok(x),
        _ => {
            copy.set_nonblocking(true)?;
            Ok(Arc::new(Plain(tokio::net::UdpSocket::from_std(copy)?)))
        }
    }
}
