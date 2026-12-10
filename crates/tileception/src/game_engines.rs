//! Game engine libraries mapped into a process, read from its
//! `/proc/<pid>/maps`: one of the ways [`crate::game`] tells a game.
//!
//! A library either settles it or only hints at it:
//!
//! - **Strong**, a game on its own: FMOD, the Steamworks API and Feral
//!   GameMode's client library. Only games ship these.
//! - **Weak**, a hint that counts only with what the window does: Unity's
//!   player, SDL and OpenAL. Plenty of ordinary programs map them. Every
//!   Linux build made with Unity ships `UnityPlayer.so`, an architectural
//!   walkthrough or a kiosk as much as a game; FFmpeg's libavdevice links
//!   SDL and OpenAL, and through it every player built on FFmpeg (mpv,
//!   VLC's plugins); Blender links both, emulator front ends and audio tools
//!   one or the other. Unity makes a game with a strong library beside it
//!   (Unity games on Steam map the Steamworks API). Weak libraries together
//!   are no stronger than one.

use std::{io::Read as _, path::Path};

/// The most of a process's map that is read: a large game's is under a
/// megabyte.
const MAPS_LIMIT: u64 = 8 * 1024 * 1024;

/// How much a library says about its process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strength {
    /// Only games map it.
    Strong,
    /// Games map it, and so do players, editors and tools.
    Weak,
}

/// A library a game engine or game service comes as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Engine {
    pub name: &'static str,
    pub strength: Strength,
}

const UNITY: Engine = Engine { name: "Unity", strength: Strength::Weak };
const FMOD: Engine = Engine { name: "FMOD", strength: Strength::Strong };
const STEAMWORKS: Engine = Engine { name: "Steamworks", strength: Strength::Strong };
const GAMEMODE: Engine = Engine { name: "GameMode", strength: Strength::Strong };
const SDL: Engine = Engine { name: "SDL", strength: Strength::Weak };
const OPENAL: Engine = Engine { name: "OpenAL", strength: Strength::Weak };

/// The engine a mapped file belongs to, by its file name.
fn engine_of(file_name: &str) -> Option<Engine> {
    // `libSDL2-2.0.so.0.3000.0`: the name up to `.so`, without `lib`.
    let (stem, _) = file_name.split_once(".so")?;
    if stem == "UnityPlayer" {
        return Some(UNITY);
    }
    let library = stem.strip_prefix("lib")?;
    // The library itself and its versions (`SDL2-2.0`, `SDL3`), not a
    // neighbour that shares the start of its name (`SDL2_image`, `openalpr`).
    let named = |name: &str| {
        library
            .strip_prefix(name)
            .is_some_and(|rest| rest.chars().all(|letter| letter.is_ascii_digit() || letter == '-' || letter == '.'))
    };
    if named("fmod") || named("fmodL") || named("fmodstudio") || named("fmodstudioL") || named("fmodex") {
        Some(FMOD)
    } else if named("steam_api") {
        Some(STEAMWORKS)
    } else if named("gamemode") || named("gamemodeauto") {
        Some(GAMEMODE)
    } else if named("SDL") || named("SDL2") || named("SDL3") {
        Some(SDL)
    } else if named("openal") {
        Some(OPENAL)
    } else {
        None
    }
}

/// The engines among the files a process has mapped, from the text of its
/// `/proc/<pid>/maps`, each once, the strong ones first.
pub fn engines(maps: &str) -> Vec<Engine> {
    let mut found: Vec<Engine> = Vec::new();
    for line in maps.lines() {
        // `7f..-7f.. r-xp 00000000 08:01 123  /usr/lib/libSDL2-2.0.so.0`:
        // the path is the rest of the line and may hold spaces. Stacks,
        // heaps and anonymous memory have none.
        let Some(path) = line.find('/').map(|start| &line[start..]) else { continue };
        let path = path.strip_suffix(" (deleted)").unwrap_or(path);
        let Some(engine) = path.rsplit('/').next().and_then(engine_of) else { continue };
        if !found.contains(&engine) {
            found.push(engine);
        }
    }
    found.sort_by_key(|engine| engine.strength == Strength::Weak);
    found
}

/// The engines mapped into process `pid`; none when it is gone or its map
/// is not ours to read.
pub fn engines_of(proc: &Path, pid: u32) -> Vec<Engine> {
    let Ok(file) = std::fs::File::open(proc.join(pid.to_string()).join("maps")) else { return Vec::new() };
    let mut bytes = Vec::new();
    if file.take(MAPS_LIMIT).read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    engines(&String::from_utf8_lossy(&bytes))
}

/// The names of the engines of one strength, for saying why: `SDL and OpenAL`.
pub fn names(engines: &[Engine], strength: Strength) -> Option<String> {
    let names: Vec<&str> =
        engines.iter().filter(|engine| engine.strength == strength).map(|engine| engine.name).collect();
    (!names.is_empty()).then(|| names.join(" and "))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]
mod tests {
    use super::*;

