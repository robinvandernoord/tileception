//! How the store reaches another machine: a folder that the user's own tool
//! syncs, or a clone of a self-hosted git remote.
//!
//! Sync tools keep both versions of a file that changed on two machines at
//! once, as a conflict copy beside it. Applying such a store would pick one
//! of the two without anyone noticing, so [`receive`] refuses it and lists
//! the copies. What applies the store takes the [`Received`] it returns.

use std::path::{Path, PathBuf};

use crate::{Runner, Store};

/// Moves the store between this machine and the others.
pub trait Transport {
    /// Gets the other machines' changes. Called through [`receive`].
    fn receive(&self, store: &Store) -> Result<(), String>;

    /// Hands on this machine's changes. Called through [`send`].
    fn send(&self, store: &Store) -> Result<(), String>;
}

/// A store that was brought up to date and had no conflict copies. Only
/// [`receive`] makes one. A sync tool can change the folder at any time, so
/// what applies the store still looks for copies again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    root: PathBuf,
}

impl Received {
    /// Fails when `store` is another store than was received, or has got
    /// conflict copies since. Every apply starts with this.
    pub(crate) fn check(&self, store: &Store) -> Result<(), String> {
        if self.root != store.root {
            return Err(format!("{} was not received; {} was", store.root.display(), self.root.display()));
        }
        refuse_conflict_copies(store)
    }

    #[cfg(test)]
    pub(crate) fn for_store(store: &Store) -> Received {
        Received { root: store.root.clone() }
    }

    #[cfg(test)]
    pub(crate) fn for_tests() -> Received {
        Received { root: PathBuf::new() }
    }
}

/// Brings the store up to date and checks it. Everything that applies the
/// store needs the result.
pub fn receive(transport: &dyn Transport, store: &Store) -> Result<Received, String> {
    transport.receive(store)?;
    refuse_conflict_copies(store)?;
    Ok(Received { root: store.root.clone() })
}

/// Hands on what was captured, unless there are conflict copies.
pub fn send(transport: &dyn Transport, store: &Store) -> Result<(), String> {
    refuse_conflict_copies(store)?;
    transport.send(store)
}

/// Fails with every conflict copy in the store.
pub(crate) fn refuse_conflict_copies(store: &Store) -> Result<(), String> {
    let copies = conflict_copies(store)?;
    if copies.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = copies.iter().map(|path| format!("  {}", path.display())).collect();
    Err(format!(
        "the store has sync conflict copies; keep one version of each file and delete the copy:\n{}",
        list.join("\n")
    ))
}

/// The conflict copies that Syncthing (`x.sync-conflict-<date>-<device>.toml`),
/// Nextcloud and Dropbox (`x (conflicted copy <date>).toml`) left anywhere in
/// the store, sorted. Links are not followed.
pub fn conflict_copies(store: &Store) -> Result<Vec<PathBuf>, String> {
    fn walk(dir: &Path, found: &mut Vec<PathBuf>) -> Result<(), String> {
        let failed = |error: std::io::Error| format!("{}: {error}", dir.display());
        for entry in std::fs::read_dir(dir).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if name.contains(".sync-conflict-") || name.contains("conflicted copy") {
                found.push(entry.path());
            } else if name != ".git" && entry.file_type().map_err(failed)?.is_dir() {
                walk(&entry.path(), found)?;
            }
        }
        Ok(())
    }
    let mut found = Vec::new();
    walk(&store.root, &mut found)?;
    found.sort();
    Ok(found)
}

/// A folder that Syncthing, Nextcloud or another tool syncs. When it does so
/// is up to that tool.
pub struct Folder;

impl Transport for Folder {
    fn receive(&self, store: &Store) -> Result<(), String> {
        match std::fs::metadata(&store.root) {
            Ok(found) if found.is_dir() => Ok(()),
            Ok(_) => Err(format!("{}: the store has to be a folder", store.root.display())),
            Err(error) => Err(format!("{}: {error}", store.root.display())),
        }
    }

    fn send(&self, store: &Store) -> Result<(), String> {
        self.receive(store)
    }
}

