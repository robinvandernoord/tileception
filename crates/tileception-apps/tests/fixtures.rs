#![allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};
use tileception_apps::{AppIndex, IconLookup, Usage, action_command_line, command_line, command_line_with};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "tileception-apps-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, path: &str, text: &str) -> PathBuf {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn app_dirs() -> Vec<PathBuf> {
    ["apps/first", "apps/second"].iter().map(|path| fixture_root().join(path)).collect()
}

fn scan(locale: &str, desktop: &str) -> AppIndex {
    AppIndex::scan_with_options(&app_dirs(), desktop, locale, &[])
}

#[test]
fn discovery_locales_visibility_and_override() {
    let index = scan("nl_NL.UTF-8@formal", "Tileception:GNOME");
    let app = index.get("editor.desktop").unwrap();
    assert_eq!(app.name, "Caf\u{e9} Editor");
    assert_eq!(app.generic_name.as_deref(), Some("Tekstbewerker"));
    assert_eq!(app.comment.as_deref(), Some("Bewerk tekst"));
    assert_eq!(app.keywords, ["tekst", "programmeren", "semi;colon"]);
    assert_eq!(app.categories, ["Utility", "TextEditor"]);
    assert_eq!(app.wm_class.as_deref(), Some("CafeEditor"));
    assert!(!app.hidden);
    for desktop_id in ["hidden.desktop", "nodisplay.desktop", "excluded.desktop", "other.desktop"] {
        assert!(index.get(desktop_id).unwrap().hidden, "{desktop_id}");
    }
    assert_eq!(index.search("", &HashMap::new(), 100).len(), 1);
    assert!(index.get("missing.desktop").is_none());
    assert!(index.get("nested-tool.desktop").is_none());
    assert_eq!(scan("nl_BE.UTF-8@formal", "Tileception").get("editor.desktop").unwrap().name, "Formal Editor");
    assert_eq!(scan("nl_BE.UTF-8", "Tileception").get("editor.desktop").unwrap().name, "Caf\u{e9} Bewerker");
    assert_eq!(scan("C.UTF-8", "Tileception").get("editor.desktop").unwrap().name, "Cafe Editor");
}

#[test]
fn finds_apps_by_program() {
    let fixture = Fixture::new();
    fixture.write("apps/keepassxc.desktop", "[Desktop Entry]\nType=Application\nName=KeePassXC\nExec=keepassxc %f\n");
    fixture.write(
        "apps/keepassxc-hidden.desktop",
        "[Desktop Entry]\nType=Application\nName=Hidden\nExec=/usr/bin/keepassxc --lock\nNoDisplay=true\n",
    );
    let index = AppIndex::scan_with_options(&[fixture.0.join("apps")], "Tileception", "C", &[]);
    assert_eq!(index.by_program(Path::new("/usr/bin/keepassxc")).unwrap().name, "KeePassXC");
    assert_eq!(index.get("keepassxc.desktop").unwrap().source, fixture.0.join("apps/keepassxc.desktop"));
    assert!(index.by_program(Path::new("/usr/bin/keepass")).is_none());
    assert!(index.by_program(Path::new("/")).is_none());
}

#[test]
fn finds_apps_by_window() {
    let fixture = Fixture::new();
    let entry = |name: &str, rest: &str| format!("[Desktop Entry]\nType=Application\nName={name}\n{rest}\n");
    fixture.write("apps/foot.desktop", &entry("Foot", "Exec=foot"));
    fixture.write("apps/org.gnome.Calculator.desktop", &entry("Calculator", "Exec=gnome-calculator"));
    fixture
        .write("apps/code-url.desktop", &entry("Opener", "Exec=code --open-url\nNoDisplay=true\nStartupWMClass=Code"));
    fixture.write("apps/code.desktop", &entry("Code", "Exec=/opt/code/bin/run\nStartupWMClass=Code"));
    fixture.write("apps/debian-xterm.desktop", &entry("XTerm", "Exec=xterm"));
    let index = AppIndex::scan_with_options(&[fixture.0.join("apps")], "Tileception", "C", &[]);
    let name = |app_id: &str| index.by_window(app_id, None).map(|app| app.name.as_str());
    assert_eq!(name("foot"), Some("Foot"));
    assert_eq!(name("org.gnome.calculator"), Some("Calculator"));
    assert_eq!(name("Code"), Some("Code"));
    assert_eq!(name("XTerm"), Some("XTerm"));
    assert_eq!(name("unknown"), None);
    assert_eq!(name(""), None);
}

