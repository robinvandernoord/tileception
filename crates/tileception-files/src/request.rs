//! An action asked of the `tileception-files` program: which one, on which
//! files, and what it was told first, such as a password. This is what
//! crosses from the compositor to that program, as JSON on its input, so
//! that a password is never among a program's arguments.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{
    catalog::{self, ActionProvider, Effect, Family, Selection, Status},
    jobs::{Caps, Job, Naming, Recipe, Secret},
    local_send::Peer,
    media::{Cut, Span},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// The action as the catalog names it: "convert:webp".
    pub action: String,
    /// Its name, for notifications.
    #[serde(default)]
    pub label: String,
    pub inputs: Vec<PathBuf>,
    /// Where "actions:move" moves to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<PathBuf>,
    /// The device "actions:send" sends to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<Peer>,
    /// A PDF's password, or the PIN a device asks for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<Secret>,
    /// The part "tools:trim", "tools:bleep" and "tools:silence" work on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<Span>,
}

/// The actions whose job needs more than the files, which the catalog
/// therefore does not make by itself.
const MOVE: &str = "actions:move";
const SEND: &str = "actions:send";
const PROTECT: &str = "tools:password";
const UNLOCK: &str = "tools:unlock";

impl Job {
    /// The files themselves into a folder.
    pub fn move_to(inputs: Vec<PathBuf>, folder: PathBuf, label: String) -> Job {
        Job { action: MOVE.into(), recipe: Recipe::MoveTo(folder), naming: Naming::Says(""), inputs, label }
    }

    /// The files themselves to a nearby device, with its PIN once it asked.
    pub fn send(inputs: Vec<PathBuf>, peer: Peer, pin: Option<Secret>) -> Job {
        let label = format!("Send to {}", peer.alias);
        Job { action: SEND.into(), recipe: Recipe::Send(peer, pin), naming: Naming::Says(""), inputs, label }
    }

    /// Copies of PDFs with a password, or without the one they have.
    pub fn pdf_password(inputs: Vec<PathBuf>, protect: bool, password: Secret, label: String) -> Job {
        let (action, recipe, word) = if protect {
            (PROTECT, Recipe::PdfProtect(password), "protected")
        } else {
            (UNLOCK, Recipe::PdfUnlock(password), "unlocked")
        };
        Job { action: action.into(), recipe, naming: Naming::Copy(word, None), inputs, label }
    }

    /// A copy of a clip or a recording with only `span` in it, or with the
    /// sound of `span` covered by a tone or silence.
    pub fn cut(input: PathBuf, cut: Cut, span: Span, label: String) -> Job {
        let (key, recipe, word) = match cut {
            Cut::Trim => ("trim", Recipe::Trim(span), "trimmed"),
            Cut::Bleep => ("bleep", Recipe::Bleep { span, tone: true }, "bleeped"),
            Cut::Silence => ("silence", Recipe::Bleep { span, tone: false }, "silenced"),
        };
        let action = format!("{}:{key}", Family::Tools.name());
        Job { action, recipe, naming: Naming::Copy(word, None), inputs: vec![input], label }
    }

    /// What to ask of the `tileception-files` program for this job.
    pub fn request(&self) -> Request {
        let (folder, peer, secret) = match &self.recipe {
            Recipe::MoveTo(folder) => (Some(folder.clone()), None, None),
            Recipe::Send(peer, pin) => (None, Some(peer.clone()), pin.clone()),
            Recipe::PdfProtect(secret) | Recipe::PdfUnlock(secret) => (None, None, Some(secret.clone())),
            _ => (None, None, None),
        };
        let span = match &self.recipe {
            Recipe::Trim(span) | Recipe::Bleep { span, .. } => Some(*span),
            _ => None,
        };
        Request {
            action: self.action.clone(),
            label: self.label.clone(),
            inputs: self.inputs.clone(),
            folder,
            peer,
            secret,
            span,
        }
    }
}

impl Request {
    /// A request for an action on files, with nothing asked first.
    pub fn plain(action: &str, inputs: Vec<PathBuf>) -> Request {
        Request {
            action: action.into(),
            label: String::new(),
            inputs,
            folder: None,
            peer: None,
            secret: None,
            span: None,
        }
    }

