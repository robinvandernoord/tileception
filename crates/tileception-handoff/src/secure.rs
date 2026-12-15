//! The handshake and the encrypted channel after it.
//!
//! Both machines know the same passphrase. A passphrase is short enough to be
//! guessed, so it never goes into a key directly: SPAKE2 (a password
//! authenticated key exchange) turns it into a strong shared key, and someone
//! recording the exchange learns nothing to guess against offline. Each guess
//! costs a live connection, which the listener rate-limits. That key is the
//! pre-shared key of a Noise NNpsk0 handshake, which confirms that both sides
//! got the same key and gives the connection fresh keys of its own. Both
//! SPAKE2 messages go into the Noise prologue, binding the two steps.

use std::io;
#[cfg(any(test, feature = "service"))]
use std::io::{Read, Write};

use snow::{HandshakeState, TransportState};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use zeroize::Zeroizing;

use crate::wire::{self, Features, Frame, Message};

/// The largest Noise message, and so the largest frame on the wire.
pub const MAX_MESSAGE: usize = 65535;
/// What encryption adds to every message.
pub(crate) const TAG: usize = 16;

const PATTERN: &str = "Noise_NNpsk0_25519_ChaChaPoly_BLAKE2s";
/// What two machines start their handshake with. A browser starts with a
/// context of its own (see `web`).
pub const MAGIC: &[u8] = b"tileception-handoff/1";

#[derive(Debug)]
pub enum Error {
    Socket(io::Error),
    /// The other side is not Tileception or knows a different passphrase.
    /// Deliberately not told apart.
    Refused,
    /// The other side knows the passphrase but runs a version that speaks
    /// another protocol. Only someone who knows the passphrase learns this.
    Incompatible,
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Socket(error) => write!(formatter, "{error}"),
            Error::Refused => formatter.write_str("handshake refused (different passphrase)"),
            Error::Incompatible => formatter.write_str("a different Tileception version"),
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::UnexpectedEof { Error::Refused } else { Error::Socket(error) }
    }
}

impl From<snow::Error> for Error {
    fn from(_: snow::Error) -> Self {
        Error::Refused
    }
}

/// A frame as it goes on a stream: its length in two bytes, then itself.
pub fn frame(bytes: &[u8]) -> io::Result<Vec<u8>> {
    let length = u16::try_from(bytes.len()).map_err(|_| io::Error::other("frame too large"))?;
    let mut frame = Vec::with_capacity(bytes.len() + 2);
    frame.extend_from_slice(&length.to_be_bytes());
    frame.extend_from_slice(bytes);
    Ok(frame)
}

#[cfg(any(test, feature = "service"))]
pub(crate) fn write_frame(stream: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    stream.write_all(&frame(bytes)?)?;
    stream.flush()
}

