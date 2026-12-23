//! Unix socket connections that end even when the server accepts nothing.

use std::io;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};

/// Connects, giving up when the server does not accept in time. Reads and
/// writes on the socket get the same timeout.
pub fn connect(address: &SocketAddrUnix, timeout: Duration) -> io::Result<UnixStream> {
    let socket = rustix::net::socket_with(AddressFamily::UNIX, SocketType::STREAM, SocketFlags::CLOEXEC, None)?;
    let stream = UnixStream::from(socket);
    stream.set_read_timeout(Some(timeout))?;
    // Set before connecting: it also limits the wait for a place in the
    // server's queue, which `UnixStream::connect` does without end.
    stream.set_write_timeout(Some(timeout))?;
    match rustix::io::retry_on_intr(|| rustix::net::connect(&stream, address)) {
        Ok(()) => Ok(stream),
        // How a blocking socket reports that its timeout passed.
        Err(rustix::io::Errno::AGAIN) => Err(io::ErrorKind::TimedOut.into()),
        Err(error) => Err(error.into()),
    }
}

/// A listener that already has all the connections it has room for, so that
/// the next one waits. Dropping any part makes room or refuses it.
#[cfg(test)]
pub fn full_listener(path: &std::path::Path) -> (std::os::unix::net::UnixListener, UnixStream) {
    let _ = std::fs::remove_file(path);
    let server = std::os::unix::net::UnixListener::bind(path).expect("listen");
    // Room for a single connection, which is then taken.
    rustix::net::listen(&server, 0).expect("shorten the queue");
    let address = SocketAddrUnix::new(path).expect("a socket address");
    let waiting = connect(&address, Duration::from_millis(200)).expect("the first connection is queued");
    (server, waiting)
}