/// A clone of a self-hosted git remote. Nothing is ever forced: a conflict is
/// undone and reported, for the user to resolve.
pub struct Git<'a> {
    pub runner: &'a dyn Runner,
    /// The remote, as `git clone` takes it.
    pub url: String,
    /// This machine's name, for the commit messages.
    pub host: String,
}

/// Runs git in a folder, without anything that asks: no password, passphrase,
/// host key or editor. A failure is put on one line, because the runner keeps
/// only the last one and git explains itself in several. A fresh machine has
/// no name to commit with yet.
const GIT: &str = r#"dir=$1; shift
export GIT_TERMINAL_PROMPT=0 GIT_ASKPASS=true SSH_ASKPASS=true GIT_EDITOR=true
export GIT_SSH_COMMAND="${GIT_SSH_COMMAND:-ssh} -oBatchMode=yes"
for key in name email; do
  git -C "$dir" config "user.$key" >/dev/null || set -- -c "user.$key=tileception" "$@"
done
exec 3>&1
errors=$(git -C "$dir" -c commit.gpgSign=false "$@" 2>&1 >&3) || {
  printf '%s\n' "$errors" | tr '\n' ' ' >&2; exit 1
}"#;

impl Git<'_> {
    fn git(&self, dir: &Path, args: &[&str]) -> Result<String, String> {
        let dir = dir.to_string_lossy();
        let mut all = vec!["-c", GIT, "sh", &dir];
        all.extend_from_slice(args);
        self.runner.run("sh", &all).map_err(|error| {
            let error = error.strip_prefix("sh: ").unwrap_or(&error).trim();
            format!("git {}: {}", args[0], without_credentials(error))
        })
    }

    /// Clones the remote, or checks that the clone is of this remote.
    fn clone_once(&self, store: &Store) -> Result<(), String> {
        let root = &store.root;
        if root.join(".git").exists() {
            let origin = self.git(root, &["config", "--get", "remote.origin.url"]).unwrap_or_default();
            if origin.trim() != self.url {
                return Err(format!("{} is a clone of another remote", root.display()));
            }
            return Ok(());
        }
        if std::fs::read_dir(root).is_ok_and(|mut entries| entries.next().is_some()) {
            return Err(format!("{} is not empty and not a git clone", root.display()));
        }
        std::fs::create_dir_all(root).map_err(|error| format!("{}: {error}", root.display()))?;
        self.git(root, &["clone", "--", &self.url, "."]).map(|_| ())
    }

    /// Commits this machine's changes and puts them on top of the remote's.
    /// Returns the branch. After a conflict the clone is as it was, with the
    /// changes committed.
    fn update(&self, store: &Store) -> Result<String, String> {
        let root = &store.root;
        if ["rebase-merge", "rebase-apply", "MERGE_HEAD"].iter().any(|name| root.join(".git").join(name).exists()) {
            return Err(format!("{}: finish or abort the merge or rebase in it first", root.display()));
        }
        let branch = self.git(root, &["symbolic-ref", "--short", "HEAD"])?.trim().to_string();
        refuse_conflict_copies(store)?;
        if !self.git(root, &["status", "--porcelain"])?.is_empty() {
            self.git(root, &["add", "--all"])?;
            self.git(root, &["commit", "--quiet", "-m", &format!("Update from {}", self.host)])?;
        }
        self.git(root, &["fetch", "--quiet", "origin"])?;
        let remote = format!("refs/remotes/origin/{branch}");
        if self.git(root, &["rev-parse", "--verify", "--quiet", &remote]).is_err() {
            // A new remote, which has nothing yet.
            return Ok(branch);
        }
        if self.git(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_err() {
            self.git(root, &["merge", "--quiet", "--ff-only", &remote])?;
        } else if let Err(error) = self.git(root, &["rebase", "--quiet", &remote]) {
            let files = self.git(root, &["diff", "--name-only", "--diff-filter=U"]).unwrap_or_default();
            // Nothing to abort when it did not start.
            if root.join(".git/rebase-merge").exists() || root.join(".git/rebase-apply").exists() {
                self.git(root, &["rebase", "--abort"])?;
            }
            if files.trim().is_empty() {
                return Err(error);
            }
            let files: Vec<String> = files.lines().map(|file| format!("  {file}")).collect();
            return Err(format!(
                "these files changed here and in the git remote; merge them by hand in {}:\n{}",
                root.display(),
                files.join("\n")
            ));
        }
        Ok(branch)
    }
}

