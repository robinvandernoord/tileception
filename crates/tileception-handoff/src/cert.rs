//! The certificate of the WebTransport listener, which the machine and the
//! browser client derive on their own, so the page can pin it by hash
//! (`serverCertificateHashes`) without being told anything first: no QR
//! code, no fingerprint to type.
//!
//! Browsers accept a pinned certificate only if it is valid for at most 14
//! days and uses ECDSA P-256. Time is cut into weeks counted from the Unix
//! epoch; the certificate of a week is valid from a day before it starts to
//! a day after it ends (9 days), so a clock that is a day off still finds
//! it. The page offers the hashes of the previous, current and next week.
//!
//! Everything is fixed except the dates and the serial number, which both
//! follow from the week: the key comes from a public seed and ECDSA signs
//! deterministically (RFC 6979). So the key is no secret, and the
//! certificate proves nothing about who answers. That is deliberate: the
//! certificate only has to satisfy the browser, and the handshake inside
//! the connection (SPAKE2 and Noise, as between machines) is what
//! authenticates.

use p256::{
    ecdsa::{Signature, SigningKey, signature::Signer},
    pkcs8::EncodePrivateKey,
};
use sha2::{Digest, Sha256};

/// The length of one window, in seconds: a week.
pub const WEEK: u64 = 7 * 24 * 60 * 60;
const DAY: u64 = 24 * 60 * 60;

/// Changing this changes every certificate, for every client at once.
const SEED: &[u8] = b"tileception-handoff web certificate 1";
const NAME: &str = "Tileception handoff";
const NAME_DNS: &str = "tileception-handoff.invalid";

pub struct Certificate {
    pub der: Vec<u8>,
    /// The private key as PKCS#8 DER.
    pub key: Vec<u8>,
    pub not_before: u64,
    pub not_after: u64,
}

pub fn week_of(unix: u64) -> u64 {
    unix / WEEK
}

/// The hashes a client offers at this time: of the previous, the current
/// and the next week, so a clock a day or so off still matches.
pub fn hashes_around(unix: u64) -> Vec<[u8; 32]> {
    let week = week_of(unix);
    [week.saturating_sub(1), week, week + 1].into_iter().map(|week| hash(&for_week(week))).collect()
}

fn signing_key() -> SigningKey {
    let scalar = Sha256::digest(SEED);
    // A SHA-256 digest is a valid P-256 scalar unless it is zero or at least
    // the group order, which has a chance of about 2^-32; the seed above is
    // known to give a valid one (see the tests).
    #[expect(clippy::expect_used, reason = "the fixed seed gives a valid key, as a test checks")]
    SigningKey::from_bytes(&scalar).expect("the seed gives a valid P-256 key")
}

/// The certificate for week `week`.
pub fn for_week(week: u64) -> Certificate {
    let key = signing_key();
    let (tbs, not_before, not_after) = to_be_signed(&key, week);
    let signature: Signature = key.sign(&tbs);
    let der = der(0x30, &[tbs, algorithm(), bit_string(signature.to_der().as_bytes())].concat());
    let key = key.to_pkcs8_der().map(|der| der.as_bytes().to_vec()).unwrap_or_default();
    Certificate { der, key, not_before, not_after }
}

/// A subjectAltName naming `NAME_DNS`. Browsers do not check the name of a
/// pinned certificate, but Chromium refuses to parse one without extensions.
fn extensions() -> Vec<u8> {
    let names = der(0x30, &der(0x82, NAME_DNS.as_bytes()));
    let alt_name = der(0x30, &[der(0x06, &[0x55, 0x1d, 0x11]), der(0x04, &names)].concat());
    der(0xa3, &der(0x30, &alt_name))
}

fn algorithm() -> Vec<u8> {
    der(0x30, &der(0x06, &ECDSA_WITH_SHA256))
}

/// The signed part of the certificate (TBSCertificate), and its dates.
fn to_be_signed(key: &SigningKey, week: u64) -> (Vec<u8>, u64, u64) {
    let not_before = week * WEEK - DAY;
    let not_after = (week + 1) * WEEK + DAY;
    let point = key.verifying_key().to_encoded_point(false);
    let name =
        der(0x30, &der(0x31, &der(0x30, &[der(0x06, &[0x55, 0x04, 0x03]), der(0x0c, NAME.as_bytes())].concat())));
    let public_key = der(
        0x30,
        &[der(0x30, &[der(0x06, &EC_PUBLIC_KEY), der(0x06, &PRIME256V1)].concat()), bit_string(point.as_bytes())]
            .concat(),
    );
    let tbs = der(
        0x30,
        &[
            der(0xa0, &der(0x02, &[2])),
            der(0x02, &positive(week)),
            algorithm(),
            name.clone(),
            der(0x30, &[utc_time(not_before), utc_time(not_after)].concat()),
            name,
            public_key,
            extensions(),
        ]
        .concat(),
    );
    (tbs, not_before, not_after)
}