#[cfg(any(test, feature = "service"))]
pub(crate) fn read_frame(stream: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut length = [0; 2];
    stream.read_exact(&mut length)?;
    let mut bytes = vec![0; usize::from(u16::from_be_bytes(length))];
    stream.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Frames out of a stream that arrives in pieces of any size, for a
/// transport that is not a blocking reader (a browser's stream).
#[derive(Debug, Default)]
pub struct Frames {
    buffer: Vec<u8>,
}

impl Frames {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    /// The next whole frame, if one has arrived.
    pub fn next_frame(&mut self) -> Option<Vec<u8>> {
        let length = usize::from(u16::from_be_bytes([*self.buffer.first()?, *self.buffer.get(1)?]));
        if self.buffer.len() < 2 + length {
            return None;
        }
        let frame = self.buffer[2..2 + length].to_vec();
        self.buffer.drain(..2 + length);
        Some(frame)
    }
}

/// The handshake as a state machine, without I/O: each frame from the other
/// side goes in, and out come the frames to send and, at the end, the
/// channel. `context` starts the first frame of both sides and binds the
/// keys to what kind of connection this is.
pub struct Handshake {
    context: Vec<u8>,
    initiator: bool,
    ours: Vec<u8>,
    psk: Option<Zeroizing<Vec<u8>>>,
    state: State,
}

enum State {
    Spake(Spake2<Ed25519Group>),
    Noise(Box<HandshakeState>),
    Done,
}

/// What a frame received during the handshake leads to.
#[derive(Default)]
pub struct Progress {
    /// A frame to send now.
    pub send: Option<Vec<u8>>,
    /// The handshake is over: what follows goes through this.
    pub channel: Option<Channel>,
}

impl Handshake {
    /// Starts a handshake, returning it and the first frame to send. Both
    /// sides send theirs at once; the one that connected is the initiator.
    pub fn start(password: &[u8], context: &[u8], initiator: bool) -> (Handshake, Vec<u8>) {
        let (spake, ours) = Spake2::<Ed25519Group>::start_symmetric(&Password::new(password), &Identity::new(context));
        let mut first = context.to_vec();
        first.extend_from_slice(&ours);
        let handshake = Handshake { context: context.to_vec(), initiator, ours, psk: None, state: State::Spake(spake) };
        (handshake, first)
    }

    pub fn receive(&mut self, frame: &[u8]) -> Result<Progress, Error> {
        match std::mem::replace(&mut self.state, State::Done) {
            State::Spake(spake) => {
                let Some(theirs) = frame.strip_prefix(self.context.as_slice()) else { return Err(Error::Refused) };
                let key = Zeroizing::new(spake.finish(theirs).map_err(|_| Error::Refused)?);
                let psk: &[u8; 32] = key.as_slice().try_into().map_err(|_| Error::Refused)?;
                let mut prologue = self.context.clone();
                let (first, second) = if self.initiator { (&self.ours[..], theirs) } else { (theirs, &self.ours[..]) };
                prologue.extend_from_slice(first);
                prologue.extend_from_slice(second);
                let builder = snow::Builder::new(PATTERN.parse()?).prologue(&prologue)?.psk(0, psk)?;
                let mut noise = if self.initiator { builder.build_initiator()? } else { builder.build_responder()? };
                self.psk = Some(Zeroizing::new(psk.to_vec()));
                let send = if self.initiator { Some(write_handshake(&mut noise)?) } else { None };
                self.state = State::Noise(Box::new(noise));
                Ok(Progress { send, channel: None })
            }
            State::Noise(mut noise) => {
                let mut payload = vec![0; MAX_MESSAGE];
                noise.read_message(frame, &mut payload)?;
                let send = if self.initiator { None } else { Some(write_handshake(&mut noise)?) };
                let channel = Channel(noise.into_transport_mode()?);
                Ok(Progress { send, channel: Some(channel) })
            }
            State::Done => Err(Error::Refused),
        }
    }
}

fn write_handshake(noise: &mut HandshakeState) -> Result<Vec<u8>, Error> {
    let mut message = vec![0; MAX_MESSAGE];
    let length = noise.write_message(&[], &mut message)?;
    message.truncate(length);
    Ok(message)
}

#[cfg(any(test, feature = "service"))]
/// Runs the whole handshake on a blocking stream. The machine that dialled
/// is the initiator.
pub(crate) fn handshake(
    stream: &mut (impl Read + Write),
    password: &[u8],
    context: &[u8],
    initiator: bool,
) -> Result<Channel, Error> {
    let (handshake, first) = Handshake::start(password, context, initiator);
    write_frame(stream, &first)?;
    let theirs = read_frame(stream)?;
    finish(stream, handshake, &theirs)
}

#[cfg(any(test, feature = "service"))]
/// Runs the rest of a handshake on a blocking stream, from the other side's
/// first frame.
pub(crate) fn finish(
    stream: &mut (impl Read + Write),
    mut handshake: Handshake,
    first: &[u8],
) -> Result<Channel, Error> {
    let mut frame = first.to_vec();
    loop {
        let progress = handshake.receive(&frame)?;
        if let Some(send) = progress.send {
            write_frame(stream, &send)?;
        }
        if let Some(channel) = progress.channel {
            return Ok(channel);
        }
        frame = read_frame(stream)?;
    }
}

/// Who answered a hello.
#[derive(Debug, Clone, PartialEq)]
pub struct Hello {
    pub protocol: u32,
    pub machine: u64,
    pub name: String,
    pub features: Features,
}

/// A message from the other side.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// Only says the connection is alive.
    Ping,
    Message(Message),
}

