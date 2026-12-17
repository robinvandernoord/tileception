//! Starting the `tileception-files` program from another one, the way the
//! compositor does: what it prints comes back a line at a time, and it can
//! be stopped along with every program it started.

use std::{
    ffi::OsString,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{ChildStdin, Command, Stdio},
};

use crate::jobs::Handle;

pub const PROGRAM: &str = "tileception-files";

/// The program: beside the one that asks, as in a build folder or an
/// installation, else wherever `PATH` has it.
pub fn program() -> Option<PathBuf> {
    let beside = std::env::current_exe().ok().map(|exe| exe.with_file_name(PROGRAM));
    if let Some(beside) = beside.filter(|beside| beside.is_file()) {
        return Some(beside);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|folder| folder.join(PROGRAM)).find(|program| program.is_file())
}

/// The program at work.
pub struct Call {
    pub handle: Handle,
    /// Its input, for as long as it is to be kept open: closing it tells a
    /// program that waits on it to finish.
    input: Option<ChildStdin>,
}

impl Call {
    pub fn close_input(&mut self) {
        self.input = None;
    }
}

/// Runs the program with `arguments`, `input` on its standard input, which
/// then stays open when `keep_input` says so. `line` gets each line it
/// prints and `done` whether it ended well, both on a thread of their own.
pub fn call(
    arguments: &[OsString],
    input: &[u8],
    keep_input: bool,
    mut line: impl FnMut(String) + Send + 'static,
    done: impl FnOnce(bool) + Send + 'static,
) -> Result<Call, String> {
    use std::os::unix::process::CommandExt;
    let program = program().ok_or_else(|| format!("{PROGRAM} is not installed"))?;
    // In a group of its own, so stopping it stops what it started too.
    let mut child = Command::new(&program)
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|error| format!("cannot run {}: {error}", program.display()))?;
    let mut stdin = child.stdin.take();
    if let Some(stdin) = stdin.as_mut() {
        // One that ended already is found out below, by what it printed.
        let _ = stdin.write_all(input);
        let _ = stdin.flush();
    }
    let printed = child.stdout.take();
    let handle = Handle::holding(child);
    let waiting = handle.clone();
    let spawned = std::thread::Builder::new().name("tileception-files-call".into()).spawn(move || {
        if let Some(printed) = printed {
            for printed in BufReader::new(printed).lines().map_while(Result::ok) {
                line(printed);
            }
        }
        done(waiting.wait().unwrap_or(false));
    });
    if let Err(error) = spawned {
        handle.cancel();
        return Err(format!("cannot follow {PROGRAM}: {error}"));
    }
    Ok(Call { handle, input: stdin.filter(|_| keep_input) })
}