#[test]
fn a_program_is_its_plainest_entry() {
    let fixture = Fixture::new();
    let entry = |exec: &str| format!("[Desktop Entry]\nType=Application\nName=Any\nExec={exec}\n");
    fixture.write("apps/foot-server.desktop", &entry("foot --server"));
    fixture.write("apps/foot.desktop", &entry("foot"));
    fixture.write("apps/a.view.desktop", &entry("view --new-window --private"));
    fixture.write("apps/b.view.desktop", &entry("view %U"));
    let index = AppIndex::scan_with_options(&[fixture.0.join("apps")], "Tileception", "C", &[]);
    let desktop_id = |program: &str| index.by_program(std::path::Path::new(program)).map(|app| app.desktop_id.as_str());
    assert_eq!(desktop_id("/usr/bin/foot"), Some("foot.desktop"));
    assert_eq!(desktop_id("view"), Some("b.view.desktop"));
}

#[test]
fn a_full_path_tells_programs_of_one_name_apart() {
    let fixture = Fixture::new();
    let entry = |exec: &str| format!("[Desktop Entry]\nType=Application\nName=Any\nExec={exec}\n");
    fixture.write("apps/alpha.desktop", &entry("python3 /opt/alpha/main.py"));
    fixture.write("apps/beta.desktop", &entry("python3 -u /opt/beta/main.py --window"));
    fixture.write("apps/gamma.desktop", &(entry("/opt/gamma/main.py") + "NoDisplay=true\n"));
    // A symlink matches its target, and a bare name may match either path.
    let real = fixture.write("real/tool", "");
    let link = fixture.0.join("link/tool");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    fixture.write("apps/linked.desktop", &entry(link.to_str().unwrap()));
    fixture.write("apps/other.desktop", &(entry(&format!("{} --service", real.display())) + "NoDisplay=true\n"));
    fixture.write("apps/view.desktop", &entry("view"));
    fixture.write("apps/view-service.desktop", &entry("/usr/bin/view --service"));
    let index = AppIndex::scan_with_options(&[fixture.0.join("apps")], "Tileception", "C", &[]);
    let desktop_id = |program: &Path| index.by_program(program).map(|app| app.desktop_id.as_str());
    assert_eq!(desktop_id(Path::new("/opt/alpha/main.py")), Some("alpha.desktop"));
    assert_eq!(desktop_id(Path::new("/opt/beta/main.py")), Some("beta.desktop"));
    assert_eq!(desktop_id(Path::new("/opt/gamma/main.py")), Some("gamma.desktop"));
    assert_eq!(desktop_id(Path::new("main.py")), Some("alpha.desktop"));
    assert_eq!(desktop_id(&real), Some("linked.desktop"));
    assert_eq!(desktop_id(Path::new("/usr/bin/view")), Some("view.desktop"));
}

