//! Install the age key once per machine to unlock encrypted files without prompts. The file layer
//! currently uses one age key.
//!
//! The private key is at `$XDG_DATA_HOME/tileception/private/age.key`. Before encrypting, check
//! the store's public key so other machines can decrypt the result. Errors omit key material.

use std::fs::OpenOptions;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use bech32::primitives::decode::CheckedHrpstring;
use bech32::{Bech32, Hrp};
use curve25519_dalek::MontgomeryPoint;

use crate::machine::private_folder;
use crate::{Machine, Store, store};

/// Provides keys for encrypted config files.
pub trait Secrets {
    /// Returns the key information needed to decrypt files or an error explaining why decryption
    /// is unavailable.
    fn unlock(&self) -> Result<Unlock, String>;

    /// Returns key information as in [`Secrets::unlock`] and checks that other machines can
    /// decrypt what this machine encrypts.
    fn encrypt(&self) -> Result<Unlock, String>;
}

/// Key information for config file encryption and decryption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unlock {
    Age {
        /// The file with the private key.
        identity: PathBuf,
        /// The public key to encrypt to, once the store has one.
        recipient: Option<String>,
    },
}

/// The age key file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgeKey {
    key: PathBuf,
    recipient: PathBuf,
}

const HRP_SECRET: Hrp = Hrp::parse_unchecked("age-secret-key-");
const HRP_PUBLIC: Hrp = Hrp::parse_unchecked("age");

impl AgeKey {
    pub fn new(machine: &Machine, store: &Store) -> AgeKey {
        AgeKey { key: machine.age_key(), recipient: store.recipient_file() }
    }

    /// Imports `file` as this machine's key. Rejects a key that differs from the local key or does
    /// not match the store's public key. If the store has no public key, uses the imported key's
    /// public half as the recipient.
    pub fn import(&self, file: &Path) -> Result<(), String> {
        let text = std::fs::read_to_string(file).map_err(|error| format!("{}: {error}", file.display()))?;
        let secret = secret_key(&text).map_err(|error| format!("{}: {error}", file.display()))?;
        let public = public_key(&secret)?;
        let expected = self.store_recipient()?;
        if expected.as_ref().is_some_and(|expected| *expected != public) {
            return Err(format!("{}: {}", file.display(), self.mismatch()));
        }
        if self.key.symlink_metadata().is_ok() {
            if public_key(&self.read()?)? != public {
                return Err(format!("{} already has a different key. That key is still in place", self.key.display()));
            }
        } else {
            self.write(&secret, &public)?;
        }
        if expected.is_none() { self.write_recipient(&public) } else { Ok(()) }
    }

    /// Sets up the store's first public key. Reuses the local key if present. Refuses when the
    /// store already has a public key because its files require the matching private key.
    pub fn create(&self) -> Result<(), String> {
        if self.store_recipient()?.is_some() {
            return Err(format!(
                "the store already has a public key at {}. Import that key's matching private key file",
                self.recipient.display()
            ));
        }
        let public = if self.key.symlink_metadata().is_ok() {
            public_key(&self.read()?)?
        } else {
            let mut secret = [0u8; 32];
            getrandom::fill(&mut secret).map_err(|error| format!("could not generate a random key: {error}"))?;
            let public = public_key(&secret)?;
            self.write(&secret, &public)?;
            public
        };
        self.write_recipient(&public)
    }

    fn mismatch(&self) -> String {
        format!("the private key does not match the public key in {}", self.recipient.display())
    }

    /// Reads the private key from an owner-only file.
    fn read(&self) -> Result<[u8; 32], String> {
        let path = self.key.display();
        let found = self.key.symlink_metadata().map_err(|error| match error.kind() {
            ErrorKind::NotFound => format!("this machine has no age key at {path}"),
            _ => format!("{path}: {error}"),
        })?;
        let user = std::fs::metadata("/proc/self").map_err(|error| format!("/proc/self: {error}"))?.uid();
        if !found.is_file() {
            return Err(format!("{path}: the age key must be a regular file"));
        }
        if found.uid() != user {
            return Err(format!("{path}: the age key belongs to another user"));
        }
        if found.mode() & 0o7777 != 0o600 {
            return Err(format!("{path}: the age key requires mode 600. Run chmod 600 on the key file"));
        }
        let mut text = String::new();
        std::fs::File::open(&self.key)
            .and_then(|mut file| file.read_to_string(&mut text))
            .map_err(|error| format!("{path}: {error}"))?;
        secret_key(&text).map_err(|error| format!("{path}: {error}"))
    }

