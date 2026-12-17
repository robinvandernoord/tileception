//! The `tileception-files` program as the compositor and a shell use it.

#![allow(clippy::unwrap_used, reason = "test setup and assertions should fail immediately on unexpected errors")]

use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use tileception_files::jobs::Outcome;

const PROGRAM: &str = env!("CARGO_BIN_EXE_tileception-files");

fn folder(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!("tileception-files-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

fn has(program: &str) -> bool {
    Command::new(program).arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok()
}

/// Runs the program with a job on its input, as the compositor does.
fn job(request: &serde_json::Value, stage: &Path) -> Outcome {
    let mut program = Command::new(PROGRAM).arg("job").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let asked = serde_json::json!({ "request": request, "stage": stage });
    program.stdin.take().unwrap().write_all(asked.to_string().as_bytes()).unwrap();
    let printed = program.wait_with_output().unwrap();
    assert!(printed.status.success());
    serde_json::from_slice(&printed.stdout).unwrap()
}

#[test]
fn a_shell_lists_and_runs_actions() {
    let folder = folder("shell");
    let note = folder.join("note.txt");
    std::fs::write(&note, "hello").unwrap();
    let listed = Command::new(PROGRAM).arg("list").arg(&note).output().unwrap();
    let listed = String::from_utf8(listed.stdout).unwrap();
    assert!(listed.contains("actions:path\tCopy path\tready"), "{listed}");
    assert!(listed.lines().all(|line| line.split('\t').count() == 3), "{listed}");

    // Moving needs nothing but mv.
    let into = folder.join("into");
    std::fs::create_dir_all(&into).unwrap();
    let moved = Command::new(PROGRAM).args(["run", "actions:move", "--to"]).arg(&into).arg(&note).output().unwrap();
    assert!(moved.status.success(), "{}", String::from_utf8_lossy(&moved.stderr));
    assert_eq!(std::fs::read_to_string(into.join("note.txt")).unwrap(), "hello");

    let unknown = Command::new(PROGRAM).args(["run", "convert:nope"]).arg(into.join("note.txt")).output().unwrap();
    assert!(!unknown.status.success());
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("there is no convert:nope"));
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn the_compositor_gets_a_job_done_and_told_how_it_went() {
    let folder = folder("job");
    let note = folder.join("note.txt");
    std::fs::write(&note, "hello").unwrap();
    let stage = folder.join("stage");
    if has("tar") {
        let request = serde_json::json!({ "action": "convert:tar", "inputs": [note] });
        let Outcome::Done(outputs) = job(&request, &stage) else { panic!("the archive was not made") };
        assert_eq!(outputs.len(), 1);
        assert_eq!(outputs[0].beside, folder);
        assert!(outputs[0].staged.starts_with(&stage) && outputs[0].staged.is_file());
        // Only the result is left in the staging folder.
        assert!(!stage.join("tmp").exists());
    }
    // What cannot be done is said, and leaves nothing behind.
    let stage = folder.join("stage-2");
    let request = serde_json::json!({ "action": "tools:crop", "inputs": [note] });
    let Outcome::Failed(why) = job(&request, &stage) else { panic!("cropping a text file worked") };
    assert!(!why.is_empty());
    assert!(!stage.exists());
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn a_started_program_is_followed_and_can_be_stopped() {
    // Not installed beside this test, so the way to it is by PATH.
    let beside = Path::new(PROGRAM).parent().unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut folders: Vec<PathBuf> = vec![beside.to_path_buf()];
    folders.extend(std::env::split_paths(&path));
    // SAFETY: tests of this file that read the environment run after this
    // one set it, or do not read PATH's change: it only adds a folder.
    #[allow(unsafe_code, reason = "the program under test is found by PATH")]
    unsafe {
        std::env::set_var("PATH", std::env::join_paths(folders).unwrap());
    }
    let (said, heard) = std::sync::mpsc::channel();
    let lines = said.clone();
    let call = tileception_files::helper::call(
        &["list".into(), "/tmp/some file.png".into()],
        b"",
        false,
        move |line| lines.send(Some(line)).unwrap(),
        move |well| {
            assert!(well);
            said.send(None).unwrap();
        },
    )
    .unwrap();
    let mut printed = Vec::new();
    while let Some(line) = heard.recv_timeout(std::time::Duration::from_secs(20)).unwrap() {
        printed.push(line);
    }
    assert!(printed.iter().any(|line| line.starts_with("convert:jpg\t")), "{printed:?}");
    assert!(!call.handle.cancelled());

    // One that waits on its input ends when it is stopped.
    let (ended, wait) = std::sync::mpsc::channel();
    let waiting = tileception_files::helper::call(
        &["job".into()],
        b"",
        true,
        |_| {},
        move |well| {
            ended.send(well).unwrap();
        },
    )
    .unwrap();
    waiting.handle.cancel();
    assert!(!wait.recv_timeout(std::time::Duration::from_secs(20)).unwrap());
    assert!(waiting.handle.cancelled());
}