pub fn hash(certificate: &Certificate) -> [u8; 32] {
    Sha256::digest(&certificate.der).into()
}

// 1.2.840.10045.4.3.2, 1.2.840.10045.2.1 and 1.2.840.10045.3.1.7.
const ECDSA_WITH_SHA256: [u8; 8] = [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
const EC_PUBLIC_KEY: [u8; 7] = [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const PRIME256V1: [u8; 8] = [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];

/// One DER element: tag, definite length, contents.
fn der(tag: u8, contents: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let length = contents.len();
    if length < 0x80 {
        out.push(length as u8);
    } else {
        let bytes: Vec<u8> = length.to_be_bytes().into_iter().skip_while(|byte| *byte == 0).collect();
        out.push(0x80 | bytes.len() as u8);
        out.extend(bytes);
    }
    out.extend_from_slice(contents);
    out
}

fn bit_string(bytes: &[u8]) -> Vec<u8> {
    der(0x03, &[&[0][..], bytes].concat())
}

/// The contents of a non-negative INTEGER: shortest form, with a leading
/// zero where the top bit would make it negative.
fn positive(value: u64) -> Vec<u8> {
    let mut bytes: Vec<u8> = value.to_be_bytes().into_iter().skip_while(|byte| *byte == 0).collect();
    if bytes.first().is_none_or(|byte| byte & 0x80 != 0) {
        bytes.insert(0, 0);
    }
    bytes
}

/// UTCTime, YYMMDDHHMMSSZ, which X.509 requires for years up to 2049.
fn utc_time(unix: u64) -> Vec<u8> {
    let (year, month, day) = civil(unix / DAY);
    assert!((1950..2050).contains(&year), "UTCTime only covers 1950 to 2049");
    let seconds = unix % DAY;
    let text =
        format!("{:02}{month:02}{day:02}{:02}{:02}{:02}Z", year % 100, seconds / 3600, seconds / 60 % 60, seconds % 60);
    der(0x17, text.as_bytes())
}

/// The calendar date of a day counted from 1970-01-01 (Howard Hinnant's
/// `civil_from_days`).
fn civil(days: u64) -> (u64, u64, u64) {
    let shifted = days + 719_468;
    let era = shifted / 146_097;
    let day_of_era = shifted % 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use p256::ecdsa::signature::Verifier;

    use super::*;

    #[test]
    fn the_same_week_gives_the_same_certificate() {
        assert_eq!(for_week(2950).der, for_week(2950).der);
        assert_ne!(for_week(2950).der, for_week(2951).der);
    }

    #[test]
    fn a_certificate_is_valid_for_less_than_fourteen_days() {
        let certificate = for_week(2950);
        assert!(certificate.not_after - certificate.not_before < 14 * DAY);
        assert!(certificate.not_before < 2950 * WEEK && certificate.not_after > 2951 * WEEK);
    }

    #[test]
    fn the_certificate_carries_a_valid_signature_of_its_body() {
        let key = signing_key();
        let (tbs, _, _) = to_be_signed(&key, 2950);
        let certificate = for_week(2950);
        let signature: Signature = key.sign(&tbs);
        key.verifying_key().verify(&tbs, &signature).expect("the signature verifies");
        let expected = der(0x30, &[tbs, algorithm(), bit_string(signature.to_der().as_bytes())].concat());
        assert_eq!(certificate.der, expected);
    }

    /// The hash the proof of concept's page pinned for week 2970, which
    /// Chrome and Vivaldi accepted.
    const EXPECTED_2970: &str = "60242272f7ade2ed67d016c2905b5e21a236bbab45b53a5a4e82b897a920f67a";

    #[test]
    fn the_hashes_stay_the_same() {
        // The page and every machine must derive the same certificate: a
        // change here changes it for all of them at once.
        let hex: String = hash(&for_week(2970)).iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(hex, EXPECTED_2970);
        assert_eq!(hashes_around(2950 * WEEK + 5).len(), 3);
        assert_eq!(hashes_around(2950 * WEEK + 5)[1], hash(&for_week(2950)));
    }

    #[test]
    fn dates_are_calendar_dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(19_723), (2024, 1, 1));
        assert_eq!(civil(20_801), (2026, 12, 14));
        assert_eq!(utc_time(0), der(0x17, b"700101000000Z"));
    }
}