#[test]
fn a_script_is_not_the_entry_of_another_script() {
    let fixture = Fixture::new();
    let entry = |exec: &str| format!("[Desktop Entry]\nType=Application\nName=Any\nExec={exec}\n");
    fixture.write("apps/alpha.desktop", &entry("env A=1 python3 /opt/alpha/main.py"));
    // A script with an interpreter shebang and a shell wrapper for another program.
    let direct = fixture.write("direct/tool.py", "#!/usr/bin/env python3\nprint()\n");
    let wrapper = fixture.write("bin/viewer", "#!/bin/sh\nexec python3 /opt/viewer/viewer\n");
    fixture.write("apps/direct.desktop", &entry(direct.to_str().unwrap()));
    fixture.write("apps/viewer.desktop", &entry(wrapper.to_str().unwrap()));
    let index = AppIndex::scan_with_options(&[fixture.0.join("apps")], "Tileception", "C", &[]);
    let by_script = |script: &Path| index.by_script(script).map(|app| app.desktop_id.as_str());
    assert_eq!(by_script(Path::new("/opt/alpha/main.py")), Some("alpha.desktop"));
    assert_eq!(by_script(Path::new("/opt/beta/main.py")), None);
    assert_eq!(by_script(Path::new("main.py")), Some("alpha.desktop"));
    assert_eq!(by_script(&direct), Some("direct.desktop"));
    assert_eq!(by_script(Path::new("/opt/other/tool.py")), None);
    assert_eq!(by_script(Path::new("/opt/viewer/viewer")), Some("viewer.desktop"));

    // Scripts can share an app ID based on their file name.
    let by_window = |app_id: &str, script: Option<&str>| {
        index.by_window(app_id, script.map(Path::new)).map(|app| app.desktop_id.as_str())
    };
    assert_eq!(by_window("main.py", Some("/opt/alpha/main.py")), Some("alpha.desktop"));
    assert_eq!(by_window("main.py", Some("/opt/beta/main.py")), None);
    assert_eq!(by_window("main.py", None), Some("alpha.desktop"));
    // An app ID matching the desktop entry identifies the app.
    assert_eq!(by_window("alpha", Some("/opt/beta/main.py")), Some("alpha.desktop"));
}

#[test]
fn looks_through_wrappers_for_the_program() {
    let fixture = Fixture::new();
    // Valve's own Steam entry.
    fixture.write(
        "apps/steam.desktop",
        "[Desktop Entry]\nType=Application\nName=Steam\nExec=sh -c 'STEAM_FRAME_FORCE_CLOSE=1 steam %U'\n\
         Categories=Network;FileTransfer;Game;\n",
    );
    fixture.write("apps/env.desktop", "[Desktop Entry]\nType=Application\nName=Env\nExec=env -u X A=1 /opt/env-app\n");
    fixture.write(
        "apps/login.desktop",
        "[Desktop Entry]\nType=Application\nName=Login\nExec=bash -lc \"exec \\\\\"/opt/My App/run\\\\\" --x; true\"\n",
    );
    fixture
        .write("apps/script.desktop", "[Desktop Entry]\nType=Application\nName=Script\nExec=/bin/sh /opt/start.sh\n");
    fixture.write("apps/shell.desktop", "[Desktop Entry]\nType=Application\nName=Shell\nExec=bash\n");
    let index = AppIndex::scan_with_options(&[fixture.0.join("apps")], "Tileception", "C", &[]);
    let program = |desktop_id: &str| index.get(desktop_id).unwrap().program();
    assert_eq!(program("steam.desktop").as_deref(), Some("steam"));
    assert_eq!(index.get("steam.desktop").unwrap().exec, "sh -c 'STEAM_FRAME_FORCE_CLOSE=1 steam '");
    assert_eq!(program("env.desktop").as_deref(), Some("/opt/env-app"));
    assert_eq!(program("login.desktop").as_deref(), Some("/opt/My App/run"));
    assert_eq!(program("script.desktop").as_deref(), Some("/opt/start.sh"));
    assert_eq!(program("shell.desktop"), None);
    // A shell is none of the entries that start through one.
    for shell in ["/usr/bin/dash", "sh", "/bin/bash"] {
        assert!(index.by_program(Path::new(shell)).is_none(), "{shell}");
    }
    assert_eq!(index.by_program(Path::new("/usr/games/steam")).unwrap().name, "Steam");
}

