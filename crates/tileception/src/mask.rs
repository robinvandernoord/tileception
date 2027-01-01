//! Hides private text before it is shown for review and sent: keys, tokens,
//! names and addresses. It works on patterns, so it misses things; whoever
//! sends the text still has to read it.
//!
//! What to look for was learned from `masker()` in t3os's `bin/t3os-doctor`
//! (<https://github.com/pingdotgg/t3os>, MIT).

use std::{
    net::{Ipv4Addr, Ipv6Addr},
    sync::LazyLock,
};

use regex::{Captures, Regex};

// Square brackets: GitHub reads `<user>` as an HTML tag and shows nothing.
const KEY: &str = "[private key]";
const CREDENTIALS: &str = "[credentials]";
const TOKEN: &str = "[token]";
const EMAIL: &str = "[email]";
const MAC: &str = "[MAC address]";
const ADDRESS: &str = "[IP address]";
const HOST: &str = "[host]";
const USER: &str = "[user]";

/// Names that say nothing about anyone, such as the host names installers
/// suggest. Masking them would only garble the text, or the placeholders.
const GENERIC: &[&str] = &[
    "localhost",
    "local",
    "localdomain",
    "linux",
    "computer",
    "desktop",
    "laptop",
    "tileception", //
    "debian",
    "ubuntu",
    "fedora",
    "arch",
    "archlinux",
    "archiso",
    "cachyos",
    "manjaro",
    "endeavouros",
    "nixos",
    "opensuse",
    "linuxmint",
    "mint",
    "pop-os",
    "zorin",
    "elementary",
    "kali",
    "gentoo",
    "raspberrypi", //
    "root",
    "user",
    "admin",
    "host",
    "private",
    "key",
    "credentials",
    "token",
    "email",
    "mac",
    "ip",
    "address",
];

/// A pattern of this module, which its tests all run.
fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("the pattern is valid")
}

static KEY_BEGIN: LazyLock<Regex> = LazyLock::new(|| pattern(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----"));
static KEY_END: LazyLock<Regex> = LazyLock::new(|| pattern(r"-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----"));
/// A line of a key's text, or one of the headers above it, maybe quoted or
/// numbered. Keys in JSON have `\n` for their line ends.
static KEY_LINE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"^[\s>|]*(?:\d+[\s:|]+)?(?:[A-Za-z0-9+/=\\"',]*|[A-Za-z-]+: .*)\s*$"#));
static KEY_ON_LINE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"^(?:(?:\\[rn]|\s)*[A-Za-z0-9+/=\\]{16,})+(?:\s+[A-Za-z0-9+/]*={1,2})?"));

/// A password may hold any of `/?#@`, so with one it goes on to the last `@`,
/// even if that hides the host too. An apostrophe is valid in a login, so
/// it ends none, even where it closes a quoted URL before the `@`.
static URL_LOGIN: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"([A-Za-z][A-Za-z0-9+.-]*://)([^\s/:@"`]*:[^\s"`]+|[^\s/?#"`]+)@"#));
static PORT: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[^:]*:\d{1,5}[/?#]"));
/// The value goes on to where the URL ends, so it can hold apostrophes.
static URL_PARAMETER: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r#"(?i)([?&#](?:(?:access|auth|refresh|id)_?token|token|api_?key|key|(?:client_?)?secret|password|passwd|pwd|auth|sig|signature|x-amz-(?:signature|credential|security-token))=)([^\s&#"`<>\[]+)"#,
    )
});
/// The apostrophe that closes a quoted URL, with the punctuation after it.
static URL_CLOSE: LazyLock<Regex> = LazyLock::new(|| pattern(r"'[')\]},.;:!?]*$"));