    fn write(&self, secret: &[u8; 32], public: &str) -> Result<(), String> {
        let failed = |error: std::io::Error| format!("{}: {error}", self.key.display());
        if let Some(dir) = self.key.parent() {
            private_folder(dir)?;
        }
        let secret = bech32::encode_upper::<Bech32>(HRP_SECRET, secret)
            .map_err(|_| "could not encode the private key".to_string())?;
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&self.key).map_err(failed)?;
        file.write_all(format!("# public key: {public}\n{secret}\n").as_bytes()).and_then(|()| file.sync_all()).map_err(
            |error| {
                // Remove the incomplete key so later imports do not treat it as a different key.
                let _ = std::fs::remove_file(&self.key);
                failed(error)
            },
        )
    }

    /// The store's public key, if it has one.
    fn store_recipient(&self) -> Result<Option<String>, String> {
        let text = match std::fs::read_to_string(&self.recipient) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("{}: {error}", self.recipient.display())),
        };
        let recipient = text.trim();
        // Omit the contents from errors because the file could contain a pasted private key.
        if !matches!(decode(recipient, HRP_PUBLIC), Some(key) if key.len() == 32) {
            return Err(format!("{}: not an age public key", self.recipient.display()));
        }
        Ok(Some(recipient.to_string()))
    }

    fn write_recipient(&self, public: &str) -> Result<(), String> {
        store::replace(&self.recipient, format!("{public}\n").as_bytes(), 0o666)
    }
}

impl Secrets for AgeKey {
    fn unlock(&self) -> Result<Unlock, String> {
        self.read()?;
        Ok(Unlock::Age { identity: self.key.clone(), recipient: self.store_recipient()? })
    }

    fn encrypt(&self) -> Result<Unlock, String> {
        let recipient = self
            .store_recipient()?
            .ok_or_else(|| format!("the store has no public key yet ({})", self.recipient.display()))?;
        if public_key(&self.read()?)? != recipient {
            return Err(format!("{}: {}", self.key.display(), self.mismatch()));
        }
        Ok(Unlock::Age { identity: self.key.clone(), recipient: Some(recipient) })
    }
}

fn decode(text: &str, expected: Hrp) -> Option<Vec<u8>> {
    let parsed = CheckedHrpstring::new::<Bech32>(text).ok()?;
    (parsed.hrp() == expected).then(|| parsed.byte_iter().collect())
}

/// Reads the single private key, skipping comments and blank lines.
fn secret_key(text: &str) -> Result<[u8; 32], String> {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#'));
    let (Some(line), None) = (lines.next(), lines.next()) else {
        return Err("expected exactly one age key".into());
    };
    decode(line, HRP_SECRET).and_then(|key| key.try_into().ok()).ok_or_else(|| "not an age key".into())
}

