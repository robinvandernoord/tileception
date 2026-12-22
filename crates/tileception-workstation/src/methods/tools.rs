//! Tools from language package managers: uv, cargo (through binstall),
//! npm, bun and go.

use std::collections::BTreeSet;

use super::Method;
use crate::action::Command;
use crate::{Action, Context, Item, Kind, Software};

pub struct Tools;

/// `uv tool list`: a tool's line, then its commands on lines starting
/// with `-`.
pub fn parse_uv(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter(|line| !line.starts_with('-') && !line.starts_with(' ') && !line.starts_with("No tools"))
        .filter_map(|line| line.split_whitespace().next())
        .map(str::to_string)
        .collect()
}

/// `cargo install --list`: `name v1.2.3:` then indented binaries.
pub fn parse_cargo(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter(|line| !line.starts_with(char::is_whitespace))
        .filter_map(|line| line.split_whitespace().next())
        .map(str::to_string)
        .collect()
}

/// `npm ls -g --depth=0 --json`, without npm and corepack themselves.
pub fn parse_npm(text: &str) -> Result<BTreeSet<String>, String> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|error| format!("npm ls: {error}"))?;
    Ok(value
        .get("dependencies")
        .and_then(serde_json::Value::as_object)
        .map(|dependencies| {
            dependencies.keys().filter(|name| !["npm", "corepack"].contains(&name.as_str())).cloned().collect()
        })
        .unwrap_or_default())
}

/// `bun pm ls -g`: `├── name@version` lines under the folder's.
pub fn parse_bun(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(|line| line.split_once("── ").map(|(_, package)| package.trim()))
        .map(|package| match package.rfind('@') {
            Some(index) if index > 0 => package[..index].to_string(),
            _ => package.to_string(),
        })
        .collect()
}

/// The command `go install <module>` makes: the last path element, without
/// the version and a major version suffix (`/v2`).
pub fn go_binary(module: &str) -> &str {
    let path = module.split('@').next().unwrap_or(module).trim_end_matches('/');
    let mut parts = path.rsplit('/');
    let last = parts.next().unwrap_or(path);
    let major =
        last.len() > 1 && last.starts_with('v') && last[1..].chars().all(|character| character.is_ascii_digit());
    if major { parts.next().unwrap_or(last) } else { last }
}

/// Where `go install` puts commands: `GOBIN`, else the first `GOPATH`'s
/// `bin`, from `go env GOBIN GOPATH`.
pub fn parse_go_bin(text: &str) -> Option<String> {
    let mut lines = text.lines();
    let gobin = lines.next().unwrap_or("").trim();
    if !gobin.is_empty() {
        return Some(gobin.to_string());
    }
    let gopath = lines.next()?.split(':').next()?.trim();
    (!gopath.is_empty()).then(|| format!("{gopath}/bin"))
}

