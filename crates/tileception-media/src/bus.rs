//! D-Bus connections and calls that end even when the bus does not answer.

use std::future::Future;
use std::io;
use std::time::Duration;

use futures_lite::FutureExt;
use zbus::Message;
use zbus::blocking::Connection;
use zbus::connection::Builder;
use zbus::zvariant::DynamicType;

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
    matches!(error, zbus::Error::InputOutput(error) if error.kind() == io::ErrorKind::TimedOut)
}

pub fn connect(builder: Builder<'_>) -> zbus::Result<Connection> {
    connect_within(CONNECT, builder)
}

fn connect_within(limit: Duration, builder: Builder<'_>) -> zbus::Result<Connection> {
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
    use std::time::Instant;

    use super::*;

    #[test]
    fn connecting_gives_up_on_a_bus_that_never_authenticates() {
        let path = std::env::temp_dir().join(format!("tileception-bus-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let _server = UnixListener::bind(&path).expect("listen");
        let start = Instant::now();
        let builder = Builder::address(format!("unix:path={}", path.display()).as_str()).expect("a bus address");
        let error = connect_within(Duration::from_millis(200), builder).expect_err("nothing answers");
        assert!(timed_out(&error), "{error}");
        assert!(start.elapsed() < Duration::from_secs(2), "took {:?}", start.elapsed());
        let _ = std::fs::remove_file(&path);
    }
}