/// The encrypted channel after the handshake: every frame is one sealed
/// message.
pub struct Channel(TransportState);

impl Channel {
    /// The first message each side sends: who it is.
    pub fn seal_hello(&mut self, hello: &Hello) -> io::Result<Vec<u8>> {
        let frame = Frame::Hello { protocol: hello.protocol, machine: hello.machine, name: hello.name.clone() };
        let plain = wire::encode_hello(&frame, hello.features).map_err(io::Error::other)?;
        self.seal_bytes(&plain)
    }

    pub fn open_hello(&mut self, sealed: &[u8]) -> Result<Hello, Error> {
        let plain = self.open_bytes(sealed)?;
        let decoded = wire::decode_hello(&plain).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let (Frame::Hello { protocol, machine, name }, features) = decoded else { return Err(Error::Refused) };
        Ok(Hello { protocol, machine, name, features })
    }

    pub fn seal(&mut self, message: &Message) -> io::Result<Vec<u8>> {
        let plain = wire::encode(&Frame::App(message.clone())).map_err(io::Error::other)?;
        self.seal_bytes(&plain)
    }

    pub fn seal_ping(&mut self) -> io::Result<Vec<u8>> {
        let plain = wire::encode(&Frame::Ping).map_err(io::Error::other)?;
        self.seal_bytes(&plain)
    }

    /// A message after the hellos; a second hello is an error.
    pub fn open(&mut self, sealed: &[u8]) -> io::Result<Incoming> {
        match self.open_frame(sealed)? {
            Frame::Ping => Ok(Incoming::Ping),
            Frame::App(message) => Ok(Incoming::Message(message)),
            Frame::Hello { .. } => Err(io::Error::new(io::ErrorKind::InvalidData, "a second hello")),
        }
    }

    pub(crate) fn open_frame(&mut self, sealed: &[u8]) -> io::Result<Frame> {
        let plain = self.open_bytes(sealed)?;
        wire::decode(&plain).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    /// Seals a frame already encoded (before entering a bounded outbox).
    pub fn seal_bytes(&mut self, plain: &[u8]) -> io::Result<Vec<u8>> {
        if plain.len() + TAG > MAX_MESSAGE {
            return Err(io::Error::other("message too large"));
        }
        let mut sealed = vec![0; plain.len() + TAG];
        let length = self.0.write_message(plain, &mut sealed).map_err(io::Error::other)?;
        sealed.truncate(length);
        Ok(sealed)
    }

    /// What a sealed message holds, before it is read as a frame.
    pub fn open_bytes(&mut self, sealed: &[u8]) -> io::Result<Vec<u8>> {
        let mut plain = vec![0; sealed.len()];
        let length = self
            .0
            .read_message(sealed, &mut plain)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "message failed authentication"))?;
        plain.truncate(length);
        Ok(plain)
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;

    use super::*;
    use crate::wire::Message;

    fn pair(dialler: &'static str, listener: &'static str) -> (Result<Channel, Error>, Result<Channel, Error>) {
        let (mut left, mut right) = UnixStream::pair().expect("socket pair");
        let other = std::thread::spawn(move || {
            let result = handshake(&mut right, listener.as_bytes(), MAGIC, false);
            drop(right);
            result
        });
        let ours = handshake(&mut left, dialler.as_bytes(), MAGIC, true);
        drop(left);
        (ours, other.join().expect("listener thread"))
    }

