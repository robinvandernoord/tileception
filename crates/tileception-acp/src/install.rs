//! Turns a registry agent into a command line, downloading and checking its
//! binary first when it comes as an archive.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::registry::{Agent, Launch, run};

/// A ready-to-run agent program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub command: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

/// Archives larger than this are refused.
const MAX_ARCHIVE: &str = "400000000";

pub fn program(agent: &Agent, report: &dyn Fn(&str)) -> Result<Program, String> {
    if let Some(missing) = agent.missing() {
        return Err(format!("{} {missing}", agent.name));
    }
    if let Some(installed) = &agent.installed {
        let (args, env) = match &agent.launch {
            Launch::Npx { args, env, .. } | Launch::Uvx { args, env, .. } | Launch::Binary { args, env, .. } => {
                (args, env)
            }
        };
        return Ok(Program {
            command: installed.command.clone(),
            args: installed.prefix.iter().chain(args).cloned().collect(),
            env: env.clone(),
        });
    }
    match &agent.launch {
        Launch::Npx { package, args, env } => {
            let (command, flags) = crate::registry::npx().ok_or_else(|| format!("{} needs Node.js", agent.name))?;
            Ok(Program {
                command,
                args: flags
                    .iter()
                    .map(|flag| flag.to_string())
                    .chain([package.clone()])
                    .chain(args.iter().cloned())
                    .collect(),
                env: env.clone(),
            })
        }
        Launch::Uvx { package, args, env } => Ok(Program {
            command: crate::local::find("uvx").unwrap_or_else(|| "uvx".into()),
            args: std::iter::once(package.clone()).chain(args.iter().cloned()).collect(),
            env: env.clone(),
        }),
        Launch::Binary { archive, sha256, cmd, args, env } => {
            let dir = kept_dir(&agents_dir(), &agent.agent_id)
                .ok_or_else(|| format!("the registry names an unsafe agent id: {}", agent.agent_id))?
                .join(safe(&agent.version));
            let command = inside(&dir, cmd)?;
            if !command.is_file() {
                report(&format!("Downloading {} {}\u{2026}", agent.name, agent.version));
                download(archive, sha256, cmd, &dir)?;
                remove_other_versions(&dir);
            }
            if !command.is_file() {
                return Err(format!("{} is not in the downloaded archive", cmd));
            }
            Ok(Program { command, args: args.clone(), env: env.clone() })
        }
    }
}

/// The version of the agent Tileception downloaded and keeps, if any: the
/// one folder `program` left with the program in it.
pub fn kept_version(agent: &Agent) -> Option<String> {
    let Launch::Binary { cmd, .. } = &agent.launch else { return None };
    kept_in(&kept_dir(&agents_dir(), &agent.agent_id)?, cmd)
}

/// Removes the copy of `agent` that Tileception downloaded and keeps, every
/// version of it. Nothing outside that agent's own folder in Tileception's
/// agents folder is touched; an agent installed some other way stays.
pub fn uninstall(agent: &Agent) -> Result<(), String> {
    if !matches!(agent.launch, Launch::Binary { .. }) {
        return Err(format!("Tileception did not download {}", agent.name));
    }
    remove_kept(&agents_dir(), &agent.agent_id)
}

/// Where Tileception keeps the agents it downloads, a folder for each.
fn agents_dir() -> PathBuf {
    crate::data_dir().join("agents")
}

/// The folder of an agent's downloaded versions: directly inside `agents`,
/// never `agents` itself or anything above it.
fn kept_dir(agents: &Path, agent_id: &str) -> Option<PathBuf> {
    let name = safe(agent_id);
    let mut components = Path::new(&name).components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(name)), None) => Some(agents.join(name)),
        _ => None,
    }
}

/// Removes an agent's folder in `agents`. A link in its place is refused
/// rather than followed.
fn remove_kept(agents: &Path, agent_id: &str) -> Result<(), String> {
    let dir = kept_dir(agents, agent_id).ok_or_else(|| format!("refusing to remove the agent folder {agent_id:?}"))?;
    match std::fs::symlink_metadata(&dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{}: {error}", dir.display())),
        Ok(metadata) if !metadata.is_dir() => Err(format!("{} is not a folder Tileception made", dir.display())),
        Ok(_) => std::fs::remove_dir_all(&dir).map_err(|error| format!("{}: {error}", dir.display())),
    }
}

