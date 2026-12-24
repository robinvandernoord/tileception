# Tileception contributor instructions

## Commit types and releases

- Use `feat` and `fix` only for changes users experience in an installed
  Tileception release. Both types appear in the changelog and can trigger a
  version bump.
- Use `build` for changes to how Tileception is built or packaged, including
  build dependencies and the CI steps that run those builds. A broken build
  step still takes `build`, for example `build(ci): install build dependencies`.
- Use `chore` for internal maintenance, including website tooling, generated
  website pages, website CI and release automation. For example,
  `chore(website): render changelog entries with Markdown`.
- Use `docs` for user documentation such as `docs/` and the README. Vommit
  includes `docs` in the changelog. Use `chore(agents)` for `AGENTS.md`.

## Building and checking Tileception

Use [cargo-plane](https://github.com/robinvandernoord/cargo-plane) for Cargo
development commands so the same workflow works locally and on a remote builder.
Run setup from the repository root before building. Do not silently fall back to
plain Cargo when a remote or binary installation fails.

## Install and choose a builder

Rust/Cargo, Make, curl and Bash must be installed locally. Install cargo-plane:

```sh
make tools
```

This installs cargo-binstall with its upstream binary install script if needed,
then installs cargo-plane with `cargo binstall --no-confirm --disable-strategies
compile 'cargo-plane@>=0.2'`. Existing cargo-plane installations are upgraded
if they lack unattended setup support. When binstall fails, for example
because a proxy or rate limit refuses its GitHub API lookups,
`scripts/install-cargo-plane.sh` downloads the same release archive directly,
taking the version from the crates.io index. Source compilation is disabled to
keep installation usable on small machines. If no binary is available, report
the failure and wait for the release to become available.
`make deps` also runs this tool installation before checking system packages.
`make deps` uses rustup to install rustfmt and Clippy. If you have Rust without
rustup, install both tools beforehand. `make deps` prompts before installing
system packages. Run `make deps YES=1` to skip the prompt, for example in CI or
a container without a terminal.

On a machine with more than 4 GB of RAM, the simplest setup is local execution:

```sh
cargo plane setup local
make deps
```

On a machine with 4 GB of RAM or less, use a remote builder, for example a
GitHub Codespace with more than 4 GB of RAM. Install `ssh`, `rsync` and the
[GitHub CLI](https://cli.github.com/) locally, then run:

```sh
gh auth login --scopes codespace
make codespace
export CARGO_PLANE_REMOTE=codespace
```

Skip login when already authenticated with Codespaces access. `make codespace`
uses cargo-plane 0.2's unattended setup to reuse the configured `codespace`
remote or create one when needed. New machines request at least 16 GB of RAM
(normally 4 CPUs) and a 30-minute idle timeout. Setup installs the basic remote
Rust build tools. The target then runs `apt-get update` on that machine and
installs only this project's build and test dependencies: the `build`, `test`
and `recommended` groups of `deps/debian.txt`. A package that only the tests
need goes in `test`, which `make deps`, CI and the builders all install.
It always selects the named `codespace` remote, even if another builder is
currently selected. Repeating the target refreshes dependencies on the same
machine. Creation options do not resize an existing Codespace.

Override creation options or explicitly choose an existing Codespace:

```sh
make codespace CODESPACE_ARGS='--ram 32 --idle-timeout 60'
make codespace CODESPACE_ARGS='--codespace existing-codespace-name'
```

Use `cargo plane shell` for interactive remote provisioning. `cargo plane exec`
runs noninteractive commands in the synced project, for example
`cargo plane exec scripts/deps.sh check build`. `make deps` installs system
packages on the local machine, including runtime and optional desktop helpers;
it refreshes apt indexes before installing missing packages. Use `make codespace`
to provision the remote builder instead.

Setup stores personal machine settings in `.cargo/plane.toml` and ignores that
file via `.cargo/.gitignore`. Keep machine settings untracked. Configuration is
also found from the crates below the root. To select among existing
builders, use `CARGO_PLANE_REMOTE=local` or `CARGO_PLANE_REMOTE=codespace`, or
`cargo plane --remote <name> <command>`. Check with `cargo plane status`; stop a
remote builder with `cargo plane land` when finished. Codespaces consume GitHub
compute and storage allowances; choose an idle timeout longer than a full build.

## Commands

Prefer the Make targets, which use the selected cargo-plane builder:

| Task                                                | Make target   | Cargo equivalent                                                                                                                 |
| --------------------------------------------------- | ------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| Release compositor                                  | `make build`  | `cargo plane build --release -p tileception`                                                                                     |
| All tests, including the browser client             | `make test`   | `cargo plane test --workspace`, plus the browser client's tests                                                                  |
| Formatting and Clippy, including the browser client | `make lint`   | `cargo plane fmt --all --check` and `cargo plane clippy --workspace --all-targets -- -D warnings`, plus the browser client's     |
| Nested compositor                                   | `make nested` | `cargo plane run --profile dev-install -p tileception -- --nested`                                                               |
| Quick check                                         |               | `cargo plane check --workspace`                                                                                                  |
| One crate's tests                                   |               | `cargo plane test -p tileception-core`                                                                                           |

Replace `cargo build`, `check`, `test`, `clippy`, `run` and `fmt` with
`cargo plane build`, `check`, `test`, `clippy`, `run` and `fmt` respectively,
preserving arguments and the `--` separator. Formatting still runs locally;
`make deps` prepares the local rustfmt and Clippy components.

`make test` checks for OpenH264 on the builder and runs the workspace tests
with `TILECEPTION_REQUIRE_OPENH264=1`. The handoff video tests fail if they
cannot load the library. Run `make test REQUIRE_OPENH264=0` to let them skip
when OpenH264 is unavailable.

`tileception-handoff-web` targets WebAssembly and has an independent workspace.
Root `--workspace` commands do not check or test it. Run commands from its
directory, as Make does.

The `tileception-notify` tests start a private session bus. `make test` runs
the workspace tests through `cargo plane exec env -u DBUS_SESSION_BUS_ADDRESS
cargo test` to clear the builder's session bus variable. Do the same when
testing that crate alone. The plain Cargo invocation inside `exec` runs on the
selected builder.

`make test` also runs the browser client's tests in
`crates/tileception-handoff-web/tests` on the builder with Node.js
(`node --test`). They must pass on Node 18, which Ubuntu 24.04 ships.

`cargo plane build` copies binaries back to `target/`; `cargo plane run` builds
on the builder and runs locally. For locally runnable artifacts, match the
CPU architecture and use a builder with glibc no newer than the local system.
The local system also needs the linked runtime libraries. Use
`cargo plane test --local-run` for tests that need local hardware; this skips
doctests. A nested compositor needs a local graphical session.

`make install` and `./install-session.sh` build through cargo-plane, then
install the session locally and request sudo for system files. Set up the
builder first and use `make deps` for local build/runtime packages.
Debian packaging (`make deb` and `make deb-docker`) deliberately uses plain
Cargo inside its distribution-specific build environment so library dependency
detection and cross-compilation use that environment's libraries and tools.

CI installs cargo-plane with `make tools` and selects `cargo plane setup local`
before running the same lint and test targets.

## Trying changes before reporting them

Building and unit tests do not show how input, focus, windows, menus or popups
behave. Try such changes in headless instances, driven with `tileception msg`
and checked with its screenshots, before saying they work. Changes to handoff
need two headless instances linked over localhost, which stand in for two
machines. [Development](docs/development.md) describes both setups. Always
target your own instances with `TILECEPTION_SOCKET`: without it, `tileception
msg` reaches the user's running desktop. Say plainly what was only built and
what was tried.

## Roadmap

Track work in [GitHub Issues](https://github.com/robinvandernoord/tileception/issues?q=is%3Aissue+is%3Aopen+label%3Ahorizon%3Anext%2Chorizon%3Alater%2Chorizon%3Asomeday)
and the [work queue board](https://github.com/users/robinvandernoord/projects/2).
Use these labels to track issues and PRs.

- `type:` marks an issue as a `bug` or `feature`. `area:` identifies the affected
  part of the project.
- `horizon:` (`next`, `later` or `someday`) puts the issue on the roadmap.
- Every open issue has one `stage:` label. Robin handles `new`, `decide` and
  `test`. Agents handle `triage`, `build`, `review`, `fix` and `copy`. Issues
  labeled `idea`, `investigate` or `planned` are in the backlog. A `blocked`
  issue needs someone else to act.
- `from:user` marks a user report. `requires:hardware` means testing requires
  specific hardware.
- At `test`, Robin may ask for clean commits in a comment on the issue or PR. The
  Test agent then opens a new PR with clean commits, which Robin merges with
  **Rebase and merge**.

Keep the stage label on the issue, including while its PR is open. When you
start work, set the stage and link your work in the issue. If the issue already
has an agent stage, check who is working on it and coordinate before starting.
Keep lasting design decisions in [Architecture and design decisions](docs/architecture.md).

## Buttons

Every button Tileception draws itself goes through `Painter::button` with a
`ui::Button`, which says what the button is: its label or glyph, its `Look`
(primary, plain, warning or quiet) and whether it is enabled, focused or round.
The painter decides the fill, border, radius, text, hover and focus ring, so a
change of style is made there and reaches every button. Do not assemble a
button from `Shape` and `painter.text` at the call site, and do not write the
accent gradient out by hand: a test in `ui.rs` lists the few marks that keep
it. If a button needs something `Button` cannot say, extend `Button`.

## Text fields

Every field Tileception draws itself must edit the same way, so users can rely
on their habits everywhere: the launcher, Doctor's message field and its model
filter, the rubber duck's question, and any new field. Keep its text in
`text_input::TextInput` (or `text_input::SecretField` for a secret) and draw
it with `text::field` (caret, selection and scrolling).

Give the field its keys through its `key` method and do what the returned
`text_input::Key` says: pass `clipboard` to `Tileception::field_clipboard`,
and use `changed` to refresh what depends on the text. A paste arrives through
the field's `paste`, which makes it one line for a single-line field. Never
match an editing key (arrows, Home, End, Backspace, Delete, Insert, Ctrl+A, C,
X, V, Z, Y, U, K or W, typed characters) in a field's own handler, and never copy another field's
handler: what a key means is decided once, in `Buffer::edit` in
`text_input.rs`, and its tests list every key. A key that should work in
fields is added there, with a test, so that every field gets it.

A field handles only what is its own: Enter, Escape, Tab, and the keys of a
list attached to it, such as a menu's values, which takes Up, Down, Page Up
and Page Down. Handle those first and pass every other key to the field.
Variants are settings of the same types, not separate code: `multiline`,
`code` and `read_only` on `TextInput`, its `hidden` flag while a password is
masked, and `SecretField::appending` for a row of dots without a caret.

The pointer is as uniform as the keys. A field's text is a `ui::PointerTarget`
with the text cursor, and every field takes:

- a press, which places the caret, selects the word on a double click and
  the line (or everything) on a triple click: `TextInput::click` for a single
  line, or `press` with the byte offset where the field lays out its own rows
  (`SecretField::press` for a mask). Pass `extend` for a press with Shift;
- a drag on from the press, with `extend`, which selects;
- the release, where `Tileception::offer_primary` gets the field's
  `selected_text`, so a middle click pastes it elsewhere;
- a middle click, through `PointerAction::middle_click` (in Settings,
  `settings_middle_click`), which places the caret and calls
  `Tileception::paste_primary`.

A press must reach the field once: a second call for the same press counts as
a double click. A press in a field that is being edited must keep its
`TextInput`, which holds what Ctrl+Z undoes, instead of starting the edit
again. Use `move_to` only for keys the field handles itself, such as moving
between its rows. Try the keys and the pointer in a headless instance.