#[test]
fn looks_through_interpreters_for_the_script() {
    let program = |line: &str| {
        let args: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        tileception_apps::launched_program(&args)
    };
    assert_eq!(program("python3 /opt/tools/script.py").as_deref(), Some("/opt/tools/script.py"));
    assert_eq!(program("env A=1 /usr/bin/python3.12 -u -W ignore app.py --x").as_deref(), Some("app.py"));
    assert_eq!(program("python3 -m tool.gui").as_deref(), Some("tool.gui"));
    assert_eq!(program("java -cp /opt/lib -jar /opt/app.jar").as_deref(), Some("/opt/app.jar"));
    assert_eq!(program("gjs -m /opt/app.js").as_deref(), Some("/opt/app.js"));
    assert_eq!(program("python3 -c print()"), None);
    assert_eq!(program("python3").as_deref(), Some("python3"));
    assert_eq!(program("pythonish --x").as_deref(), Some("pythonish"));
}

#[test]
fn terminals_declare_how_to_start_them() {
    let fixture = Fixture::new();
    fixture.write(
        "apps/ghostty.desktop",
        "[Desktop Entry]\nType=Application\nName=Ghostty\nExec=ghostty\nCategories=System;TerminalEmulator;\n\
         X-TerminalArgExec=-e\nX-TerminalArgDir=--working-directory=\n",
    );
    fixture.write(
        "apps/spaced.desktop",
        "[Desktop Entry]\nType=Application\nName=Spaced\nExec=spaced\nX-TerminalArgDir=--dir\n",
    );
    fixture.write("apps/plain.desktop", "[Desktop Entry]\nType=Application\nName=Plain\nExec=plain\n");
    let index = AppIndex::scan_with_options(&[fixture.0.join("apps")], "Tileception", "C", &[]);
    let ghostty = &index.by_program(Path::new("ghostty")).unwrap().terminal_args;
    assert_eq!(ghostty.exec.as_deref(), Some("-e"));
    assert_eq!(ghostty.dir_args("/srv/a b"), Some(vec!["--working-directory=/srv/a b".to_string()]));
    let spaced = &index.by_program(Path::new("spaced")).unwrap().terminal_args;
    assert_eq!(spaced.dir_args("/srv"), Some(vec!["--dir".to_string(), "/srv".to_string()]));
    let plain = &index.by_program(Path::new("plain")).unwrap().terminal_args;
    assert_eq!((plain.exec.clone(), plain.dir_args("/srv")), (None, None));
}

#[test]
fn desktop_actions() {
    let fixture = Fixture::new();
    fixture.write(
        "apps/browser.desktop",
        "[Desktop Entry]\nType=Application\nName=Browser\nExec=browser %u\nActions=new-window;private;broken;missing;\n\n\
         [Desktop Action new-window]\nName=New Window\nName[nl]=Nieuw venster\nExec=browser --new-window %u\n\n\
         [Desktop Action private]\nName=New Private Window\nIcon=browser-private\nExec=browser --private-window\n\n\
         [Desktop Action broken]\nName=Broken\nExec=browser %Z\n\n\
         [Desktop Action unlisted]\nName=Unlisted\nExec=browser --unlisted\n",
    );
    fixture.write(
        "apps/hidden.desktop",
        "[Desktop Entry]\nType=Application\nName=Hidden\nExec=hidden\nNoDisplay=true\nActions=new;\n\n\
         [Desktop Action new]\nName=New Window\nExec=hidden --new\n",
    );
    let index = AppIndex::scan_with_options(&[fixture.0.join("apps")], "Tileception", "C", &[]);
    let app = index.get("browser.desktop").unwrap();
    let names = app.actions.iter().map(|action| action.name.as_str()).collect::<Vec<_>>();
    assert_eq!(names, ["New Window", "New Private Window"], "listed, named and runnable only");
    assert_eq!(app.actions[0].exec, "browser --new-window");
    assert_eq!(app.actions[1].icon.as_deref(), Some("browser-private"));
    assert_eq!(action_command_line(app, &app.actions[1], "ghostty -e"), "browser --private-window");
    let localized = AppIndex::scan_with_options(&[fixture.0.join("apps")], "Tileception", "nl_NL.UTF-8", &[]);
    assert_eq!(localized.get("browser.desktop").unwrap().actions[0].name, "Nieuw venster");

    let found = |query: &str| {
        index
            .search_actions(query, 10)
            .iter()
            .map(|(app, action)| format!("{}: {}", app.name, action.name))
            .collect::<Vec<_>>()
    };
    assert_eq!(found("private"), ["Browser: New Private Window"]);
    assert_eq!(found("new"), ["Browser: New Window", "Browser: New Private Window"], "hidden apps stay out");
    assert_eq!(found("browser priv"), ["Browser: New Private Window"]);
    assert!(found("browser").is_empty(), "the app's name alone is the app, not its actions");
    assert!(found("").is_empty());
}