fn kept_in(dir: &Path, cmd: &str) -> Option<String> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
        let version = entry.file_name().into_string().ok()?;
        let program = inside(&entry.path(), cmd).ok()?;
        (!version.ends_with(".part") && program.is_file()).then_some(version)
    })
}

/// Earlier versions of a downloaded agent, and downloads that never
/// finished, next to the version now in `dir`.
fn remove_other_versions(dir: &Path) {
    let (Some(parent), Some(keep)) = (dir.parent(), dir.file_name()) else { return };
    let Ok(entries) = std::fs::read_dir(parent) else { return };
    for entry in entries.flatten() {
        if entry.file_name() != keep
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
            && let Err(error) = std::fs::remove_dir_all(entry.path())
        {
            tracing::debug!("{}: {error}", entry.path().display());
        }
    }
}

/// The program's path inside the agent's folder; it may not climb out.
fn inside(dir: &Path, cmd: &str) -> Result<PathBuf, String> {
    let relative = Path::new(cmd.trim_start_matches("./"));
    if relative.is_absolute()
        || relative.components().any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(format!("the registry names an unsafe program path: {cmd}"));
    }
    Ok(dir.join(relative))
}

/// Keeps registry ids and versions usable as folder names.
fn safe(name: &str) -> String {
    name.chars()
        .map(|character| if character.is_ascii_alphanumeric() || "._-".contains(character) { character } else { '_' })
        .collect()
}

fn download(url: &str, sha256: &str, cmd: &str, dir: &Path) -> Result<(), String> {
    if !url.starts_with("https://") {
        return Err(format!("refusing a download that is not https: {url}"));
    }
    // Not with_extension: versions have dots of their own.
    let mut partial = dir.as_os_str().to_owned();
    partial.push(".part");
    let partial = PathBuf::from(partial);
    let _ = std::fs::remove_dir_all(&partial);
    std::fs::create_dir_all(&partial).map_err(|error| format!("{}: {error}", partial.display()))?;
    let name = url.rsplit('/').next().unwrap_or("archive");
    let archive = partial.join(format!("download-{}", safe(name)));
    crate::curl(url, &archive, MAX_ARCHIVE)?;
    let actual = sha256_of(&archive)?;
    if !actual.eq_ignore_ascii_case(sha256) {
        let _ = std::fs::remove_dir_all(&partial);
        return Err(format!("the download's checksum does not match the registry ({actual} instead of {sha256})"));
    }
    let archive_path = archive.as_os_str();
    let destination = partial.as_os_str();
    let lower = name.to_lowercase();
    if lower.ends_with(".zip") {
        run("unzip", &[OsStr::new("-q"), archive_path, OsStr::new("-d"), destination])?;
    } else if lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar.bz2")
        || lower.ends_with(".tar.xz")
    {
        // tar picks the compression itself; --no-same-owner keeps files ours.
        run("tar", &[OsStr::new("-xf"), archive_path, OsStr::new("-C"), destination, OsStr::new("--no-same-owner")])?;
    } else if Path::new(cmd.trim_start_matches("./")).file_name() == Some(OsStr::new(name)) {
        // Not an archive but the program itself (sigit ships so).
        let program = partial.join(name);
        std::fs::rename(&archive, &program).map_err(|error| format!("{}: {error}", program.display()))?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
            .map_err(|error| format!("{}: {error}", program.display()))?;
    } else {
        return Err(format!("unknown archive type: {name}"));
    }
    let _ = std::fs::remove_file(&archive);
    let _ = std::fs::remove_dir_all(dir);
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::rename(&partial, dir).map_err(|error| error.to_string())
}