    #[test]
    fn same_passphrase_talks() {
        let (ours, theirs) = pair("correct horse", "correct horse");
        let (mut ours, mut theirs) = (ours.expect("dialler"), theirs.expect("listener"));
        let message = Message::Key { key: 30, pressed: true };
        let sealed = ours.seal(&message).expect("seals");
        assert_eq!(theirs.open(&sealed).expect("opens"), Incoming::Message(message));
        let sealed = theirs.seal_ping().expect("seals");
        assert_eq!(ours.open(&sealed).expect("opens"), Incoming::Ping);
    }

    #[test]
    fn different_passphrases_are_refused() {
        let (ours, theirs) = pair("correct horse", "battery staple");
        assert!(matches!(ours, Err(Error::Refused)));
        assert!(matches!(theirs, Err(Error::Refused)));
    }

    #[test]
    fn tampering_is_detected() {
        let (ours, theirs) = pair("same", "same");
        let (mut ours, mut theirs) = (ours.expect("dialler"), theirs.expect("listener"));
        let mut sealed = ours.seal_ping().expect("seals");
        sealed[0] ^= 1;
        assert!(theirs.open(&sealed).is_err());
    }

    /// Both sides of a handshake in memory, as a browser runs it.
    fn in_memory(ours: &[u8], theirs: &[u8], context: &[u8]) -> Option<(Channel, Channel)> {
        let (mut left, first) = Handshake::start(ours, context, true);
        let (mut right, other) = Handshake::start(theirs, context, false);
        let (mut to_left, mut to_right) = (vec![other], vec![first]);
        let (mut left_done, mut right_done) = (None, None);
        while !to_left.is_empty() || !to_right.is_empty() {
            for frame in std::mem::take(&mut to_right) {
                let progress = right.receive(&frame).ok()?;
                to_left.extend(progress.send);
                right_done = right_done.or(progress.channel);
            }
            for frame in std::mem::take(&mut to_left) {
                let progress = left.receive(&frame).ok()?;
                to_right.extend(progress.send);
                left_done = left_done.or(progress.channel);
            }
        }
        Some((left_done?, right_done?))
    }

    #[test]
    fn the_handshake_runs_without_a_stream() {
        let (mut left, mut right) = in_memory(b"code", b"code", b"context").expect("both finish");
        let hello = Hello { protocol: 3, machine: 9, name: "tablet".into(), features: Features::VIDEO };
        let sealed = left.seal_hello(&hello).expect("seals");
        assert_eq!(right.open_hello(&sealed).expect("opens"), hello);
        assert!(in_memory(b"code", b"other", b"context").is_none());
    }

    #[test]
    fn a_handshake_in_another_context_is_refused() {
        let (mut left, first) = Handshake::start(b"same", b"one", true);
        let (_, theirs) = Handshake::start(b"same", b"two", false);
        assert!(matches!(left.receive(&theirs), Err(Error::Refused)));
        drop(first);
    }

    #[test]
    fn frames_come_out_of_pieces() {
        let mut frames = Frames::default();
        let stream =
            [frame(b"one").expect("frames"), frame(b"").expect("frames"), frame(b"three").expect("frames")].concat();
        let mut out = Vec::new();
        for piece in stream.chunks(2) {
            frames.push(piece);
            while let Some(frame) = frames.next_frame() {
                out.push(frame);
            }
        }
        assert_eq!(out, [b"one".to_vec(), Vec::new(), b"three".to_vec()]);
    }

    #[test]
    fn something_else_is_refused() {
        let (mut left, mut right) = UnixStream::pair().expect("socket pair");
        let other = std::thread::spawn(move || handshake(&mut right, b"same", MAGIC, false));
        write_frame(&mut left, b"GET / HTTP/1.1").expect("writes");
        assert!(matches!(other.join().expect("thread"), Err(Error::Refused)));
        drop(left);
    }
}