#[test]
fn field_codes_and_shell_safe_quoting() {
    let index = scan("C", "Tileception");
    let app = index.get("editor.desktop").unwrap();
    assert_eq!(app.exec, "'/opt/Cafe Editor/bin/editor' 'hello world' % '\"quoted\"' '$HOME' '' 'a'\\''b'");
    assert_eq!(command_line(app, "ghostty -e"), format!("ghostty -e {}", app.exec));
    assert_eq!(command_line(app, ""), app.exec);
    let mut app = app.clone();
    app.terminal = false;
    assert_eq!(command_line(&app, "ghostty -e"), app.exec);
}

#[test]
fn extra_arguments_go_where_files_would() {
    let fixture = Fixture::new();
    let entries = [
        ("native", "spotify %U"),
        (
            "snap",
            "env BAMF_DESKTOP_FILE_HINT=/var/lib/snapd/desktop/applications/spotify_spotify.desktop /snap/bin/spotify %U",
        ),
        (
            "flatpak",
            "/usr/bin/flatpak run --branch=stable --arch=x86_64 --command=spotify --file-forwarding com.spotify.Client @@u %U @@",
        ),
        ("plain", "spotify --minimized"),
        ("chosen", "spotify --ozone-platform=x11 %U"),
        ("bare", "spotify --ozone-platform x11"),
        ("inline", "viewer --file=%f --quiet"),
        ("shell", "sh -c 'STEAM_FRAME_FORCE_CLOSE=1 steam %U'"),
        ("fish", "fish -c 'steam %U'"),
        ("apostrophe", "viewer --title=Bob's %f"),
        ("apostrophes", "viewer --title=Bob's \"Alice's\" %f"),
        ("zero", "sh -c 'viewer %U' viewer"),
        ("login", "bash -l -c 'viewer \"%f\"'"),
        ("single", "sh -c \"viewer '%f'\""),
        ("script", "sh /opt/run.sh -c %F"),
        ("positional", "sh -c 'viewer \"$1\" %U' launcher cover.png"),
        ("pipefail", "bash -o pipefail -c 'app %U'"),
        ("label", "sh -c \"viewer 'label %U suffix'\""),
        ("titled", "viewer --title='Two Words' %f"),
        ("dashdash", "bash -c -- 'viewer %U'"),
        ("whole", "sh -c '%U'"),
        ("first", "sh -c 'cd /tmp; %U'"),
        ("passed", "sh -c 'app \"$@\"' app %F"),
        ("data", "viewer /tmp/sh %F --quiet"),
        ("wrapped", "/usr/bin/env A=1 bash -c 'app %U'"),
    ];
    for (desktop_id, exec) in entries {
        fixture.write(
            &format!("apps/{desktop_id}.desktop"),
            &format!("[Desktop Entry]\nType=Application\nName={desktop_id}\nExec={exec}\n"),
        );
    }
    let index = AppIndex::scan_with_options(&[fixture.0.join("apps")], "Tileception", "C", &[]);
    let extra = ["--ozone-platform=wayland".to_owned(), "two words".to_owned()];
    let line = |desktop_id: &str| command_line_with(index.get(&format!("{desktop_id}.desktop")).unwrap(), "", &extra);
    assert_eq!(line("native"), "spotify --ozone-platform=wayland 'two words'");
    assert_eq!(
        line("snap"),
        "env BAMF_DESKTOP_FILE_HINT=/var/lib/snapd/desktop/applications/spotify_spotify.desktop /snap/bin/spotify --ozone-platform=wayland 'two words'"
    );
    assert_eq!(
        line("flatpak"),
        "/usr/bin/flatpak run --branch=stable --arch=x86_64 --command=spotify --file-forwarding com.spotify.Client --ozone-platform=wayland 'two words' @@u @@"
    );
    assert_eq!(line("plain"), "spotify --minimized --ozone-platform=wayland 'two words'");
    assert_eq!(line("chosen"), "spotify --ozone-platform=x11 'two words'");
    assert_eq!(line("bare"), "spotify --ozone-platform x11 'two words'");
    assert_eq!(line("inline"), "viewer --ozone-platform=wayland 'two words' --file= --quiet");
    // With a shell on the line, the files go after every argument: never
    // in front of or in place of its command line, where the shell would
    // run one as a command, whatever the options between. An entry that
    // passes them on itself (`"$@"`) still gets them there.
    assert_eq!(line("shell"), "sh -c 'STEAM_FRAME_FORCE_CLOSE=1 steam ' --ozone-platform=wayland 'two words'");
    assert_eq!(line("fish"), "fish -c 'steam ' --ozone-platform=wayland 'two words'");
    assert_eq!(line("zero"), "sh -c 'viewer ' viewer --ozone-platform=wayland 'two words'");
    assert_eq!(line("positional"), "sh -c 'viewer \"$1\" ' launcher cover.png --ozone-platform=wayland 'two words'");
    assert_eq!(line("pipefail"), "bash -o pipefail -c 'app ' --ozone-platform=wayland 'two words'");
    assert_eq!(line("dashdash"), "bash -c -- 'viewer ' --ozone-platform=wayland 'two words'");
    assert_eq!(line("whole"), "sh -c '' --ozone-platform=wayland 'two words'");
    assert_eq!(line("first"), "sh -c 'cd /tmp; ' --ozone-platform=wayland 'two words'");
    // Only the program counts as a shell, also behind `env`: a path that
    // happens to end in `sh` is an argument like any other.
    assert_eq!(line("data"), "viewer /tmp/sh --ozone-platform=wayland 'two words' --quiet");
    assert_eq!(line("wrapped"), "/usr/bin/env A=1 bash -c 'app ' --ozone-platform=wayland 'two words'");
    assert_eq!(line("passed"), "sh -c 'app \"$@\"' app --ozone-platform=wayland 'two words'");
    assert_eq!(line("label"), "sh -c 'viewer '\\''label  suffix'\\''' --ozone-platform=wayland 'two words'");
    assert_eq!(line("titled"), "viewer '--title=Two Words' --ozone-platform=wayland 'two words'");
    assert_eq!(line("login"), "bash -l -c 'viewer \"\"' --ozone-platform=wayland 'two words'");
    assert_eq!(line("single"), "sh -c 'viewer '\\'''\\''' --ozone-platform=wayland 'two words'");
    assert_eq!(line("script"), "sh /opt/run.sh -c '' --ozone-platform=wayland 'two words'");
    // An apostrophe inside a word, or without a partner, is part of it.
    assert_eq!(line("apostrophes"), "viewer '--title=Bob'\\''s' 'Alice'\\''s' --ozone-platform=wayland 'two words'");
    assert_eq!(line("apostrophe"), "viewer '--title=Bob'\\''s' --ozone-platform=wayland 'two words'");
    let app = index.get("native.desktop").unwrap();
    assert_eq!(command_line_with(app, "", &[]), command_line(app, ""));
    assert_eq!(command_line_with(app, "", &["$(boom)".to_owned()]), "spotify '$(boom)'");
}