fn sha256_of(path: &Path) -> Result<String, String> {
    let out =
        std::process::Command::new("sha256sum").arg(path).output().map_err(|error| format!("sha256sum: {error}"))?;
    if !out.status.success() {
        return Err("sha256sum failed".into());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.split_whitespace().next().map(str::to_string).ok_or_else(|| "sha256sum printed nothing".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn program_paths_stay_inside() {
        let dir = Path::new("/agents/goose/1");
        assert_eq!(inside(dir, "./goose"), Ok(PathBuf::from("/agents/goose/1/goose")));
        assert_eq!(inside(dir, "bin/kilo"), Ok(PathBuf::from("/agents/goose/1/bin/kilo")));
        assert!(inside(dir, "../../bin/sh").is_err());
        assert!(inside(dir, "/bin/sh").is_err());
        assert_eq!(safe("@scope/pkg 1"), "_scope_pkg_1");
    }

    #[test]
    fn package_agents_become_commands() {
        let agent = Agent {
            agent_id: "x".into(),
            name: "X".into(),
            version: "1".into(),
            description: String::new(),
            icon: None,
            launch: Launch::Uvx { package: "x-acp==1".into(), args: vec!["-x".into()], env: BTreeMap::new() },
            installed: None,
        };
        if let Some(uvx) = crate::local::find("uvx") {
            let program = program(&agent, &|_| {}).expect("uvx agent");
            assert_eq!((program.command, program.args), (uvx, vec!["x-acp==1".to_string(), "-x".to_string()]));
        } else {
            assert!(program(&agent, &|_| {}).is_err());
        }
        // An installed copy runs with the registry's arguments instead.
        let installed = Agent {
            installed: Some(crate::local::Installed {
                command: "/usr/bin/bun".into(),
                prefix: vec!["--bun".into(), "/g/x/cli.js".into()],
                version: None,
                matched: crate::local::Match::Package,
            }),
            ..agent
        };
        let program = program(&installed, &|_| {}).expect("installed agent");
        assert_eq!(program.command, PathBuf::from("/usr/bin/bun"));
        assert_eq!(program.args, ["--bun", "/g/x/cli.js", "-x"]);
    }

    #[test]
    fn finds_the_kept_version() {
        let agent = std::env::temp_dir().join(format!("tileception-acp-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&agent);
        assert_eq!(kept_in(&agent, "./goose"), None);
        std::fs::create_dir_all(agent.join("1.1.part")).expect("partial");
        std::fs::write(agent.join("1.1.part/goose"), "").expect("partial program");
        std::fs::create_dir_all(agent.join("1.0")).expect("empty version");
        assert_eq!(kept_in(&agent, "./goose"), None);
        std::fs::write(agent.join("1.0/goose"), "").expect("program");
        assert_eq!(kept_in(&agent, "./goose").as_deref(), Some("1.0"));
        let _ = std::fs::remove_dir_all(agent);
    }

    #[test]
    fn agent_folders_stay_inside() {
        let agents = Path::new("/data/agents");
        assert_eq!(kept_dir(agents, "goose"), Some(PathBuf::from("/data/agents/goose")));
        assert_eq!(kept_dir(agents, "../../etc"), Some(PathBuf::from("/data/agents/.._.._etc")));
        assert_eq!(kept_dir(agents, "/etc"), Some(PathBuf::from("/data/agents/_etc")));
        for agent_id in ["", ".", ".."] {
            assert_eq!(kept_dir(agents, agent_id), None, "{agent_id:?}");
        }
    }

    #[test]
    fn uninstalls_only_the_agents_folder() {
        let root = std::env::temp_dir().join(format!("tileception-acp-uninstall-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let agents = root.join("agents");
        std::fs::create_dir_all(agents.join("goose/1.0")).expect("version dir");
        std::fs::write(agents.join("goose/1.0/goose"), "").expect("program");
        std::fs::create_dir_all(agents.join("kilo/2.0")).expect("other agent");
        std::fs::write(root.join("keep"), "").expect("beside");
        // Neither the agents folder nor what is beside it.
        for agent_id in ["", ".", ".."] {
            assert!(remove_kept(&agents, agent_id).is_err(), "{agent_id:?}");
        }
        // A link in an agent's place is not followed.
        std::os::unix::fs::symlink(&root, agents.join("linked")).expect("link");
        assert!(remove_kept(&agents, "linked").is_err());
        assert!(root.join("keep").is_file());
        assert_eq!(remove_kept(&agents, "goose"), Ok(()));
        assert!(!agents.join("goose").exists());
        assert!(agents.join("kilo/2.0").is_dir() && root.join("keep").is_file());
        // Already gone is fine.
        assert_eq!(remove_kept(&agents, "goose"), Ok(()));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn keeps_only_the_current_version() {
        let agents = std::env::temp_dir().join(format!("tileception-acp-versions-{}", std::process::id()));
        for version in ["1.0", "1.1.part", "2.0"] {
            std::fs::create_dir_all(agents.join(version)).expect("version dir");
        }
        remove_other_versions(&agents.join("2.0"));
        let left: Vec<_> = std::fs::read_dir(&agents).expect("dir").flatten().map(|entry| entry.file_name()).collect();
        assert_eq!(left, ["2.0"]);
        let _ = std::fs::remove_dir_all(agents);
    }
}
