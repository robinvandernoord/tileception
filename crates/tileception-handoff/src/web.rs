//! Browsers as handoff clients: what they say before the handshake, and how
//! they pair.
//!
//! A browser cannot do mDNS or TCP, so it connects over WebTransport (see
//! `bridge`), one bidirectional stream carrying the same frames as a TCP
//! connection between machines. It never learns the machines' passphrase:
//! it pairs once with a code shown on the machine, and gets a key of its
//! own, which the machine can revoke.
//!
//! Pairing: the browser sends `pair_request` with its name, the machine
//! shows a fresh code and answers `PAIR_READY`, and both run the handshake
//! with the code as the password and `PAIR` as the context. The code is
//! good for that one attempt. Over the channel the machine sends `Paired`,
//! and the connection ends.
//!
//! Connecting: the browser runs the handshake with its secret as the
//! password and `client_context` as the context, which names the client in
//! the clear so the machine knows which secret to use. Hellos follow, as
//! between machines.

use serde::{Deserialize, Serialize};

/// The WebTransport path the machine answers on.
pub const PATH: &str = "/handoff";

/// Starts a pairing request, followed by the browser's name.
pub const PAIR_REQUEST: &[u8] = b"tileception-pair-request/1";
/// The machine's answer to a pairing request: the code is on its screen.
pub const PAIR_READY: &[u8] = b"tileception-pair-ready/1";
/// The handshake context while pairing.
pub const PAIR: &[u8] = b"tileception-pair/1";
/// Starts the handshake context of a paired browser, followed by its id.
pub const CLIENT: &[u8] = b"tileception-web/1";

pub const CLIENT_ID: usize = 16;
pub const SECRET: usize = 32;
/// Digits in a pairing code.
pub const CODE_DIGITS: usize = 6;
/// The longest browser name kept, in bytes.
pub const LONGEST_NAME: usize = 64;

pub type ClientId = [u8; CLIENT_ID];

/// The first frame of a pairing request.
pub fn pair_request(name: &str) -> Vec<u8> {
    let mut frame = PAIR_REQUEST.to_vec();
    frame.extend_from_slice(shorten(name).as_bytes());
    frame
}

/// The browser's name, when this frame asks to pair.
pub fn read_pair_request(frame: &[u8]) -> Option<String> {
    let name = frame.strip_prefix(PAIR_REQUEST)?;
    let name = String::from_utf8_lossy(name);
    let name = shorten(name.trim());
    Some(if name.is_empty() { "A browser".into() } else { name.into() })
}

fn shorten(name: &str) -> &str {
    let mut end = name.len().min(LONGEST_NAME);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

/// The handshake context of a paired browser.
pub fn client_context(client: &ClientId) -> Vec<u8> {
    let mut context = CLIENT.to_vec();
    context.extend_from_slice(client);
    context
}

/// Which paired browser this first handshake frame comes from.
pub fn client_of(frame: &[u8]) -> Option<ClientId> {
    frame.strip_prefix(CLIENT)?.get(..CLIENT_ID)?.try_into().ok()
}

/// The id a paired browser has among the machine's peers.
pub fn peer_of(client: &ClientId) -> u64 {
    let mut bytes = [0; 8];
    bytes.copy_from_slice(&client[..8]);
    u64::from_be_bytes(bytes)
}

/// A pairing code typed as the user may type it: digits only.
pub fn clean_code(code: &str) -> String {
    code.chars().filter(char::is_ascii_digit).collect()
}

/// What a browser keeps after pairing, sent by the machine.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Paired {
    pub client: ClientId,
    pub secret: [u8; SECRET],
    /// The machine, as its hello names it.
    pub machine: u64,
    pub name: String,
}

impl Paired {
    pub fn encode(&self) -> Vec<u8> {
        postcard::to_stdvec(self).unwrap_or_default()
    }

    pub fn decode(bytes: &[u8]) -> Option<Paired> {
        postcard::from_bytes(bytes).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secure::{Handshake, MAGIC};

    #[test]
    fn a_pairing_request_carries_a_short_name() {
        let long = "é".repeat(LONGEST_NAME);
        let name = read_pair_request(&pair_request(&long)).expect("a request");
        assert!(name.len() <= LONGEST_NAME && name.chars().all(|letter| letter == 'é'));
        assert_eq!(read_pair_request(&pair_request("  ")).as_deref(), Some("A browser"));
        assert_eq!(read_pair_request(MAGIC), None);
    }

    #[test]
    fn a_client_names_itself_before_the_handshake() {
        let client = [7; CLIENT_ID];
        let (_, first) = Handshake::start(&[1; SECRET], &client_context(&client), true);
        assert_eq!(client_of(&first), Some(client));
        assert_eq!(client_of(MAGIC), None);
        assert_eq!(peer_of(&client), 0x0707_0707_0707_0707);
    }

    #[test]
    fn codes_are_digits() {
        assert_eq!(clean_code(" 482-913 "), "482913");
    }
}