    /// The job this asks for, on a machine with these helper programs.
    pub fn job(&self, caps: &Caps) -> Result<Job, String> {
        if self.inputs.is_empty() {
            return Err("no files were named".into());
        }
        let inputs = self.inputs.clone();
        let label = |fallback: &str| if self.label.is_empty() { fallback.to_string() } else { self.label.clone() };
        match self.action.as_str() {
            MOVE => {
                let folder = self.folder.clone().ok_or("moving needs a folder to move to")?;
                Ok(Job::move_to(inputs, folder, label("Move")))
            }
            SEND => {
                let peer = self.peer.clone().ok_or("sending needs a device to send to")?;
                Ok(Job::send(inputs, peer, self.secret.clone()))
            }
            PROTECT | UNLOCK => {
                let secret = self.secret.clone().ok_or("this needs a password")?;
                let protect = self.action == PROTECT;
                let name = if protect { "Protect with a password" } else { "Remove the password" };
                let job = Job::pdf_password(inputs, protect, secret, label(name));
                match job.recipe.missing(&job.inputs, job.naming, caps) {
                    Some(why) => Err(why),
                    None => Ok(job),
                }
            }
            action => {
                let unknown =
                    || format!("{action:?} is not an action; list them with: tileception-files list <file>...");
                let (family, key) = action.split_once(':').ok_or_else(unknown)?;
                let family = Family::named(family).ok_or_else(unknown)?;
                let selection = Selection::new(inputs);
                let entries = catalog::LocalProvider::entries(&selection, family, caps);
                let entry = entries.iter().find(|entry| entry.key == key).ok_or_else(|| {
                    format!("there is no {action} for these files; list what there is with: tileception-files list <file>...")
                })?;
                if let Status::Unavailable(why) = &entry.status {
                    return Err(format!("{}: {why}", entry.label));
                }
                match catalog::LocalProvider.run(&selection, entry) {
                    Effect::Run(job) => Ok(job),
                    Effect::PickRange { file, cut, label: name } => {
                        let span = self.span.ok_or_else(|| {
                            format!(
                                "{} needs the part: --start and --end, such as --start 0:05 --end 0:12",
                                entry.label
                            )
                        })?;
                        let job = Job::cut(file, cut, span, label(&name));
                        match job.recipe.missing(&job.inputs, job.naming, caps) {
                            Some(why) => Err(why),
                            None => Ok(job),
                        }
                    }
                    _ => Err(format!("{} is done by the desktop itself, not by this program", entry.label)),
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use super::*;

    #[test]
    fn a_job_survives_the_way_to_the_program_and_back() {
        let caps = Caps::everything();
        let photo = vec![PathBuf::from("/p/photo.png")];
        let asked = Request::plain("convert:webp", photo.clone()).job(&caps).unwrap();
        assert_eq!(asked.action, "convert:webp");
        let written = serde_json::to_string(&asked.request()).unwrap();
        assert_eq!(written, r#"{"action":"convert:webp","label":"WebP","inputs":["/p/photo.png"]}"#);
        let read: Request = serde_json::from_str(&written).unwrap();
        assert_eq!(read.job(&caps).unwrap(), asked);

        // What was asked first goes along.
        let moved = Job::move_to(photo.clone(), "/q".into(), "Move to a folder".into());
        assert_eq!(moved.request().job(&caps).unwrap(), moved);
        let locked = Job::pdf_password(vec!["/d/a.pdf".into()], true, Secret("pw".into()), "Protect".into());
        assert_eq!(locked.request().job(&caps).unwrap(), locked);
        assert!(serde_json::to_string(&locked.request()).unwrap().contains(r#""secret":"pw""#));
        assert!(!format!("{:?}", locked.request()).contains("pw"));
        let clip = PathBuf::from("/v/clip.mp4");
        let trimmed = Job::cut(clip.clone(), Cut::Trim, Span { start: 5000, end: 12_000 }, "Trim".into());
        assert_eq!(trimmed.action, "tools:trim");
        let written = serde_json::to_string(&trimmed.request()).unwrap();
        assert!(written.contains(r#""span":{"start":5000,"end":12000}"#), "{written}");
        let read: Request = serde_json::from_str(&written).unwrap();
        assert_eq!(read.job(&caps).unwrap(), trimmed);
        let song = PathBuf::from("/a/song.mp3");
        let bleeped = Job::cut(song, Cut::Bleep, Span { start: 1000, end: 2000 }, "Bleep a part".into());
        assert_eq!(bleeped.naming.name(&bleeped.inputs[0]), "song bleeped.mp3");
        assert_eq!(bleeped.request().job(&caps).unwrap(), bleeped);
    }

    #[test]
    fn what_cannot_be_done_says_why() {
        let photo = vec![PathBuf::from("/p/photo.png")];
        let refused = |action: &str, caps: &Caps| Request::plain(action, photo.clone()).job(caps).unwrap_err();
        assert!(refused("convert:nope", &Caps::everything()).contains("there is no convert:nope"));
        assert!(refused("nonsense", &Caps::everything()).contains("is not an action"));
        assert!(refused("convert:webp", &Caps::nothing()).contains("ImageMagick"));
        assert!(refused("tools:crop", &Caps::everything()).contains("done by the desktop"));
        assert!(refused("actions:move", &Caps::everything()).contains("folder"));
        let clip = vec![PathBuf::from("/v/clip.mp4")];
        let untimed = Request::plain("tools:trim", clip.clone()).job(&Caps::everything()).unwrap_err();
        assert!(untimed.contains("--start"), "{untimed}");
        let mut two = Request::plain("tools:trim", vec![clip[0].clone(), "/v/other.mp4".into()]);
        two.span = Span::new(0, 1000);
        assert!(two.job(&Caps::everything()).unwrap_err().contains("one file at a time"));
        assert!(Request::plain("convert:webp", Vec::new()).job(&Caps::everything()).is_err());
    }
}
