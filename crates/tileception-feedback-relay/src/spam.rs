//! A simple spam check. It only has to stop the laziest abuse: the issue
//! is public at once and maintainers close what gets through.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use ring::digest;

/// How long an identical submission is refused.
pub const REMEMBER: Duration = Duration::from_secs(24 * 3600);
const REMEMBERED: usize = 4096;

#[derive(Debug, PartialEq)]
pub enum Spam {
    /// The hidden field a person never fills in had a value.
    Honeypot,
    TooShort,
    TooManyLinks,
    Blocked,
}

pub fn links(text: &str) -> usize {
    let text = text.to_lowercase();
    text.matches("http://").count() + text.matches("https://").count() + text.matches("www.").count()
}

/// Checks a submission's own text. `blocklist` holds lower-case phrases.
pub fn check(
    title: &str,
    body: &str,
    honeypot: &str,
    min_chars: usize,
    max_links: usize,
    blocklist: &[String],
) -> Result<(), Spam> {
    if !honeypot.trim().is_empty() {
        return Err(Spam::Honeypot);
    }
    let written = title.chars().chain(body.chars()).filter(|character| character.is_alphanumeric()).count();
    if written < min_chars {
        return Err(Spam::TooShort);
    }
    if links(title) + links(body) > max_links {
        return Err(Spam::TooManyLinks);
    }
    // Spacing does not hide a phrase.
    let text = format!("{title} {body}").split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    if blocklist.iter().any(|phrase| text.contains(phrase.as_str())) {
        return Err(Spam::Blocked);
    }
    Ok(())
}

/// What stands for a submission's text: case and spacing do not make it
/// new.
pub fn fingerprint(title: &str, body: &str) -> [u8; 32] {
    let normal = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let digest = digest::digest(&digest::SHA256, format!("{}\n{}", normal(title), normal(body)).as_bytes());
    let mut key = [0; 32];
    key.copy_from_slice(digest.as_ref());
    key
}

/// What became of a submission.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// It is being filed right now.
    Filing,
    /// GitHub was asked, and its answer never came: the issue may exist.
    /// `id` is the hidden marker in its text, to find it by; the screenshot
    /// stays stored under `screenshot`, and `slot` is the place it holds in
    /// everybody's hour.
    Unknown {
        id: String,
        screenshot: Option<String>,
        slot: Instant,
    },
    Filed {
        url: String,
        number: u64,
    },
}

/// What was sent lately, to refuse the same text again and to finish what
/// was left unknown.
#[derive(Default)]
pub struct Recent(VecDeque<([u8; 32], Instant, Outcome)>);

impl Recent {
    pub fn outcome(&mut self, key: &[u8; 32], now: Instant) -> Option<Outcome> {
        while self.0.front().is_some_and(|(_, time, _)| now.duration_since(*time) >= REMEMBER) {
            self.0.pop_front();
        }
        self.0.iter().find(|(seen, _, _)| seen == key).map(|(_, _, outcome)| outcome.clone())
    }

    /// Records or replaces a submission's outcome.
    pub fn set(&mut self, key: [u8; 32], outcome: Outcome, now: Instant) {
        if let Some(known) = self.0.iter_mut().find(|(seen, _, _)| *seen == key) {
            known.2 = outcome;
            return;
        }
        if self.0.len() >= REMEMBERED {
            self.0.pop_front();
        }
        self.0.push_back((key, now, outcome));
    }

    /// Forgets a submission that was certainly not filed, so it can be
    /// sent again.
    pub fn forget(&mut self, key: &[u8; 32]) {
        self.0.retain(|(seen, _, _)| seen != key);
    }
}

/// Keeps `@name` from notifying people: the relay must not let a stranger
/// ping anyone on GitHub as the bot. A zero-width space after the `@` leaves
/// the text readable.
pub fn defuse_mentions(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut previous = None::<char>;
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        out.push(character);
        if character == '@'
            && !previous.is_some_and(char::is_alphanumeric)
            && characters.peek().is_some_and(|next| next.is_ascii_alphanumeric())
        {
            out.push('\u{200b}');
        }
        previous = Some(character);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checked(title: &str, body: &str, honeypot: &str) -> Result<(), Spam> {
        check(title, body, honeypot, 10, 2, &["casino".into(), "buy followers".into()])
    }

    #[test]
    fn accepts_ordinary_feedback() {
        assert_eq!(checked("Zoom is slow", "It stutters on my laptop, see https://example.org/video", ""), Ok(()));
    }

    #[test]
    fn rejects_the_lazy_kinds_of_spam() {
        assert_eq!(checked("Zoom is slow", "It stutters", "http://spam.example"), Err(Spam::Honeypot));
        assert_eq!(checked("Hi", "!!! ...", ""), Err(Spam::TooShort));
        assert_eq!(checked("Links", "http://a.example HTTPS://b.example www.c.example", ""), Err(Spam::TooManyLinks));
        assert_eq!(checked("Best CASINO in town", "Come and play today", ""), Err(Spam::Blocked));
        assert_eq!(checked("Hello there", "You can Buy\n  Followers here", ""), Err(Spam::Blocked));
    }

    #[test]
    fn remembers_identical_submissions_for_a_day() {
        let mut recent = Recent::default();
        let start = Instant::now();
        let key = fingerprint("Title", "The same text");
        assert_eq!(key, fingerprint("title", "the  same\ntext"));
        assert_ne!(key, fingerprint("Title", "Other text"));
        assert_eq!(recent.outcome(&key, start), None);
        recent.set(key, Outcome::Filing, start);
        assert_eq!(recent.outcome(&key, start), Some(Outcome::Filing));
        let filed = Outcome::Filed { url: "https://example.org/1".into(), number: 1 };
        recent.set(key, filed.clone(), start + Duration::from_secs(5));
        assert_eq!(recent.outcome(&key, start + Duration::from_secs(60)), Some(filed));
        assert_eq!(recent.outcome(&key, start + REMEMBER), None);
        let other = fingerprint("Again", "Could not be filed");
        recent.set(other, Outcome::Filing, start);
        recent.forget(&other);
        assert_eq!(recent.outcome(&other, start), None);
    }

    #[test]
    fn mentions_notify_nobody() {
        assert_eq!(defuse_mentions("thanks @octocat and @org/team"), "thanks @\u{200b}octocat and @\u{200b}org/team");
        assert_eq!(defuse_mentions("mail me@example.org, 5 @ 3"), "mail me@example.org, 5 @ 3");
    }
}
