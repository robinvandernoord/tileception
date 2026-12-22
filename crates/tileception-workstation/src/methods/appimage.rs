//! AppImages: one file each, downloaded and checked against its checksum.

use std::collections::BTreeSet;

use super::Method;
use crate::action::Command;
use crate::store::APPIMAGE_DIR;
use crate::{Action, Context, Item, Kind, Software};

pub struct AppImages;

/// Downloads `$1` next to `$3`, checks it against `$2` when given, and
/// moves it into place, executable.
const DOWNLOAD: &str = r#"set -e
mkdir -p "$(dirname "$3")"
tmp="$3.download"; trap 'rm -f "$tmp"' EXIT
curl -fsSL -o "$tmp" "$1"
if [ -n "$2" ]; then echo "$2  $tmp" | sha256sum -c --quiet; fi
chmod 0755 "$tmp"
mv "$tmp" "$3""#;

impl Method for AppImages {
    fn kinds(&self) -> &'static [Kind] {
        &[Kind::AppImage]
    }

    /// Declared AppImages whose file is there, and any other AppImage in
    /// `~/Applications`, by its file name without `.AppImage`. One named
    /// like a declared app that belongs elsewhere is not that app.
    fn installed(&self, _kind: Kind, software: &Software, context: &Context) -> Result<BTreeSet<String>, String> {
        let apps = &software.appimage.apps;
        let mut installed: BTreeSet<String> =
            apps.iter().filter(|app| context.exists(&app.path())).map(|app| app.name.clone()).collect();
        let declared: BTreeSet<String> =
            apps.iter().map(|app| context.real(&app.path()).to_string_lossy().into_owned()).collect();
        for file in context.list_dir(APPIMAGE_DIR) {
            let Some(name) = file.strip_suffix(".AppImage").or_else(|| file.strip_suffix(".appimage")) else {
                continue;
            };
            let real = context.real(&format!("{APPIMAGE_DIR}/{file}")).to_string_lossy().into_owned();
            if !declared.contains(&real) && !apps.iter().any(|app| app.name == name) {
                installed.insert(name.to_string());
            }
        }
        Ok(installed)
    }

    fn install(&self, item: &Item, software: &Software, context: &Context) -> Action {
        let commands = software
            .appimage
            .apps
            .iter()
            .filter(|app| app.name == item.name)
            .map(|app| {
                let path = app.path();
                let real = context.real(&path).to_string_lossy().into_owned();
                let sha256 = app.sha256.clone().unwrap_or_default();
                Command::shell(DOWNLOAD, &[&app.url, &sha256, &real], !context.real(&path).starts_with(&context.home))
            })
            .collect();
        Action { item: item.clone(), commands }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Captured, context};

    fn software() -> Software {
        Software {
            appimage: toml::from_str(
                r#"[[apps]]
name = "Obsidian"
url = "https://example.org/Obsidian.AppImage"
sha256 = "abc"
[[apps]]
name = "Tool"
url = "https://example.org/tool"
path = "/opt/tool/Tool.AppImage"
"#,
            )
            .expect("parses"),
            ..Software::default()
        }
    }

    #[test]
    fn declared_files_and_other_appimages_count() {
        let root = tempfile::tempdir().expect("temp");
        let apps = root.path().join("home/robin/Applications");
        std::fs::create_dir_all(&apps).expect("folder");
        for file in ["Obsidian.AppImage", "Krita.AppImage", "Tool.AppImage", "notes.txt"] {
            std::fs::write(apps.join(file), "").expect("file");
        }
        let runner = Captured::default();
        let context = context(&runner, root.path());
        // Tool is declared in /opt, so the one in ~/Applications is not it.
        let installed = AppImages.installed(Kind::AppImage, &software(), &context).expect("listed");
        assert_eq!(installed, ["Krita", "Obsidian"].map(String::from).into());
        assert_eq!(crate::drift(&software(), &context).missing, [Item::new(Kind::AppImage, "Tool")]);
        std::fs::create_dir_all(root.path().join("opt/tool")).expect("folder");
        std::fs::write(root.path().join("opt/tool/Tool.AppImage"), "").expect("file");
        assert!(crate::drift(&software(), &context).missing.is_empty());
    }

    #[test]
    fn downloads_check_their_checksum_and_need_root_outside_home() {
        let runner = Captured::default();
        let root = tempfile::tempdir().expect("temp");
        let context = context(&runner, root.path());
        let obsidian = AppImages.install(&Item::new(Kind::AppImage, "Obsidian"), &software(), &context);
        let command = &obsidian.commands[0];
        assert!(!command.root);
        assert_eq!(
            &command.args[3..],
            ["https://example.org/Obsidian.AppImage", "abc", "/home/robin/Applications/Obsidian.AppImage"]
        );
        let tool = AppImages.install(&Item::new(Kind::AppImage, "Tool"), &software(), &context);
        assert!(tool.commands[0].root);
    }

    #[test]
    fn a_wrong_checksum_leaves_nothing_behind() {
        let dir = tempfile::tempdir().expect("temp");
        let source = dir.path().join("source");
        std::fs::write(&source, "app").expect("file");
        let target = dir.path().join("Applications/App.AppImage");
        let script = DOWNLOAD.replace("curl -fsSL -o \"$tmp\" \"$1\"", "cp \"$1\" \"$tmp\"");
        let run = |sha256: &str| {
            std::process::Command::new("sh")
                .args(["-c", &script, "sh", &source.to_string_lossy(), sha256, &target.to_string_lossy()])
                .stderr(std::process::Stdio::null())
                .status()
                .expect("sh runs")
                .success()
        };
        assert!(!run("0000"));
        assert!(!target.exists());
        assert!(std::fs::read_dir(target.parent().expect("folder")).expect("listed").next().is_none());
        let output = std::process::Command::new("sha256sum").arg(&source).output().expect("sha256sum runs");
        let sha256 = String::from_utf8_lossy(&output.stdout).split_whitespace().next().unwrap_or_default().to_string();
        assert!(run(&sha256));
        assert_eq!(std::fs::read_to_string(&target).expect("moved into place"), "app");
    }
}