impl Transport for Git<'_> {
    fn receive(&self, store: &Store) -> Result<(), String> {
        self.clone_once(store)?;
        self.update(store).map(|_| ())
    }

    fn send(&self, store: &Store) -> Result<(), String> {
        self.clone_once(store)?;
        let branch = self.update(store)?;
        if self.git(&store.root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_err() {
            return Ok(()); // Nothing was ever committed.
        }
        // The rebase can have brought in copies that another tool pushed.
        refuse_conflict_copies(store)?;
        self.git(&store.root, &["push", "--quiet", "--set-upstream", "origin", &branch]).map(|_| ())
    }
}

/// Takes the user name and password out of every URL in a message.
fn without_credentials(text: &str) -> String {
    let mut parts = text.split("://");
    let mut clean = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let end = part.find(|character: char| character.is_whitespace() || "/'\"".contains(character));
        let (host, rest) = part.split_at(end.unwrap_or(part.len()));
        clean.push_str("://");
        clean.push_str(host.rsplit_once('@').map_or(host, |(_, host)| host));
        clean.push_str(rest);
    }
    clean
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::System;

    fn write(store: &Store, file: &str, text: &str) {
        let path = store.root.join(file);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("folder");
        std::fs::write(path, text).expect("written");
    }

    fn read(store: &Store, file: &str) -> String {
        std::fs::read_to_string(store.root.join(file)).expect("read")
    }

    #[test]
    fn conflict_copies_are_found_everywhere_but_in_git() {
        let dir = tempfile::tempdir().expect("temp");
        let store = Store::open(dir.path().join("store"));
        assert!(receive(&Folder, &store).is_err(), "no folder yet");
        write(&store, "software/apt.toml", "");
        assert_eq!(receive(&Folder, &store), Ok(Received { root: store.root.clone() }));
        let copies = [
            "home/dot_bashrc (Robin's conflicted copy 2026-12-01)",
            "home/dot_config/x (conflicted copy 2026-12-01 101010).toml",
            "software/apt.sync-conflict-20261201-101010-ABCDEFG.toml",
        ];
        for copy in copies {
            write(&store, copy, "");
        }
        write(&store, ".git/x.sync-conflict-1", "");
        std::os::unix::fs::symlink(&store.root, store.root.join("loop")).expect("link");
        assert_eq!(conflict_copies(&store).expect("listed"), copies.map(|copy| store.root.join(copy)));
        let error = receive(&Folder, &store).expect_err("refused");
        assert!(copies.iter().all(|copy| error.contains(copy)), "{error}");
        assert!(send(&Folder, &store).is_err());
    }

    #[test]
    fn only_the_received_store_can_be_applied() {
        let dir = tempfile::tempdir().expect("temp");
        let store = Store::open(dir.path());
        let received = receive(&Folder, &store).expect("received");
        assert_eq!(received.check(&store), Ok(()));
        assert!(received.check(&Store::open("/other")).is_err());
        // The sync tool goes on after the store was received.
        let copy = "software/apt.sync-conflict-20261201-101010-ABCDEFG.toml";
        write(&store, copy, "");
        assert!(received.check(&store).expect_err("refused").contains(copy));
        std::fs::remove_file(store.root.join(copy)).expect("removed");
        assert_eq!(received.check(&store), Ok(()));
    }

    #[test]
    fn credentials_stay_out_of_errors() {
        assert_eq!(
            without_credentials("unable to access 'https://robin:t0k@n@git.example.org/x.git/': no, see http://x/a@b"),
            "unable to access 'https://git.example.org/x.git/': no, see http://x/a@b"
        );
        let dir = tempfile::tempdir().expect("temp");
        let git = Git { runner: &System, url: "http://robin:t0ken@127.0.0.1:1/x.git".into(), host: "laptop".into() };
        let error = receive(&git, &Store::open(dir.path().join("store"))).expect_err("nothing listens");
        assert!(error.contains("127.0.0.1") && !error.contains("t0ken"), "{error}");
    }

    #[test]
    fn two_machines_exchange_changes_through_git() {
        let dir = tempfile::tempdir().expect("temp");
        let remote = dir.path().join("remote.git").to_string_lossy().into_owned();
        System.run("git", &["init", "--quiet", "--bare", &remote]).expect("a remote");
        let machine = |host: &str| {
            let git = Git { runner: &System, url: remote.clone(), host: host.into() };
            (git, Store::open(dir.path().join(host)))
        };
        let (laptop, on_laptop) = machine("laptop");
        let (desktop, on_desktop) = machine("desktop");

        // Both start from an empty remote.
        receive(&laptop, &on_laptop).expect("cloned");
        receive(&desktop, &on_desktop).expect("cloned");
        send(&laptop, &on_laptop).expect("nothing to send");
        write(&on_laptop, "software/apt.toml", "packages = []\n");
        send(&laptop, &on_laptop).expect("sent");
        receive(&desktop, &on_desktop).expect("received");
        assert_eq!(read(&on_desktop, "software/apt.toml"), "packages = []\n");

        // Separate changes on both.
        write(&on_laptop, "home/dot_a", "laptop");
        write(&on_desktop, "home/dot_b", "desktop");
        send(&laptop, &on_laptop).expect("sent");
        send(&desktop, &on_desktop).expect("rebased and sent");
        receive(&laptop, &on_laptop).expect("received");
        assert_eq!(
            (read(&on_laptop, "home/dot_b"), read(&on_desktop, "home/dot_a")),
            ("desktop".into(), "laptop".into())
        );
        let log = System.run("git", &["-C", &remote, "log", "--format=%s"]).expect("log");
        assert_eq!(log, "Update from desktop\nUpdate from laptop\nUpdate from laptop\n");

        // A real conflict: undone, reported, and nothing lost or sent.
        write(&on_laptop, "home/dot_a", "one");
        write(&on_desktop, "home/dot_a", "two");
        send(&laptop, &on_laptop).expect("sent");
        for error in [
            receive(&desktop, &on_desktop).expect_err("a conflict"),
            send(&desktop, &on_desktop).expect_err("still a conflict"),
        ] {
            assert!(error.contains("  home/dot_a") && error.contains("by hand"), "{error}");
        }
        assert_eq!(read(&on_desktop, "home/dot_a"), "two");
        let status = desktop.git(&on_desktop.root, &["status", "--porcelain", "--branch"]).expect("status");
        assert!(status.lines().count() == 1 && status.contains("[ahead 1, behind 1]"), "{status}");

        // A conflict copy that arrives while sending stops it as well.
        let (phone, on_phone) = machine("phone");
        receive(&phone, &on_phone).expect("cloned");
        let copy = "home/dot_a.sync-conflict-20261201-101010-ABCDEFG";
        write(&on_laptop, copy, "copy");
        laptop.git(&on_laptop.root, &["add", "--all"]).expect("added");
        laptop.git(&on_laptop.root, &["commit", "--quiet", "-m", "By hand"]).expect("committed");
        laptop.git(&on_laptop.root, &["push", "--quiet"]).expect("pushed");
        write(&on_phone, "home/dot_c", "phone");
        assert!(send(&phone, &on_phone).expect_err("refused").contains(copy));
        let log = || System.run("git", &["-C", &remote, "log", "-1", "--format=%s"]).expect("log");
        assert_eq!(log(), "By hand\n");
        std::fs::remove_file(on_phone.root.join(copy)).expect("removed");
        send(&phone, &on_phone).expect("sent");
        assert_eq!(log(), "Update from phone\n");

        // Another remote, or a folder that is something else, is left alone.
        let other = Git { runner: &System, url: "/elsewhere".into(), host: "laptop".into() };
        assert!(receive(&other, &on_laptop).expect_err("another").contains("another remote"));
        let store = Store::open(dir.path().join("full"));
        write(&store, "x", "");
        assert!(receive(&laptop, &store).expect_err("not a clone").contains("not empty"));
    }
}