#[test]
fn executable_checks_and_nested_ids() {
    let fixture = Fixture::new();
    let executable = fixture.write("bin/fixture-tool", "fixture, never executed\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let index = AppIndex::scan_with_options(&app_dirs(), "Tileception", "C", &[fixture.0.join("bin")]);
    assert_eq!(index.get("nested-tool.desktop").unwrap().name, "Nested Tool");
    fixture.write(
        "apps/absolute.desktop",
        &format!(
            "[Desktop Entry]\nType=Application\nName=Absolute\nExec=fixture-tool\nTryExec={}\n",
            executable.display()
        ),
    );
    // An empty TryExec names nothing to look for; the entry stays.
    fixture.write("apps/empty.desktop", "[Desktop Entry]\nType=Application\nName=Empty\nExec=fixture-tool\nTryExec=\n");
    let index = AppIndex::scan_with_options(&[fixture.0.join("apps")], "Tileception", "C", &[]);
    assert!(index.get("absolute.desktop").is_some());
    assert!(index.get("empty.desktop").is_some());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o644)).unwrap();
        let index = AppIndex::scan_with_options(&[fixture.0.join("apps")], "Tileception", "C", &[]);
        assert!(index.get("absolute.desktop").is_none());
    }
}

#[test]
fn ranked_search_usage_accents_and_limits() {
    let fixture = Fixture::new();
    let names = ["Cafe", "Cafe Plus", "The Cafe", "Decafeinated", "C-a-f-e", "Unrelated"];
    for (desktop_id, name) in names.iter().enumerate() {
        fixture.write(&format!("apps/{desktop_id}.desktop"), &format!("[Desktop Entry]\nType=Application\nName={name}\nExec=/usr/bin/runner\nGenericName=Coffee\nKeywords=caf\u{e9};\n"));
    }
    let index = AppIndex::scan_with_options(&[fixture.0.join("apps")], "Tileception", "C", &[]);
    let usage = HashMap::from([("5.desktop".to_owned(), Usage { count: 100, last_used: SystemTime::UNIX_EPOCH })]);
    let names = index.search("CAF\u{c9}", &usage, 100).iter().map(|app| app.name.as_str()).collect::<Vec<_>>();
    assert_eq!(names, ["Cafe", "Cafe Plus", "The Cafe", "Decafeinated", "C-a-f-e", "Unrelated"]);
    assert_eq!(index.search("", &usage, 1)[0].name, "Unrelated");
    assert_eq!(index.search("runner", &usage, 1)[0].name, "Unrelated");
    assert_eq!(index.search("coffee", &usage, 1)[0].name, "Unrelated");
    assert!(index.search("no-such-app", &usage, 20).is_empty());
    assert!(index.search("", &usage, 0).is_empty());
    let usage = HashMap::from([
        ("0.desktop".to_owned(), Usage { count: 10, last_used: SystemTime::UNIX_EPOCH }),
        ("1.desktop".to_owned(), Usage { count: 10, last_used: SystemTime::UNIX_EPOCH + Duration::from_secs(1) }),
    ]);
    assert_eq!(
        index.search("", &usage, 2).iter().map(|app| app.desktop_id.as_str()).collect::<Vec<_>>(),
        ["1.desktop", "0.desktop"]
    );
    assert_eq!(index.search("", &HashMap::new(), 1)[0].name, "C-a-f-e");
}