static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"\bsk-[\w-]{16,}", // OpenAI, Anthropic
        r"|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_\w{20,}",
        r"|gl(?:pat|dt|rt|rtr|cbt|ptt|ft|soat|oas|agent|imt)-[\w-]{16,}(?:\.[\w-]+)*",
        r"|xox[a-z](?:\.xox[a-z])?-[\w-]{10,}|xapp-[\w-]{10,}",
        r"|npm_[A-Za-z0-9]{30,}|hf_[A-Za-z0-9]{30,}",
        r"|AIza[\w-]{30,}|ya29\.[\w-]{20,}|GOCSPX-[\w-]{20,}",
        r"|\b(?:AKIA|ASIA|ABIA|ACCA)[A-Z0-9]{16}\b",
        r"|tskey-[\w-]{8,}",
        r"|(?:sk|pk|rk)_(?:live|test)_\w{10,}|whsec_[\w+/=]{16,}",
        r"|\beyJ[\w-]{5,}(?:\.[\w-]*){2,4}", // JWT
    ))
});
/// Values that only what stands before them gives away.
static LABELLED_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r#"(?i)(\bauthorization["']?\s*[:=]\s*["']?(?:basic|bearer|token)\s+"#,
        r#"|\baws_(?:secret_access_key|session_token)["']?\s*[:=]\s*["']?"#,
        r#"|hooks\.slack\.com/(?:services|workflows)/)[^\s"'`\[]+"#,
    ))
});
static BEARER: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)(\bbearer\s+)([\w.~+/=-]{16,})"));

static HOMES: LazyLock<Regex> = LazyLock::new(|| pattern(r"(/(?:home|Users)/)\w(?:[\w.@+-]*[\w+-])?"));
static EMAILS: LazyLock<Regex> = LazyLock::new(|| pattern(r"[\w.+%-]+@[\w-]+(?:\.[\w-]+)*\.([\w-]+)"));
/// `getty@tty1.service` is no email address.
const UNITS: [&str; 11] =
    ["service", "socket", "timer", "mount", "automount", "target", "slice", "scope", "device", "path", "swap"];

static MACS: LazyLock<Regex> = LazyLock::new(|| {
    let hex = "[0-9A-Fa-f]{2}";
    // BlueZ writes dev_AA_BB_CC_DD_EE_FF.
    pattern(&["[:]", "-", "_"].map(|separator| format!("(?:{hex}{separator}){{5}}{hex}")).join("|"))
});
/// Firewall logs write the whole link header as one row: both addresses and
/// the EtherType. Its length depends on the kind of link.
static MAC_FIELD: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)(\bMAC=)[0-9a-f]{2}:[0-9a-f:]+"));
/// The names systemd gives network interfaces after their MAC address.
static MAC_NAMES: LazyLock<Regex> = LazyLock::new(|| pattern(r"\b((?:en|wl|ww)x)[0-9a-f]{12}\b"));
static IPV6: LazyLock<Regex> = LazyLock::new(|| pattern(r"[0-9A-Fa-f:.]*:[0-9A-Fa-f:.]*:[0-9A-Fa-f:.]*"));
static IPV4: LazyLock<Regex> = LazyLock::new(|| pattern(r"[0-9]+(?:\.[0-9]+)+"));

pub struct Masker {
    home: Option<Regex>,
    /// The longest first: one can be part of another.
    names: Vec<(Regex, &'static str)>,
}

impl Masker {
    /// Masks what belongs to this user on this computer, besides what is
    /// private anywhere.
    pub fn for_this_computer() -> Self {
        let home = std::env::var("HOME").unwrap_or_default();
        let user = crate::builtin_lock::current_user().unwrap_or_default();
        let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        Self::new(&home, &user, &host)
    }

    fn new(home: &str, user: &str, host: &str) -> Self {
        let home = home.trim_end_matches('/');
        let host = host.trim();
        let short = host.split('.').next().unwrap_or_default();
        // A host's short name also hides the domain behind it.
        let mut names = vec![(host, HOST, r"(?:\.[\w-]+)*"), (short, HOST, r"(?:\.[\w-]+)*"), (user.trim(), USER, "")];
        names.retain(|(name, ..)| {
            // One letter says nothing, and is all over the text.
            name.chars().nth(1).is_some() && !GENERIC.contains(&name.to_lowercase().as_str())
        });
        names.sort_by_key(|(name, ..)| std::cmp::Reverse(name.len()));
        Self {
            home: (!home.is_empty()).then(|| pattern(&regex::escape(home))),
            names: names
                .into_iter()
                .map(|(name, placeholder, rest)| (pattern(&format!("(?i){}{rest}", regex::escape(name))), placeholder))
                .collect(),
        }
    }