impl Method for Tools {
    fn kinds(&self) -> &'static [Kind] {
        &[Kind::UvTool, Kind::Cargo, Kind::Npm, Kind::Bun, Kind::GoTool]
    }

    fn installed(&self, kind: Kind, _software: &Software, context: &Context) -> Result<BTreeSet<String>, String> {
        let run = |program, args: &[&str]| context.runner.run(program, args);
        match kind {
            Kind::UvTool => Ok(parse_uv(&run("uv", &["tool", "list"])?)),
            Kind::Cargo => Ok(parse_cargo(&run("cargo", &["install", "--list"])?)),
            Kind::Npm => parse_npm(&run("npm", &["ls", "-g", "--depth=0", "--json"])?),
            Kind::Bun => Ok(parse_bun(&run("bun", &["pm", "ls", "-g"])?)),
            _ => {
                let bin = parse_go_bin(&run("go", &["env", "GOBIN", "GOPATH"])?).ok_or("go: no GOBIN or GOPATH")?;
                Ok(context.list_dir(&bin))
            }
        }
    }

    fn install(&self, item: &Item, software: &Software, _context: &Context) -> Action {
        let name = item.name.as_str();
        let command = match item.kind {
            Kind::UvTool => Command::user("uv", &["tool", "install", name]),
            Kind::Cargo => Command::user("cargo", &["binstall", "--no-confirm", name]),
            Kind::Npm => Command::user("npm", &["install", "-g", name]),
            Kind::Bun => Command::user("bun", &["add", "-g", name]),
            _ => {
                let module = software
                    .tools
                    .go_tools
                    .iter()
                    .find(|module| go_binary(module) == name)
                    .map_or(name, String::as_str);
                let module = if module.contains('@') { module.to_string() } else { format!("{module}@latest") };
                Command::user("go", &["install", &module])
            }
        };
        Action { item: item.clone(), commands: vec![command] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Captured, context};

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn uv_lists_tools_not_their_commands() {
        let text = "black v24.1.0\n- black\n- blackd\nruff v0.4.1\n- ruff\n";
        assert_eq!(parse_uv(text), set(&["black", "ruff"]));
        assert_eq!(parse_uv("No tools installed\n"), set(&[]));
    }

    #[test]
    fn cargo_lists_crates_not_binaries() {
        let text = "cargo-plane v0.2.1:\n    cargo-plane\nripgrep v14.1.0:\n    rg\n";
        assert_eq!(parse_cargo(text), set(&["cargo-plane", "ripgrep"]));
    }

    #[test]
    fn npm_leaves_out_itself() {
        let text = r#"{"name":"lib","dependencies":{"npm":{"version":"10"},"corepack":{},"prettier":{"version":"3"}}}"#;
        assert_eq!(parse_npm(text).expect("json"), set(&["prettier"]));
        assert_eq!(parse_npm("{}").expect("json"), set(&[]));
        assert!(parse_npm("oops").is_err());
    }

    #[test]
    fn bun_drops_versions_and_keeps_scopes() {
        let text = "/home/robin/.bun/install/global node_modules (2)\n├── @biomejs/biome@1.7.0\n└── typescript@5.4.5\n";
        assert_eq!(parse_bun(text), set(&["@biomejs/biome", "typescript"]));
    }

    #[test]
    fn go_commands_are_named_after_their_module() {
        assert_eq!(go_binary("golang.org/x/tools/gopls@latest"), "gopls");
        assert_eq!(go_binary("github.com/x/tool/v2@v2.1.0"), "tool");
        assert_eq!(go_binary("mvdan.cc/gofumpt"), "gofumpt");
        assert_eq!(parse_go_bin("\n/home/robin/go:/other\n"), Some("/home/robin/go/bin".into()));
        assert_eq!(parse_go_bin("/opt/gobin\n/home/robin/go\n"), Some("/opt/gobin".into()));
    }

    #[test]
    fn go_lists_its_bin_folder_and_installs_by_module() {
        let root = tempfile::tempdir().expect("temp");
        std::fs::create_dir_all(root.path().join("home/robin/go/bin")).expect("folder");
        std::fs::write(root.path().join("home/robin/go/bin/gopls"), "").expect("file");
        let runner = Captured::default().with("go env GOBIN GOPATH", "\n/home/robin/go\n");
        let context = context(&runner, root.path());
        let software =
            Software { tools: toml::from_str(r#"go = ["mvdan.cc/gofumpt"]"#).expect("parses"), ..Software::default() };
        assert_eq!(Tools.installed(Kind::GoTool, &software, &context).expect("listed"), set(&["gopls"]));
        let action = Tools.install(&Item::new(Kind::GoTool, "gofumpt"), &software, &context);
        assert_eq!(action.commands[0].line(), "go install mvdan.cc/gofumpt@latest");
    }

    #[test]
    fn a_missing_program_is_an_error() {
        let root = tempfile::tempdir().expect("temp");
        let runner = Captured::default();
        assert!(Tools.installed(Kind::UvTool, &Software::default(), &context(&runner, root.path())).is_err());
    }
}