#[test]
fn refresh_detects_nested_add_remove_and_content_changes() {
    let fixture = Fixture::new();
    let dirs = [fixture.0.join("apps")];
    let mut index = AppIndex::scan_with_options(&dirs, "Tileception", "C", &[]);
    assert!(!index.changed_since_scan());
    let path = fixture.write("apps/nested/new.desktop", "[Desktop Entry]\nType=Application\nName=New\nExec=new\n");
    assert!(index.changed_since_scan());
    index.refresh();
    assert!(!index.changed_since_scan());
    assert!(index.get("nested-new.desktop").is_some());
    fs::write(&path, "[Desktop Entry]\nType=Application\nName=Changed Name\nExec=new\n").unwrap();
    assert!(index.changed_since_scan());
    index.refresh();
    assert_eq!(index.get("nested-new.desktop").unwrap().name, "Changed Name");
    fs::remove_file(path).unwrap();
    assert!(index.changed_since_scan());
    index.refresh();
    assert!(index.get("nested-new.desktop").is_none());
}

#[test]
fn icon_inheritance_size_scale_fallback_and_cycles() {
    let root = fixture_root().join("icons");
    let icons = IconLookup::new("current", std::slice::from_ref(&root));
    for (icon, size, scale, expected) in [
        ("editor", 16, 1, "current/16/apps/editor.svg"),
        ("editor", 40, 1, "current/48/apps/editor.svg"),
        ("editor", 32, 1, "current/16/apps/editor.svg"),
        ("editor", 24, 2, "current/24@2/apps/editor.svg"),
        ("vector", 80, 1, "current/scalable/apps/vector.svg"),
        ("inherited", 32, 1, "parent/32/apps/inherited.svg"),
        ("fallback", 32, 1, "hicolor/32/apps/fallback.svg"),
    ] {
        assert_eq!(icons.find(icon, size, scale), Some(root.join(expected)));
    }
    assert_eq!(icons.find("unthemed", 32, 1), Some(fixture_root().join("pixmaps/unthemed.xpm")));
    let absolute = root.join("current/16/apps/editor.svg");
    assert_eq!(icons.find(absolute.to_str().unwrap(), 32, 1), Some(absolute));
    assert!(icons.find("missing-tileception-fixture-icon", 32, 1).is_none());
    assert_eq!(
        IconLookup::new("missing-theme", std::slice::from_ref(&root)).find("fallback", 32, 1),
        Some(root.join("hicolor/32/apps/fallback.svg"))
    );
}