    /// `text` with what is private replaced by what it was. Masking twice
    /// changes nothing more.
    pub fn mask(&self, text: &str) -> String {
        let text = mask_keys(text);
        let text = URL_LOGIN.replace_all(&text, |found: &Captures| {
            let (whole, scheme, login) = (&found[0], &found[1], &found[2]);
            // http://localhost:3000/@name has a port, not a password.
            if login == CREDENTIALS || PORT.is_match(login) {
                whole.to_string()
            } else {
                format!("{scheme}{CREDENTIALS}@")
            }
        });
        let text = URL_PARAMETER.replace_all(&text, |found: &Captures| {
            let (name, value) = (&found[1], &found[2]);
            // Before another parameter, the URL goes on: nothing closes it.
            let goes_on = text[found.get_match().end()..].starts_with(['&', '#']);
            let close = URL_CLOSE.find(value).filter(|_| !goes_on).map_or("", |close| close.as_str());
            if close == value { found[0].to_string() } else { format!("{name}{TOKEN}{close}") }
        });
        let text = LABELLED_TOKEN.replace_all(&text, format!("${{1}}{TOKEN}"));
        let text = TOKENS.replace_all(&text, TOKEN);
        let text = BEARER.replace_all(&text, |found: &Captures| {
            // "bearer authentication" is no token.
            let token = &found[2];
            if token.len() >= 24 || token.contains(|character: char| character.is_ascii_digit()) {
                format!("{}{TOKEN}", &found[1])
            } else {
                found[0].to_string()
            }
        });
        let mut text = text.into_owned();
        if let Some(home) = &self.home {
            text = replace_where(home, &text, "~", |before, after| {
                !before.ends_with(|character: char| joins(character) || matches!(character, '.' | '-' | '_'))
                    && !after.starts_with(|character: char| joins(character) || matches!(character, '-' | '_'))
            });
        }
        let text = HOMES.replace_all(&text, format!("${{1}}{USER}"));
        let text = EMAILS.replace_all(&text, |found: &Captures| {
            let end = &found[1];
            // Packages have versions there: react@18.3.1.
            if UNITS.contains(&end) || end.chars().count() < 2 || !end.starts_with(char::is_alphabetic) {
                found[0].to_string()
            } else {
                EMAIL.to_string()
            }
        });
        let text = MAC_FIELD.replace_all(&text, format!("${{1}}{MAC}"));
        let text = replace_where(&MACS, &text, MAC, |before, after| {
            // Longer rows are fingerprints and dates.
            !before.ends_with(|character: char| joins(character) || character == ':')
                && !after.starts_with(|character: char| joins(character) || character == ':')
        });
        let text = MAC_NAMES.replace_all(&text, format!("${{1}}{MAC}"));
        let text = mask_ipv6(&text);
        let mut text = mask_ipv4(&text);
        for (name, placeholder) in &self.names {
            text = replace_where(name, &text, placeholder, |before, after| {
                !before.ends_with(joins) && !after.starts_with(joins)
            });
        }
        text
    }
}

/// Whether a character next to a match makes both one word.
fn joins(character: char) -> bool {
    character.is_alphanumeric()
}

/// Replaces matches whose surroundings, the text before and after, pass.
fn replace_where(pattern: &Regex, text: &str, with: &str, fits: impl Fn(&str, &str) -> bool) -> String {
    pattern
        .replace_all(text, |found: &Captures| {
            let found = found.get_match();
            if fits(&text[..found.start()], &text[found.end()..]) { with } else { found.as_str() }.to_string()
        })
        .into_owned()
}

/// Replaces private key blocks. One without its end goes on for as long as
/// the lines look like a key.
fn mask_keys(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(begin) = KEY_BEGIN.find(rest) {
        let after = &rest[begin.end()..];
        let length = KEY_END.find(after).map_or_else(|| key_length(after), |end| Some(end.end()));
        out.push_str(&rest[..begin.start()]);
        // Only the line that starts a key, as in an explanation.
        out.push_str(if length.is_some() { KEY } else { begin.as_str() });
        rest = &after[length.unwrap_or(0)..];
    }
    out + rest
}

/// How much of what follows a key's first line belongs to the key.
fn key_length(after: &str) -> Option<usize> {
    let mut lines = after.split_inclusive('\n');
    let first = lines.next()?;
    let mut end = KEY_ON_LINE.find(first).map_or(0, |key| key.end());
    if end < first.trim_end().len() {
        return (end > 0).then_some(end);
    }
    let mut seen = first.len();
    for line in lines {
        if !KEY_LINE.is_match(line.trim_end()) {
            break;
        }
        if !line.trim().is_empty() {
            end = seen + line.trim_end().len();
        }
        seen += line.len();
    }
    (end > 0).then_some(end)
}

fn mask_ipv6(text: &str) -> String {
    IPV6.replace_all(text, |found: &Captures| {
        let found = found.get_match();
        let whole = found.as_str();
        // Part of a word, as in std::fs: only what the colons part from it counts.
        let mut start = 0;
        if text[..found.start()].ends_with(joins) {
            start = whole.find(':').unwrap_or(0);
        }
        let mut end = whole.len();
        if text[found.end()..].starts_with(joins) {
            end = whole.rfind(':').map_or(0, |colon| colon + 1);
        }
        if start >= end {
            return whole.to_string();
        }
        // `addr:fe80::1` and a sentence's own colon or full stop.
        let mut address = &whole[start..end];
        if address.starts_with(':') && !address.starts_with("::") {
            address = &address[1..];
            start += 1;
        }
        while address.parse::<Ipv6Addr>().is_err() && address.ends_with(['.', ':']) {
            address = &address[..address.len() - 1];
        }
        match address.parse::<Ipv6Addr>() {
            Ok(parsed) if identifies(parsed) => {
                format!("{}{ADDRESS}{}", &whole[..start], &whole[start + address.len()..])
            }
            _ => whole.to_string(),
        }
    })
    .into_owned()
}

/// Whether the address is in a range that is in use: global, local or
/// multicast, or an IPv4 address inside one. The rest are not addresses but
/// code, such as `f32::EF`, and the loopback and unspecified ones.
fn identifies(address: Ipv6Addr) -> bool {
    match address.segments() {
        [0, 0, 0, 0, 0, 0xffff, ..] => address.to_ipv4_mapped().is_some_and(identifies_v4),
        [0x64, 0xff9b, ..] => true,
        [first, ..] => matches!(first, 0x2000..=0x3fff | 0xfc00..=0xffff),
    }
}

fn identifies_v4(address: Ipv4Addr) -> bool {
    !address.is_loopback() && !address.is_unspecified()
}

fn mask_ipv4(text: &str) -> String {
    IPV4.replace_all(text, |found: &Captures| {
        let found = found.get_match();
        // Joined to a letter it is a version: v1.2.3.4, 25.2.8-0ubuntu0.25.10.1.
        let version = text[..found.start()].ends_with(char::is_alphabetic);
        match found.as_str().parse::<Ipv4Addr>() {
            Ok(address) if !version && identifies_v4(address) => ADDRESS,
            _ => found.as_str(),
        }
        .to_string()
    })
    .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn masker() -> Masker {
        Masker::new("/home/robin", "robin", "workbench.example.org\n")
    }

    #[track_caller]
    fn masks(text: &str, expected: &str) {
        let masker = masker();
        let masked = masker.mask(text);
        assert_eq!(masked, expected);
        assert_eq!(masker.mask(&masked), masked, "masking twice changes nothing");
    }

    #[track_caller]
    fn keeps(text: &str) {
        masks(text, text);
    }

    #[test]
    fn masks_private_keys() {
        let body = "b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQ\nAAAAB3NzaC1yc2E=";
        for kind in ["OPENSSH ", "RSA ", "", "ENCRYPTED "] {
            masks(
                &format!("Key:\n-----BEGIN {kind}PRIVATE KEY-----\n{body}\n-----END {kind}PRIVATE KEY-----\nDone."),
                "Key:\n[private key]\nDone.",
            );
        }
        // Without its end.
        masks(
            &format!("-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n\n{body}\n\nThat is the key."),
            "[private key]\n\nThat is the key.",
        );
        masks(&format!("-----BEGIN PRIVATE KEY-----\n> {body}"), "[private key]");
        masks(r#"{"key": "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0\n"}"#, r#"{"key": "[private key]"}"#);
        keeps("It starts with `-----BEGIN OPENSSH PRIVATE KEY-----` and is long.");
        keeps("-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkqhkiG9w0BAQ\n-----END PUBLIC KEY-----");
    }

    #[test]
    fn masks_credentials_in_urls() {
        masks(
            "git clone https://ann:hunter2@git.example.com/x.git",
            "git clone https://[credentials]@git.example.com/x.git",
        );
        masks("postgres://app:p@ss/w#rd@db:5432/main", "postgres://[credentials]@db:5432/main");
        masks("redis://:secret@cache", "redis://[credentials]@cache");
        masks("https://x.org/a?user=1&access_token=abc123&b=2", "https://x.org/a?user=1&access_token=[token]&b=2");
        // An apostrophe is valid in a login, and also quotes URLs.
        masks("https://alice:pa'ss@intranet", "https://[credentials]@intranet");
        masks("https://o'neil:secret@intranet", "https://[credentials]@intranet");
        masks("https://o'neil@intranet/x", "https://[credentials]@intranet/x");
        masks("curl 'https://alice:pa'ss@intranet/x' -v", "curl 'https://[credentials]@intranet/x' -v");
        masks("'https://x.org/a?token=ab'cd' -v", "'https://x.org/a?token=[token]' -v");
        // Only at the end of the URL does it close one.
        masks("https://x.org/a?password=ab'-temporary-pass", "https://x.org/a?password=[token]");
        masks("'https://x.org/a?password=ab'-temporary-pass' -v", "'https://x.org/a?password=[token]' -v");
        for rest in ["'.c", "',c", "')c", "'/c", "'!c", "''c", "'~", "'$c'd"] {
            masks(&format!("https://x.org/a?password=ab{rest} x"), "https://x.org/a?password=[token] x");
        }
        masks("https://x.org/a?password=ab'!&b=2", "https://x.org/a?password=[token]&b=2");
        masks("get('https://x.org/a?token=ab'), then", "get('https://x.org/a?token=[token]'), then");
        masks("{'url': 'https://x.org/a?token=ab'}", "{'url': 'https://x.org/a?token=[token]'}");
        keeps("curl 'https://x.org/a?token=' -v");
        keeps("curl 'https://x.org/a' 'http://localhost:3000/@name'");
        keeps("https://unpkg.com/react@18.3.1/index.js");
        keeps("http://localhost:3000/@name");
        keeps("https://example.com/search?q=token");
    }

    #[test]
    fn masks_tokens() {
        // Put together here, so that secret scanners leave this file alone.
        let long = "aB3dE6gH9jK2mN5pQ8rS1tU4vW7xY0zA3cD6";
        for prefix in [
            "ghp_",
            "gho_",
            "github_pat_",
            "glpat-",
            "sk-",
            "sk-ant-api03-",
            "sk-proj-",
            "xoxb-",
            "xapp-",
            "npm_",
            "hf_",
            "AIza",
            "tskey-auth-",
            "sk_live_",
            "rk_test_",
            "whsec_",
        ] {
            masks(&format!("TOKEN={prefix}{long}, then"), "TOKEN=[token], then");
        }
        masks(&format!("id {}{}", "AKIA", "IOSFODNN7EXAMPLE"), "id [token]");
        masks(&format!("{}.{}.{long}", "eyJhbGciOiJIUzI1NiJ9", "eyJzdWIiOiIxIn0"), "[token]");
        masks("Authorization: Bearer abc", "Authorization: Bearer [token]");
        masks("-H 'Authorization: Basic dXNlcjpwYXNz'", "-H 'Authorization: Basic [token]'");
        masks(&format!("bearer {long}"), "bearer [token]");
        masks("aws_secret_access_key = wJalrXUtnFEMI/K7", "aws_secret_access_key = [token]");
        keeps("Use bearer authentication, or a bearer token.");
        keeps("disk-usage-of-a-long-directory-name, npm_config_registry, risk-assessment-of-everything");
    }

    #[test]
    fn masks_home_folders() {
        masks("/home/robin/.config and /home/robin.", "~/.config and ~.");
        masks("file:///home/robin/a.txt", "file://~/a.txt");
        masks("/home/ann/x, /Users/ann.b/y and /home/robinson", "/home/[user]/x, /Users/[user]/y and /home/[user]");
        masks("/var/home/robin/x", "/var/home/[user]/x");
        assert_eq!(Masker::new("/data/me/", "", "").mask("/data/me/x /data/mean"), "~/x /data/mean");
        keeps("/home and /usr/share/misc/pci.ids, ~/.config/tileception/config.toml");
    }

    #[test]
    fn masks_email_addresses() {
        masks("Mail ann.b+x@mail.example.co.uk.", "Mail [email].");
        masks("<ann@example.com>", "<[email]>");
        keeps("getty@tty1.service, user@1000.service, react@18.3.1 and @name");
    }

    #[test]
    fn masks_mac_addresses() {
        masks("link/ether 3c:7c:3f:1E:22:0a brd", "link/ether [MAC address] brd");
        masks("3c-7c-3f-1e-22-0a", "[MAC address]");
        masks("/org/bluez/hci0/dev_3C_7C_3F_1E_22_0A", "/org/bluez/hci0/dev_[MAC address]");
        masks("enx3c7c3f1e220a wlx3c7c3f1e220a", "enx[MAC address] wlx[MAC address]");
        // Firewall logs: both addresses and the EtherType, or a tunnel's header.
        masks(
            "IN=eth0 OUT= MAC=3c:7c:3f:1e:22:0a:00:11:22:33:44:55:08:00 SRC=10.0.0.5 DST=10.0.0.6 LEN=60",
            "IN=eth0 OUT= MAC=[MAC address] SRC=[IP address] DST=[IP address] LEN=60",
        );
        masks("MAC=3c:7c:3f:1e:22:0a:00:11:2", "MAC=[MAC address]");
        masks("MACSRC=3c:7c:3f:1e:22:0a MACPROTO=0800", "MACSRC=[MAC address] MACPROTO=0800");
        keeps("IN=lo OUT= MAC= LEN=60");
        keeps("2026-12-31-23-59-58, enp4s0, wlan0");
    }

    #[test]
    fn masks_ip_addresses() {
        masks("192.168.1.20:22, 10.0.0.5/24.", "[IP address]:22, [IP address]/24.");
        masks("inet6 fe80::3e7c:3fff:fe1e:220a/64", "inet6 [IP address]/64");
        masks(
            "[2001:db8::1]:443, 2001:db8::2: down. fd12:3456::1.",
            "[[IP address]]:443, [IP address]: down. [IP address].",
        );
        masks("addr:fe80::1%eth0 and ::ffff:10.0.0.5", "addr:[IP address]%eth0 and [IP address]");
        // They identify nobody.
        keeps("127.0.0.1:8080, 0.0.0.0, ::1, [::]:22 and ::ffff:127.0.0.1");
    }

    #[test]
    fn masks_host_and_user_names() {
        masks("robin@workbench:~$ ssh Robin@WORKBENCH", "[user]@[host]:~$ ssh [user]@[host]");
        masks("workbench.example.org, Workbench.local and workbench.", "[host], [host] and [host].");
        masks("home-robin-.cache.mount, robin_backup", "home-[user]-.cache.mount, [user]_backup");
        keeps("robinson, workbenches and a robinia");
        // The longest first, or the rest of it stays.
        assert_eq!(Masker::new("", "ann", "ann-pc").mask("ann on ann-pc"), "[user] on [host]");
        // Names that say nothing, or are in the placeholders.
        for name in ["", "localhost", "ubuntu", "user", "host", "a"] {
            let text = "OS: ubuntu. A user on localhost, a host: [user]";
            assert_eq!(Masker::new("", name, name).mask(text), text);
        }
    }

    #[test]
    fn keeps_what_is_not_private() {
        keeps("At 12:34:56, 12:34 or 2026-12-31T23:59:58.123+01:00");
        keeps("Tileception 0.34.0, kernel 7.3.0-15-generic, v1.2.3.4, 1.2.3.4.5, Mesa 25.2.8-0ubuntu0.25.10.1");
        keeps("f32::MAX, f32::EF, std::fs::read, core::f64::consts::E, a::b, abc::def, Vec::<u8>::new()");
        keeps("/usr/lib/x86_64-linux-gnu/libEGL.so.1 and crates/tileception/src/mask.rs:12:34");
        keeps("3840x2160 at 1.5, 16:9, NVIDIA 580.95.05, AMD Strix Halo (1002:1586)");
        keeps("");
    }

    #[test]
    fn masks_what_this_computer_says() {
        let home = std::env::var("HOME").unwrap_or_default();
        if home.starts_with("/home/") {
            assert_eq!(Masker::for_this_computer().mask(&format!("{home}/x")), "~/x");
        }
    }
}
