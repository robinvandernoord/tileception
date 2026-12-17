//! `tileception-files`: conversions, tools and file actions from a shell,
//! and the program the compositor starts to carry them out.
//!
//! ```text
//! tileception-files list <file>...
//! tileception-files run <action> [--to <folder>] [--password-stdin] [--order <pages>] [--region <area>]...
//!                        [--start <time> --end <time>] <file>...
//! tileception-files frame <video> <out.png> [--at <seconds>]
//! tileception-files probe [--preview <png>] <file>
//! tileception-files devices [--json]
//! tileception-files send --to <device> [--pin-stdin] <file>...
//! tileception-files receive [--folder <folder>] [--idle-minutes <n>] [--json]
//! ```
//!
//! `job` is for the compositor: a request and a staging folder as JSON on
//! standard input, and how the job ended as one line of JSON.

use std::{
    io::{BufRead, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::mpsc,
    time::Duration,
};

use serde::Deserialize;
use tileception_files::{
    catalog::{Family, LocalProvider, Selection, Status},
    jobs::{self, Caps, Handle, Job, Outcome, Secret},
    local_receive::{self, Event, Identity},
    local_send::{self, Peer},
    media,
    request::Request,
    video_region::{self, Region},
};

const USAGE: &str = "\
tileception-files: conversions, tools and file actions, and LocalSend

  list <file>...            what can be done with these files, one action a
                            line: its name, what it is called, and `ready` or
                            what it needs
  run <action> <file>...    carry one out, such as convert:webp or
                            tools:rotate_left; results are put beside the
                            originals and their paths printed
      --to <folder>         where actions:move moves to
      --password-stdin      read the password for tools:password and
                            tools:unlock from standard input
      --order <pages>       the pages tools:pages copies a PDF into, such as
                            3,1,2 or 5-8,z-1 (z is the last page; :odd and
                            :even pick every other page)
      --region <l,t,w,h>    the area tools:video_crop keeps, or one that
                            tools:video_redact hides under blocks (repeat it
                            for several): left, top, width and height in the
                            video's pixels, as `frame` shows them
  frame <video> <out.png>   save a still of a video and print its size as
                            JSON; its pixels are those --region counts in
      --at <seconds>        where to take it (default: a tenth in, at most
                            five seconds)
      --start <time>        where the part tools:trim keeps, or that
      --end <time>          tools:bleep and tools:silence cover, starts and
                            ends: 90, 1:30, 1:02:03.5 or 1m30s
  probe <file>              how long a video or recording plays, and
                            whether it has a picture and sound, as JSON
      --preview <png>       also write a strip of frames, or the sound's
                            waveform, there
      --size <w>x<h>        how big the preview is (default: 960x72)
  devices [--json]          nearby devices that have LocalSend open
      --this-machine        also a LocalSend that runs on this machine
  send --to <device> <file>...
                            send files to one of them, by its name or address
      --pin-stdin           read the PIN the device asks for from standard
                            input
      --this-machine        also look for a LocalSend on this machine
  receive                   be listed on nearby devices and take what they
                            send, without asking, until stopped
      --folder <folder>     where it goes (default: Downloads)
      --idle-minutes <n>    stop after this long without a transfer
                            (default: 10)
      --json                print what happens as JSON, a line each
";

fn main() -> ExitCode {
    let mut arguments: Vec<String> = std::env::args().skip(1).collect();
    if arguments.is_empty() || arguments.iter().any(|argument| argument == "--help" || argument == "-h") {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let command = arguments.remove(0);
    let done = match command.as_str() {
        "list" => list(&arguments),
        "run" => run(arguments),
        "job" => job(),
        "frame" => frame(arguments),
        "probe" => probe(arguments),
        "devices" => devices(&arguments),
        "send" => send(arguments),
        "receive" => receive(arguments),
        other => Err(format!("{other:?} is not a command; see tileception-files --help")),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("tileception-files: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Takes `--name value` out of the arguments.
fn option(arguments: &mut Vec<String>, name: &str) -> Result<Option<String>, String> {
    let Some(place) = arguments.iter().position(|argument| argument == name) else { return Ok(None) };
    if place + 1 >= arguments.len() {
        return Err(format!("{name} needs a value"));
    }
    arguments.remove(place);
    Ok(Some(arguments.remove(place)))
}

/// Takes `--name` out of the arguments. Whether it was there.
fn flag(arguments: &mut Vec<String>, name: &str) -> bool {
    let before = arguments.len();
    arguments.retain(|argument| argument != name);
    arguments.len() != before
}

/// The files named, as full paths: a job runs elsewhere than here.
fn files(arguments: &[String]) -> Result<Vec<PathBuf>, String> {
    if let Some(unknown) = arguments.iter().find(|argument| argument.starts_with("--")) {
        return Err(format!("{unknown} is not an option here"));
    }
    if arguments.is_empty() {
        return Err("name at least one file".into());
    }
    arguments.iter().map(|file| std::path::absolute(file).map_err(|error| format!("{file}: {error}"))).collect()
}

fn first_line() -> Result<String, String> {
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).map_err(|error| error.to_string())?;
    Ok(line.trim_end_matches(['\n', '\r']).to_string())
}

fn list(arguments: &[String]) -> Result<(), String> {
    let selection = Selection::new(files(arguments)?);
    let caps = Caps::current();
    for family in Family::ALL {
        for entry in LocalProvider::entries(&selection, family, &caps) {
            let state = match &entry.status {
                Status::Ready => "ready",
                Status::Unavailable(why) => why.as_str(),
            };
            println!("{}:{}\t{}\t{state}", family.name(), entry.key, entry.label);
        }
    }
    Ok(())
}

/// Where a job started from a shell makes its results before they are put
/// beside their originals.
fn stage() -> PathBuf {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"));
    cache.join(format!("tileception/file-actions/{}-cli", std::process::id()))
}

/// Carries a job out here and puts what it made beside the originals.
fn finish(job: &Job) -> Result<(), String> {
    let stage = stage();
    let outcome = jobs::carry_out(job, &stage, &Handle::in_this_group());
    let placed = match &outcome {
        Outcome::Done(outputs) => jobs::place(outputs),
        Outcome::Failed(why) => Err(why.clone()),
        Outcome::Cancelled => Err("stopped".into()),
    };
    let _ = std::fs::remove_dir_all(&stage);
    for path in placed? {
        println!("{}", path.display());
    }
    Ok(())
}

fn run(mut arguments: Vec<String>) -> Result<(), String> {
    let folder = option(&mut arguments, "--to")?;
    let order = option(&mut arguments, "--order")?;
    let asks = flag(&mut arguments, "--password-stdin");
    let mut areas = Vec::new();
    while let Some(area) = option(&mut arguments, "--region")? {
        areas.push(Region::parse(&area)?);
    }
    let time = |text: Option<String>, name: &str| -> Result<Option<u64>, String> {
        text.map(|text| {
            media::parse_time(&text).ok_or_else(|| format!("{name} needs a time such as 1:30 or 90, not {text:?}"))
        })
        .transpose()
    };
    let start = time(option(&mut arguments, "--start")?, "--start")?;
    let end = time(option(&mut arguments, "--end")?, "--end")?;
    if arguments.is_empty() {
        return Err("run needs an action, then files".into());
    }
    let action = arguments.remove(0);
    let mut request = Request::plain(&action, files(&arguments)?);
    request.folder = folder.map(|folder| std::path::absolute(&folder).unwrap_or_else(|_| folder.into()));
    request.order = order;
    if asks {
        request.secret = Some(Secret(first_line()?));
    }
    if !areas.is_empty() {
        request.regions = video_areas(&request.inputs, &areas)?;
    }
    if start.is_some() || end.is_some() {
        let (start, end) = (start.unwrap_or(0), end.ok_or("--start needs --end too")?);
        request.span = Some(media::Span::new(start, end).ok_or("--end has to be after --start")?);
    }
    finish(&request.job(&Caps::current())?)
}

/// Areas of a video cut to its frames and made even, as cropping and
/// pixelating need them. A frame is taken to learn their size.
fn video_areas(inputs: &[PathBuf], areas: &[(u32, u32, u32, u32)]) -> Result<Vec<Region>, String> {
    let [video] = inputs else { return Err("--region is for one video at a time".into()) };
    let folder = stage();
    std::fs::create_dir_all(&folder).map_err(|error| format!("{}: {error}", folder.display()))?;
    let frame = video_region::still_frame(video, &folder.join("frame.png"), None);
    let _ = std::fs::remove_dir_all(&folder);
    let frame = frame?;
    areas
        .iter()
        .map(|&(left, top, width, height)| {
            Region::fit(left, top, width, height, (frame.width, frame.height)).ok_or_else(|| {
                format!("{left},{top},{width},{height} is outside the {} x {} video", frame.width, frame.height)
            })
        })
        .collect()
}

/// A still of a video, for picking areas on.
fn frame(mut arguments: Vec<String>) -> Result<(), String> {
    let time = option(&mut arguments, "--at")?
        .map(|text| {
            text.parse::<f64>()
                .ok()
                .filter(|time| time.is_finite() && *time >= 0.0)
                .ok_or(format!("--at needs seconds, not {text:?}"))
        })
        .transpose()?;
    let [video, out] = files(&arguments)?.try_into().map_err(|_| "frame needs a video and a PNG to write")?;
    let frame = video_region::still_frame(&video, &out, time)?;
    println!("{}", serde_json::to_string(&frame).map_err(|error| error.to_string())?);
    Ok(())
}

/// A job from the compositor.
#[derive(Deserialize)]
struct Asked {
    request: Request,
    stage: PathBuf,
}

fn job() -> Result<(), String> {
    let mut asked = String::new();
    std::io::stdin().read_to_string(&mut asked).map_err(|error| error.to_string())?;
    let asked: Asked =
        serde_json::from_str(&asked).map_err(|error| format!("the request is not understood: {error}"))?;
    let outcome = match asked.request.job(&Caps::current()) {
        Ok(job) => jobs::carry_out(&job, &asked.stage, &Handle::in_this_group()),
        Err(why) => Outcome::Failed(why),
    };
    jobs::tidy_stage(&asked.stage, &outcome);
    println!("{}", serde_json::to_string(&outcome).map_err(|error| error.to_string())?);
    Ok(())
}

fn probe(mut arguments: Vec<String>) -> Result<(), String> {
    let preview = option(&mut arguments, "--preview")?;
    let size = option(&mut arguments, "--size")?;
    let (width, height) = match size {
        Some(size) => size
            .split_once('x')
            .and_then(|(width, height)| Some((width.parse::<u32>().ok()?, height.parse::<u32>().ok()?)))
            .filter(|(width, height)| (16..=4096).contains(width) && (16..=1024).contains(height))
            .ok_or_else(|| format!("--size needs a size such as 960x72, not {size:?}"))?,
        None => (960, 72),
    };
    let [file] = files(&arguments)?.try_into().map_err(|_| "probe takes one file".to_string())?;
    let preview = preview.map(|preview| std::path::absolute(&preview).unwrap_or_else(|_| preview.into()));
    let probed = media::probe(&file, preview.as_deref(), width, height)?;
    println!("{}", serde_json::to_string(&probed).map_err(|error| error.to_string())?);
    Ok(())
}

fn devices(arguments: &[String]) -> Result<(), String> {
    let own = arguments.iter().any(|argument| argument == "--this-machine");
    let peers = local_send::discover(local_send::SEARCH, own);
    if arguments.iter().any(|argument| argument == "--json") {
        println!("{}", serde_json::to_string(&peers).map_err(|error| error.to_string())?);
        return Ok(());
    }
    if peers.is_empty() {
        eprintln!("No device found. Open LocalSend on the other device, on the same network.");
    }
    for peer in peers {
        println!("{}\t{}:{}", peer.label(), peer.address, peer.port);
    }
    Ok(())
}

/// The device meant by a name or an address, among those nearby.
fn device(wanted: &str, peers: &[Peer]) -> Result<Peer, String> {
    let named: Vec<&Peer> = peers
        .iter()
        .filter(|peer| {
            peer.alias.eq_ignore_ascii_case(wanted)
                || peer.label().eq_ignore_ascii_case(wanted)
                || peer.address.to_string() == wanted
        })
        .collect();
    match named.as_slice() {
        [one] => Ok((*one).clone()),
        [] if peers.is_empty() => Err("no device found; open LocalSend on it, on the same network".into()),
        [] => {
            let known: Vec<String> = peers.iter().map(Peer::label).collect();
            Err(format!("no device is called {wanted:?}; nearby: {}", known.join(", ")))
        }
        _ => Err(format!("several devices are called {wanted:?}; name one by its address")),
    }
}

fn send(mut arguments: Vec<String>) -> Result<(), String> {
    let wanted = option(&mut arguments, "--to")?.ok_or("send needs --to <device>")?;
    let pin = flag(&mut arguments, "--pin-stdin").then(first_line).transpose()?;
    let own = flag(&mut arguments, "--this-machine");
    let inputs = files(&arguments)?;
    let peer = device(&wanted, &local_send::discover(local_send::SEARCH, own))?;
    eprintln!("Sending to {}; it asks there whether to accept.", peer.label());
    finish(&Job::send(inputs, peer, pin.map(Secret)))
}

/// The folder downloads go to: the one the desktop's settings name, or
/// `Downloads` in the home folder.
fn downloads() -> PathBuf {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let settings = std::env::var_os("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from);
    let listed = std::fs::read_to_string(settings.join("user-dirs.dirs")).unwrap_or_default();
    local_receive::downloads_in(&listed, &home)
}

fn receive(mut arguments: Vec<String>) -> Result<(), String> {
    let folder = option(&mut arguments, "--folder")?;
    let idle = option(&mut arguments, "--idle-minutes")?;
    let port = option(&mut arguments, "--port")?;
    let json = flag(&mut arguments, "--json");
    // For the compositor, which stops it by closing its input.
    let until_closed = flag(&mut arguments, "--until-input-closes");
    if let Some(extra) = arguments.first() {
        return Err(format!("{extra} is not an option of receive"));
    }
    let folder = match folder {
        Some(folder) => std::path::absolute(&folder).map_err(|error| format!("{folder}: {error}"))?,
        None => downloads(),
    };
    let minutes: u64 = match idle {
        Some(idle) => idle.parse().map_err(|_| format!("--idle-minutes needs a number, not {idle:?}"))?,
        None => 10,
    };
    let port = port.map(|port| port.parse::<u16>().map_err(|_| format!("--port needs a number, not {port:?}")));
    let identity = Identity::load_or_make(&local_receive::identity_folder())?;
    let (events, heard) = mpsc::channel();
    let events = std::sync::Mutex::new(events);
    let report = move |event| {
        if let Ok(events) = events.lock() {
            let _ = events.send(event);
        }
    };
    let idle = Duration::from_secs(minutes.max(1) * 60);
    let receiver = local_receive::start(folder.clone(), idle, &identity, port.transpose()?, report)?;
    if until_closed {
        let receiver = receiver.clone();
        let watching = std::thread::Builder::new().name("tileception-files-input".into()).spawn(move || {
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
            receiver.stop();
        });
        watching.map_err(|error| error.to_string())?;
    }
    for event in heard {
        let ended = matches!(event, Event::Stopped(_));
        if json {
            println!("{}", serde_json::to_string(&event).map_err(|error| error.to_string())?);
        } else {
            say(&event, &folder);
        }
        let _ = std::io::stdout().flush();
        if let Event::Stopped(Err(error)) = event {
            return Err(error);
        }
        if ended {
            break;
        }
    }
    Ok(())
}

fn say(event: &Event, folder: &Path) {
    match event {
        Event::Listening { alias, port } => {
            println!(
                "Listed as {alias} in LocalSend on nearby devices (port {port}). Files go to {}.",
                folder.display()
            );
        }
        Event::Offered { from, count } => println!("{from} sends {count} file(s)"),
        Event::Received { from, files, complete } => {
            for file in files {
                println!("{}", file.display());
            }
            if !complete {
                println!("The rest of what {from} sent did not arrive.");
            }
        }
        Event::Stopped(_) => println!("No longer receiving."),
    }
}
