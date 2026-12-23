//! The agent's stdio, for threads that must end with the session.

use std::io::{self, PipeReader, Read, Write};
use std::os::fd::AsFd;
use std::process::ChildStdin;
use std::sync::Arc;

use rustix::event::{PollFd, PollFlags, poll};

/// One end of the agent's stdio, for use until the session is dropped.
///
/// Killing the agent is not enough to end a read or write: a program it
/// started, such as the real agent behind `npx`, may hold the other end open.
pub struct Pipe<T> {
    end: T,
    /// Hangs up once the session is dropped.
    session: Arc<PipeReader>,
}

impl Pipe<ChildStdin> {
    /// Writes to the agent wait in [`Pipe::wait`] only, not in the write itself.
    pub fn to_agent(end: ChildStdin, session: Arc<PipeReader>) -> io::Result<Self> {
        rustix::io::ioctl_fionbio(&end, true)?;
        Ok(Self { end, session })
    }
}

impl<T: AsFd + Read> Pipe<T> {
    pub fn from_agent(end: T, session: Arc<PipeReader>) -> Self {
        Self { end, session }
    }
}

impl<T: AsFd> Pipe<T> {
    /// Waits until this end is ready, or fails once the session is dropped.
    fn wait(&self, ready: PollFlags) -> io::Result<()> {
        let mut ends = [PollFd::new(&self.end, ready), PollFd::new(&*self.session, PollFlags::IN)];
        rustix::io::retry_on_intr(|| poll(&mut ends, None))?;
        if ends[1].revents().is_empty() { Ok(()) } else { Err(io::Error::other("the session ended")) }
    }
}

impl<T: AsFd + Read> Read for Pipe<T> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.wait(PollFlags::IN)?;
        self.end.read(buffer)
    }
}

impl<T: AsFd + Write> Write for Pipe<T> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        loop {
            match self.end.write(bytes) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => self.wait(PollFlags::OUT)?,
                result => return result,
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.end.flush()
    }
}