#[test]
fn icon_indexes_and_misses_are_cached() {
    let fixture = Fixture::new();
    fixture.write("icons/theme/index.theme", "[Icon Theme]\nDirectories=32/apps\n[32/apps]\nSize=32\nType=Fixed\n");
    let path = fixture.write("icons/theme/32/apps/one.svg", "<svg/>\n");
    let icons = IconLookup::new("theme", &[fixture.0.join("icons")]);
    fs::remove_file(fixture.0.join("icons/theme/index.theme")).unwrap();
    assert_eq!(icons.find("one", 32, 1), Some(path.clone()));
    assert!(icons.find("two", 32, 1).is_none());
    fixture.write("icons/theme/32/apps/two.svg", "<svg/>\n");
    assert!(icons.find("two", 32, 1).is_none());
    fs::remove_file(&path).unwrap();
    assert_eq!(icons.find("one", 32, 1), Some(path));
}

#[test]
fn malformed_exec_and_non_application_groups_are_ignored() {
    let fixture = Fixture::new();
    for (desktop_id, entry) in [
        ("unknown", "[Desktop Entry]\nType=Application\nName=Invalid\nExec=program %z\n"),
        ("unclosed", "[Desktop Entry]\nType=Application\nName=Invalid\nExec=program \"unclosed\n"),
        ("link", "[Desktop Entry]\nType=Link\nName=Link\nExec=program\n"),
        ("wrong-group", "[Desktop Action test]\nType=Application\nName=Wrong\nExec=program\n"),
    ] {
        fixture.write(&format!("apps/{desktop_id}.desktop"), entry);
    }
    let index = AppIndex::scan_with_options(&[fixture.0.join("apps")], "Tileception", "C", &[]);
    assert!(index.search("", &HashMap::new(), 100).is_empty());
}