    fn map(paths: &[&str]) -> String {
        let mut text = String::from(
            "55d0c0a00000-55d0c0a21000 rw-p 00000000 00:00 0                          [heap]\n\
             7ffd1c5f2000-7ffd1c613000 rw-p 00000000 00:00 0                          [stack]\n\
             7f1c2c000000-7f1c2c021000 rw-p 00000000 00:00 0 \n",
        );
        for path in paths {
            // A library is mapped several times, once per segment.
            for perms in ["r--p", "r-xp", "rw-p"] {
                text.push_str(&format!("7f1c30000000-7f1c30010000 {perms} 00000000 08:01 1311  {path}\n"));
            }
        }
        text
    }

    fn found(paths: &[&str]) -> Vec<&'static str> {
        engines(&map(paths)).into_iter().map(|engine| engine.name).collect()
    }

    #[test]
    fn finds_each_engine_once_the_strong_first() {
        assert_eq!(
            found(&[
                "/usr/lib/x86_64-linux-gnu/libSDL2-2.0.so.0.3000.0",
                "/usr/lib/x86_64-linux-gnu/libopenal.so.1.23.1",
                "/games/Hollow Knight/UnityPlayer.so",
                "/usr/lib/x86_64-linux-gnu/libc.so.6",
            ]),
            ["SDL", "OpenAL", "Unity"]
        );
        // Of two, the strong one comes first.
        assert_eq!(found(&["/x/libSDL2-2.0.so.0", "/x/libfmod.so.13"]), ["FMOD", "SDL"]);
        assert_eq!(engines(&map(&["/games/x/UnityPlayer.so"])), [UNITY]);
    }

    #[test]
    fn unity_alone_is_only_a_hint() {
        // A walkthrough or kiosk built with Unity ships the same player.
        let unity = engines(&map(&["/opt/walkthrough/UnityPlayer.so", "/usr/lib/libc.so.6"]));
        assert_eq!(names(&unity, Strength::Strong), None);
        assert_eq!(names(&unity, Strength::Weak).as_deref(), Some("Unity"));
        // With the Steamworks API beside it, it is a game.
        let steam = engines(&map(&["/games/x/UnityPlayer.so", "/games/x/libsteam_api.so"]));
        assert_eq!(names(&steam, Strength::Strong).as_deref(), Some("Steamworks"));
        assert_eq!(names(&steam, Strength::Weak).as_deref(), Some("Unity"));
    }

    #[test]
    fn knows_the_names_engines_ship_under() {
        for (path, name) in [
            ("/games/Celeste/lib64/libfmod.so.10", "FMOD"),
            ("/games/Celeste/lib64/libfmodstudio.so.10", "FMOD"),
            ("/games/old/libfmodex64.so", "FMOD"),
            ("/games/old/libfmodex-4.44.so", "FMOD"),
            ("/games/x/libsteam_api.so", "Steamworks"),
            ("/usr/lib/x86_64-linux-gnu/libgamemodeauto.so.0.0.0", "GameMode"),
            ("/usr/lib/x86_64-linux-gnu/libgamemode.so.0", "GameMode"),
            ("/usr/lib/x86_64-linux-gnu/libSDL3.so.0.2.4", "SDL"),
            ("/usr/lib/x86_64-linux-gnu/libSDL-1.2.so.0", "SDL"),
            ("/app/lib/libSDL2-2.0.so.0", "SDL"),
            ("/app/lib/libopenal.so.1 (deleted)", "OpenAL"),
        ] {
            assert_eq!(found(&[path]), [name], "{path}");
        }
    }

    #[test]
    fn neighbours_and_other_files_are_not_engines() {
        assert_eq!(
            found(&[
                "/usr/lib/x86_64-linux-gnu/libSDL2_image-2.0.so.0",
                "/usr/lib/x86_64-linux-gnu/libSDL2_mixer-2.0.so.0",
                "/usr/lib/x86_64-linux-gnu/libopenalpr.so.2",
                "/usr/lib/x86_64-linux-gnu/libfmodern.so.1",
                "/usr/lib/x86_64-linux-gnu/libavdevice.so.60",
                "/usr/share/fonts/UnityPlayer.so.ttf/x.ttf",
                "/home/u/SDL/notes.txt",
                "/home/u/libSDL2",
                "/memfd:libSDL2.so",
            ]),
            [] as [&str; 0]
        );
        assert_eq!(engines(""), []);
        assert_eq!(engines("not a map\n\n/\n"), []);
    }

    #[test]
    fn says_which_engines_by_strength() {
        let all = engines(&map(&["/x/libSDL2-2.0.so.0", "/x/libopenal.so.1", "/x/libfmod.so.13"]));
        assert_eq!(names(&all, Strength::Strong).as_deref(), Some("FMOD"));
        assert_eq!(names(&all, Strength::Weak).as_deref(), Some("SDL and OpenAL"));
        assert_eq!(names(&[SDL], Strength::Strong), None);
    }

    #[test]
    fn reads_a_process_and_shrugs_at_a_missing_one() {
        let root = std::env::temp_dir().join(format!("tileception-engines-{}", std::process::id()));
        std::fs::create_dir_all(root.join("7")).unwrap();
        std::fs::write(root.join("7/maps"), map(&["/usr/lib/libSDL2-2.0.so.0"])).unwrap();
        assert_eq!(engines_of(&root, 7), [SDL]);
        assert_eq!(engines_of(&root, 8), []);
        let _ = std::fs::remove_dir_all(&root);
    }
}
