//! D-Bus connections and calls that end even when the bus does not answer.

use std::future::Future;
use std::io;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_lite::FutureExt;
use rustix::net::SocketAddrUnix;
use zbus::address::transport::{Transport, UnixSocket};
use zbus::blocking::Connection;
use zbus::connection::Builder;
use zbus::zvariant::DynamicType;
use zbus::{Address, Message};

use crate::socket;

/// How long connecting may take, including authentication.
const CONNECT: Duration = Duration::from_secs(5);
/// How long a player or service may take to answer.
const REPLY: Duration = Duration::from_secs(2);
/// How long a whole call may take. zbus counts [`REPLY`] only from when the
/// message was sent, and a stuck bus can hold that up. Longer than `REPLY`,
/// so that a silent player never cuts off a message half sent.
const CALL: Duration = Duration::from_secs(4);

/// Runs `work`, giving up after `limit`.
pub fn within<T>(limit: Duration, work: impl Future<Output = zbus::Result<T>>) -> zbus::Result<T> {
    zbus::block_on(work.or(async {
        async_io::Timer::after(limit).await;
        Err(io::Error::from(io::ErrorKind::TimedOut).into())
    }))
}

pub fn timed_out(error: &zbus::Error) -> bool {
    use zbus::Error::{Connection, InputOutput};
    matches!(error, InputOutput(error) | Connection(error, _) if error.kind() == io::ErrorKind::TimedOut)
}

pub fn connect(address: Address) -> zbus::Result<Connection> {
    connect_within(CONNECT, address)
}

fn connect_within(limit: Duration, address: Address) -> zbus::Result<Connection> {
    let start = Instant::now();
    let builder = match unix_stream(limit, &address)? {
        Some(stream) => Builder::async_io_unix_stream(stream),
        None => Builder::address(address.clone())?,
    };
    let connection = authenticate(limit.saturating_sub(start.elapsed()), builder)?;
    check_guid(&address, &connection)?;
    Ok(connection)
}

/// Refuses a bus other than the one `address` names, such as one that took
/// over the socket of a bus that is gone. zbus checks this only for sockets
/// it connects itself.
fn check_guid(address: &Address, connection: &Connection) -> zbus::Result<()> {
    let found = connection.inner().server_guid();
    match address.guid() {
        Some(expected) if found != expected => {
            Err(zbus::Error::Handshake(format!("Server GUID mismatch: expected {expected}, got {found}")))
        }
        _ => Ok(()),
    }
}

/// Connects to a bus on a Unix socket. zbus would do so on a thread that
/// stays behind, however long the bus takes to accept, once we give up.
fn unix_stream(limit: Duration, address: &Address) -> zbus::Result<Option<UnixStream>> {
    let Transport::Unix(unix) = address.transport() else { return Ok(None) };
    let socket = match unix.path() {
        UnixSocket::File(path) => SocketAddrUnix::new(path),
        UnixSocket::Abstract(name) => SocketAddrUnix::new_abstract_name(name.as_encoded_bytes()),
        // Only servers use the other kinds; zbus reports the error.
        _ => return Ok(None),
    };
    socket
        .map_err(io::Error::from)
        .and_then(|socket| socket::connect(&socket, limit))
        .map(Some)
        .map_err(|error| zbus::Error::Connection(Arc::new(error), address.clone()))
}

/// Finishes connecting over the socket that `builder` has.
pub fn authenticate(limit: Duration, builder: Builder<'_>) -> zbus::Result<Connection> {
    within(limit, builder.method_timeout(REPLY).build()).map(Connection::from)
}

pub fn call<B: serde::Serialize + DynamicType>(
    connection: &Connection,
    destination: &str,
    path: &str,
    interface: &str,
    method: &str,
    body: &B,
) -> zbus::Result<Message> {
    within(CALL, connection.inner().call_method(Some(destination), path, Some(interface), method, body))
}

/// Receives the signals that match `rule`.
pub fn signals(connection: &Connection, rule: zbus::MatchRule<'_>) -> zbus::Result<zbus::MessageStream> {
    within(CALL, zbus::MessageStream::for_match_rule(rule, connection.inner(), Some(64)))
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;
    use std::path::{Path, PathBuf};

    use futures_lite::StreamExt;

    use super::*;

    fn socket_path(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("tileception-bus-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        path
    }

    fn assert_gives_up(path: &Path) {
        let start = Instant::now();
        let address = format!("unix:path={}", path.display()).parse().expect("a bus address");
        let error = connect_within(Duration::from_millis(200), address).expect_err("nothing answers");
        assert!(timed_out(&error), "{error}");
        assert!(start.elapsed() < Duration::from_secs(2), "took {:?}", start.elapsed());
    }

    /// Connects to a pretend bus with the GUID `server`, through an address
    /// that names `expected`.
    fn connect_to(server: &zbus::Guid<'static>, expected: Option<&zbus::Guid<'static>>) -> zbus::Result<()> {
        let path = socket_path("guid");
        let listener = UnixListener::bind(&path).expect("listen");
        let guid = server.clone();
        let serving = std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("a connection");
            let builder = Builder::async_io_unix_stream(stream).server(guid).expect("a server").p2p();
            let mut calls = zbus::block_on(builder.build_message_stream()).expect("authenticate");
            let hello = zbus::block_on(calls.next()).expect("a call").expect("a message");
            let connection = zbus::Connection::from(&calls);
            zbus::block_on(connection.reply(&hello.header(), &":1.1")).expect("reply");
            // Stays until the other side leaves.
            while let Some(Ok(_)) = zbus::block_on(calls.next()) {}
        });
        let mut address = format!("unix:path={}", path.display());
        if let Some(guid) = expected {
            address.push_str(&format!(",guid={guid}"));
        }
        let result =
            connect_within(Duration::from_secs(5), address.parse().expect("a bus address")).and_then(Connection::close);
        serving.join().expect("the bus ends");
        let _ = std::fs::remove_file(&path);
        result
    }

    #[test]
    fn connecting_refuses_a_bus_other_than_the_address_names() {
        let (bus, other) = (zbus::Guid::generate(), zbus::Guid::generate());
        let error = connect_to(&bus, Some(&other)).expect_err("another bus answers");
        assert!(matches!(error, zbus::Error::Handshake(_)), "{error}");
        connect_to(&bus, Some(&bus)).expect("the bus that the address names");
        connect_to(&bus, None).expect("any bus");
    }

    #[test]
    fn connecting_gives_up_on_a_bus_that_never_authenticates() {
        let path = socket_path("silent");
        let _server = UnixListener::bind(&path).expect("listen");
        assert_gives_up(&path);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn connecting_to_a_bus_that_accepts_nothing_leaves_no_attempt_behind() {
        let path = socket_path("full");
        let (server, _waiting) = socket::full_listener(&path);
        assert_gives_up(&path);
        // An attempt left behind would get in once there is room. It looks
        // the path up again, so the socket must still be there.
        server.accept().expect("the connection that filled the queue");
        std::thread::sleep(Duration::from_millis(200));
        server.set_nonblocking(true).expect("stop waiting for connections");
        let error = server.accept().expect_err("nothing else is connecting");
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        let _ = std::fs::remove_file(&path);
    }
}