/// Returns the corresponding public key in age format.
fn public_key(secret: &[u8; 32]) -> Result<String, String> {
    let point = MontgomeryPoint::mul_base_clamped(*secret);
    bech32::encode::<Bech32>(HRP_PUBLIC, point.as_bytes()).map_err(|_| "could not encode the public key".into())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::testing::Sandbox;

    /// Test fixture generated with `age-keygen`. It protects no data.
    const KEY: &str = "AGE-SECRET-KEY-1LF945GMCQCGN6E786VAC7X32LY5DHLJCZQND43VXMAZLAFMLCQ2QTT3NM5";
    const PUBLIC: &str = "age1g4nwtc9ejpknnq3lfpxjqqhnxcpn498v0r34xx94exl2ddmryddqn6mjhw";

    fn mode(path: &Path) -> u32 {
        path.metadata().expect("there").permissions().mode() & 0o777
    }

    #[test]
    fn the_public_key_is_the_one_age_keygen_prints() {
        let secret = secret_key(&format!("# created: today\n# public key: x\n{KEY}\n")).expect("a key");
        assert_eq!(public_key(&secret).expect("public"), PUBLIC);
    }

    #[test]
    fn an_imported_key_is_private_and_never_replaced() {
        let sandbox = Sandbox::new();
        let key = AgeKey::new(&sandbox.machine, &sandbox.store);
        assert!(key.unlock().expect_err("no key").contains("no age key"));
        key.import(&sandbox.write("usb/age.key", KEY)).expect("imported");
        assert_eq!(mode(&sandbox.machine.age_key()), 0o600);
        assert_eq!(mode(&sandbox.machine.private_dir()), 0o700);
        assert_eq!(std::fs::read_to_string(sandbox.store.recipient_file()).expect("public").trim(), PUBLIC);
        key.import(&sandbox.home().join("usb/age.key")).expect("the same key again");
        assert!(key.encrypt().is_ok());

        // Clear the store recipient so the import only checks the existing local key.
        std::fs::remove_file(sandbox.store.recipient_file()).expect("removed");
        let other = Sandbox::new();
        AgeKey::new(&other.machine, &other.store).create().expect("created");
        let error = key.import(&other.machine.age_key()).expect_err("a different key");
        assert!(error.contains("already has a different key"), "{error}");
        assert!(sandbox.read(".local/share/tileception/private/age.key").contains(KEY));
    }

    #[test]
    fn a_key_is_only_made_for_a_store_without_one() {
        let sandbox = Sandbox::new();
        let key = AgeKey::new(&sandbox.machine, &sandbox.store);
        key.create().expect("created");
        assert!(matches!(key.encrypt(), Ok(Unlock::Age { recipient: Some(_), .. })));
        assert!(key.create().expect_err("has one").contains("matching private key file"));
    }

    #[test]
    fn a_key_that_does_not_belong_to_the_store_cannot_encrypt() {
        let sandbox = Sandbox::new();
        let key = AgeKey::new(&sandbox.machine, &sandbox.store);
        key.create().expect("created");
        std::fs::write(sandbox.store.recipient_file(), PUBLIC).expect("written");
        assert!(key.encrypt().expect_err("another key").contains("does not match"));
        // It may still be able to read something.
        assert!(key.unlock().is_ok());
        let fresh = Sandbox::new();
        std::fs::write(fresh.store.recipient_file(), PUBLIC).expect("written");
        let error =
            AgeKey::new(&fresh.machine, &fresh.store).import(&sandbox.machine.age_key()).expect_err("another key");
        assert!(error.contains("does not match"), "{error}");
        assert!(!fresh.machine.age_key().exists());
    }

    #[test]
    fn a_key_others_can_read_or_a_link_is_refused_without_quoting_it() {
        let sandbox = Sandbox::new();
        let key = AgeKey::new(&sandbox.machine, &sandbox.store);
        key.import(&sandbox.write("usb/age.key", KEY)).expect("imported");
        let path = sandbox.machine.age_key();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("mode");
        assert!(key.unlock().expect_err("readable").contains("chmod 600"));
        std::fs::remove_file(&path).expect("removed");
        std::os::unix::fs::symlink(sandbox.home().join("usb/age.key"), &path).expect("link");
        assert!(key.unlock().expect_err("a link").contains("regular file"));

        let broken = format!("{}Q", &KEY[..KEY.len() - 1]);
        let error = key.import(&sandbox.write("usb/broken.key", &broken)).expect_err("broken");
        assert!(error.contains("not an age key") && !error.contains("AGE-SECRET"), "{error}");
        // A private key pasted in the store's file is not repeated either.
        std::fs::write(sandbox.store.recipient_file(), KEY).expect("written");
        let error = key.create().expect_err("not public");
        assert!(error.contains("not an age public key") && !error.contains("AGE-SECRET"), "{error}");
    }
}
