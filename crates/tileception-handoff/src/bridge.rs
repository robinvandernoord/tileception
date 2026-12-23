//! WebTransport for browsers, bridged to the blocking connection code.
//!
//! Browsers reach the machine over HTTP/3 (QUIC, on UDP) with the derived
//! certificate (`cert`), which is swapped for the next one as each week
//! starts. A session opens one bidirectional stream, which carries the
//! same length-prefixed frames as a TCP connection. Each stream is copied
//! to and from one end of a Unix socket pair, and the other end goes to the
//! service as if it were a TCP connection: the handshake, threads and
//! queues are the same for both.

use std::{
    io,
    net::SocketAddr,
    os::unix::net::UnixStream,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use tokio::{io::AsyncWriteExt, sync::Semaphore, time::timeout};
use wtransport::{
    Endpoint, Identity, ServerConfig,
    config::{IpBindConfig, QuicTransportConfig},
    endpoint::{IncomingSession, endpoint_side::Server},
    tls::{Certificate, CertificateChain, PrivateKey},
};

use crate::{cert, web};

/// How long a browser may take to open its session and stream.
const OPENING: Duration = Duration::from_secs(10);
/// Sessions at once, from all browsers together.
const SESSIONS: usize = 16;
const KEEP_ALIVE: Duration = Duration::from_secs(2);
/// How much QUIC may hold that has not arrived yet. Nothing overtakes it there,
/// so the default of 10 MB kept input and pings waiting for seconds on slow
/// Wi-Fi. This is still 200 Mbit/s at 20 ms there and back.
const SEND_WINDOW: u64 = 512 * 1024;

type Accept = Arc<dyn Fn(UnixStream, SocketAddr) + Send + Sync>;

pub(crate) struct Bridge {
    runtime: Option<tokio::runtime::Runtime>,
    port: u16,
}

impl Bridge {
    /// Listens on UDP `port` (0 for any), handing each browser's stream to
    /// `accept`, which may block.
    pub(crate) fn start(
        port: u16,
        accept: impl Fn(UnixStream, SocketAddr) + Send + Sync + 'static,
    ) -> io::Result<Bridge> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("tileception-handoff-web")
            .enable_all()
            .build()?;
        let endpoint = runtime.block_on(async {
            // Both IPv6 and IPv4 where the machine has IPv6, as the TCP
            // listener does.
            Endpoint::server(config(IpBindConfig::InAddrAnyDual, port)?)
                .or_else(|_| Endpoint::server(config(IpBindConfig::InAddrAnyV4, port)?))
        })?;
        let port = endpoint.local_addr()?.port();
        let endpoint = Arc::new(endpoint);
        runtime.spawn(rotate(endpoint.clone(), port));
        runtime.spawn(listen(endpoint, Arc::new(accept)));
        Ok(Bridge { runtime: Some(runtime), port })
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

fn unix_seconds() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|since| since.as_secs()).unwrap_or(0)
}

/// The listener's configuration with this week's certificate.
fn config(bind: IpBindConfig, port: u16) -> io::Result<ServerConfig> {
    let certificate = cert::for_week(cert::week_of(unix_seconds()));
    let chain = Certificate::from_der(certificate.der).map_err(io::Error::other)?;
    let identity = Identity::new(CertificateChain::single(chain), PrivateKey::from_der_pkcs8(certificate.key));
    let mut transport = QuicTransportConfig::default();
    transport.send_window(SEND_WINDOW);
    Ok(ServerConfig::builder()
        .with_bind_config(bind, port)
        .with_custom_transport(identity, transport)
        .keep_alive_interval(Some(KEEP_ALIVE))
        .build())
}

/// Swaps in the next week's certificate as each week starts. Browsers
/// offer the hashes of the weeks around their own clock, so the moment
/// need not be exact; sessions already open keep going.
async fn rotate(endpoint: Arc<Endpoint<Server>>, port: u16) {
    loop {
        let now = unix_seconds();
        let next = (cert::week_of(now) + 1) * cert::WEEK;
        // Wake at least hourly: a suspended machine's sleep does not count
        // the time it was asleep.
        let wait = Duration::from_secs((next - now).min(3600) + 1);
        tokio::time::sleep(wait).await;
        if unix_seconds() < next {
            continue;
        }
        // Without rebinding, the address in the configuration is ignored.
        match config(IpBindConfig::InAddrAnyDual, port) {
            Ok(config) => {
                if let Err(error) = endpoint.reload_config(config, false) {
                    tracing::warn!("handoff: cannot change the browser certificate: {error}");
                }
            }
            Err(error) => tracing::warn!("handoff: cannot make the browser certificate: {error}"),
        }
    }
}

async fn listen(endpoint: Arc<Endpoint<Server>>, accept: Accept) {
    let sessions = Arc::new(Semaphore::new(SESSIONS));
    loop {
        let incoming = endpoint.accept().await;
        let Ok(permit) = sessions.clone().try_acquire_owned() else {
            tracing::debug!("handoff: too many browser sessions; refusing one");
            incoming.refuse();
            continue;
        };
        let accept = accept.clone();
        tokio::spawn(async move {
            if let Err(error) = session(incoming, accept).await {
                tracing::debug!("handoff: browser session ended: {error}");
            }
            drop(permit);
        });
    }
}

async fn session(incoming: IncomingSession, accept: Accept) -> io::Result<()> {
    let request = timeout(OPENING, incoming).await?.map_err(io::Error::other)?;
    if request.path() != web::PATH {
        request.not_found().await;
        return Ok(());
    }
    let address = request.remote_address();
    let connection = timeout(OPENING, request.accept()).await?.map_err(io::Error::other)?;
    let (mut send, mut receive) = timeout(OPENING, connection.accept_bi()).await?.map_err(io::Error::other)?;
    let (ours, theirs) = UnixStream::pair()?;
    ours.set_nonblocking(true)?;
    let ours = tokio::net::UnixStream::from_std(ours)?;
    std::thread::Builder::new().name("tileception-handoff-accept".into()).spawn(move || accept(theirs, address))?;
    let (mut from_service, mut to_service) = ours.into_split();
    let upward = async {
        let copied = tokio::io::copy(&mut receive, &mut to_service).await;
        let _ = to_service.shutdown().await;
        copied
    };
    let downward = async {
        let copied = tokio::io::copy(&mut from_service, &mut send).await;
        let _ = send.finish().await;
        copied
    };
    // Either side ending ends the session; dropping the socket's halves
    // tells the service. Which side ended, and how, shows whether the
    // browser or this machine stopped.
    let ended = tokio::select! {
        copied = upward => match copied {
            Ok(bytes) => format!("the browser finished its stream after {bytes} bytes"),
            Err(error) => format!("reading from the browser failed: {error}"),
        },
        copied = downward => match copied {
            Ok(bytes) => format!("this machine finished after sending {bytes} bytes"),
            Err(error) => format!("sending to the browser failed: {error}"),
        },
    };
    let path = connection.quic_connection().stats().path;
    tracing::info!(
        "handoff: browser session from {address} ended: {ended}; round trip {} ms, {} of {} packets lost",
        path.rtt.as_millis(),
        path.lost_packets,
        path.sent_packets
    );
    connection.close(0u32.into(), b"");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listens_on_a_udp_port() {
        let bridge = Bridge::start(0, |_, _| {}).expect("starts");
        assert_ne!(bridge.port(), 0);
        // Another listener on the same port fails, so it is really taken.
        let socket = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, bridge.port()));
        assert!(socket.is_err());
    }
}
