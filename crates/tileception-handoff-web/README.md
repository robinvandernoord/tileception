# tileception-handoff-web

The browser client for handoff: the page served at `web.tileception.space`.
A phone, tablet or another computer opens it, pairs once with a code the
machine shows, and can then show the machine's windows or its whole screen.
See [Architecture](../../docs/architecture.md#browsers-as-handoff-clients) for
how browser handoff works.

- `src/lib.rs`: the handoff protocol from `tileception-handoff` (SPAKE2, Noise,
  postcard) compiled to wasm, with the picture assembly. It exports a
  `Connection` that takes the bytes of the stream and returns events.
- `public/client.js`: the connection over WebTransport, saved machines, the
  windows on the desk, H.264 through WebCodecs, pointer, touch, keys and the
  clipboard. `keys.js` maps keys to the machine's key codes. `report.js` keeps
  the journal of the connection for the report in the page's settings.
  `liveness.js` decides when the connection no longer works both ways and
  the page connects again; `tests/liveness.test.mjs` runs it with Node
  (`node --test crates/tileception-handoff-web/tests/*.test.mjs`, part of
  `make test`).
- `public/index.html`, `style.css`, `ui.js`: the page itself (home screen,
  pairing, settings panel). `desk.css` styles the shared windows.
- `public/manifest.webmanifest`, `sw.js`, `icons/`: the page as an
  installable app. The service worker fetches every file fresh and keeps
  the last copy, so an installed page opens when the site cannot be
  reached; the machines are on the local network and need no internet.

The page is static files. It needs a secure context, so it is served over
HTTPS (or from `localhost` while developing).

## Build

```sh
rustup target add wasm32-unknown-unknown
cargo binstall wasm-bindgen-cli@0.2.100   # the version must match Cargo.lock
make web
```

`make web` writes the wasm and its glue to `public/pkg`. Serve `public/`:

```sh
python3 -m http.server -d crates/tileception-handoff-web/public 8771 --bind 127.0.0.1
```

Open `http://localhost:8771` in a Chromium-based browser (Chrome, Edge or
Vivaldi, for example).

## Try it headless

From the repository root, create a separate config and state directory for
the test instance:

```sh
test_dir=$(mktemp -d)
mkdir -p "$test_dir/config/tileception" "$test_dir/state"
cat > "$test_dir/config/tileception/config.toml" <<'EOF'
[handoff]
enabled = true
passphrase = "headless handoff test"
port = 24870
discovery = false
web = true
EOF
XDG_CONFIG_HOME="$test_dir/config" XDG_STATE_HOME="$test_dir/state" \
  dbus-run-session -- sh -c 'export TILECEPTION_NOTIFICATION_BUS="$DBUS_SESSION_BUS_ADDRESS"
    exec cargo plane run -p tileception -- --headless'
```

In the page, connect to `127.0.0.1:24870`. Copy the socket path printed by
the headless instance. In another terminal, run `cargo plane build -p tileception`
from the repository root to build the CLI. For each `tileception
msg` command, set `TILECEPTION_SOCKET` to the test socket. Take a screenshot
to read the pairing code.

```sh
TILECEPTION_SOCKET=/path/to/test.sock ./target/debug/tileception msg screenshot /tmp/handoff-code.png
```

Enter the code in the browser. List paired browsers using the same socket.
Replace `BROWSER_ID` with the ID from the list to place the browser at the
right edge of the local `headless` output.

```sh
TILECEPTION_SOCKET=/path/to/test.sock ./target/debug/tileception msg handoff browsers
TILECEPTION_SOCKET=/path/to/test.sock ./target/debug/tileception msg handoff edge BROWSER_ID headless right
```

### Headless Chromium

If you don't have a screen or touchscreen, run the page in headless Chromium.
Use `scripts/drive.mjs` to pair, simulate touch and take screenshots from
the command line. The script uses the DevTools Protocol with touch emulation.
It requires Node 22 or newer and no packages.

Follow the [Build](#build) instructions to build and serve the page, then
start the headless Tileception instance as shown above. Start Chromium with
`--no-sandbox` if you're running it in a container. You can ignore D-Bus
errors in Chromium's output.

```sh
chromium --headless=new --disable-gpu --window-size=800,1000 \
  --remote-debugging-port=9222 --user-data-dir="$test_dir/chromium" about:blank &
```

Open the page and connect to the instance:

```sh
drive="node crates/tileception-handoff-web/scripts/drive.mjs"
$drive '[["nav", "http://localhost:8771"],
  ["eval", "document.getElementById(\"address\").value = \"127.0.0.1:24870\"; document.getElementById(\"add\").requestSubmit(); 1"],
  ["sleep", 4000]]'
```

Use the screenshot command above to read the instance's pairing code.
Replace `123456` with that code.

```sh
$drive '[["eval", "const code = document.getElementById(\"code\"); code.value = \"123456\"; code.dispatchEvent(new Event(\"input\", {bubbles: true})); document.getElementById(\"pair\").requestSubmit(); 1"],
  ["sleep", 4000], ["shot", "/tmp/page.png"]]'
```

Use the edge command above to place the browser at an edge. Tileception names
the browser's output `browser-` followed by the first 8 characters of
`BROWSER_ID`. A new instance opens the launcher. Close the launcher with
`tileception msg key Escape`. Start or focus a window in the instance and
move it to the browser's output with
`tileception msg move-output browser-XXXXXXXX`.

Drag two fingers down the page by 200 pixels in 12 steps, 16 ms apart, then
save a screenshot of the page.

```sh
$drive '[["touch", [[300, 300], [500, 300]], [[300, 500], [500, 500]], 12, 16],
  ["sleep", 1200], ["shot", "/tmp/pan.png"]]'
```

Use CSS pixels for page coordinates. Pass `[[x, y]]` for one finger. To pinch,
move two fingers apart or together. Start the app in the window with
`WAYLAND_DEBUG=1` to see which events it receives.

## Deploy

The root `docker-compose.yml` builds the page from the checkout and serves
it with Caddy behind the caddy-docker-proxy (`gateway` network):

```sh
git pull
docker compose up -d   # or edwh setup up
```

It serves the page at `web.<HOSTINGDOMAIN>` (`web.tileception.space` by
default), so setting `HOSTINGDOMAIN=tileception.dev.su6.nl` in `.env` serves a
test copy at `web.tileception.dev.su6.nl`.

The image's build stage does what `make web` does, with plain Cargo like
the Debian packaging, and downloads the `wasm-bindgen` release binary
checked against its hash (update the version and hashes in the `Dockerfile`
together with `Cargo.lock`). `pull_policy: build` builds on every `up`;
when the Rust sources are unchanged Docker's cache skips the wasm build, so
a change to the page alone takes seconds. A fresh build takes about half a
minute on one core and 130 MB of build files; the build image is about
1.7 GB, which `docker builder prune` frees. The served image is about 90 MB.

## How the page uses client.js

`ui.js` imports `Client` and never touches the protocol.

```js
import { Client, browserName } from "./client.js";
const client = new Client(); // loads the wasm, reads saved machines
await client.ready; // rejects with Error(text) without WebTransport/WebCodecs
client.attach(deskElement); // where shared windows are drawn

client.machines(); // [{ id, name, address, lastUsed }], newest first
client.connect(address); // a saved machine uses its key; another pairs
client.enterCode(code); // while state is "code"
client.disconnect();
client.forget(id); // returns the record, for undo
client.restore(record);
client.pasteText(text); // offers text as the machine's clipboard
client.setOption(name, value); // "decoder": auto|hardware|software; "touch": trackpad|direct
client.showKeyboard(); // shows or hides an on-screen keyboard; true when shown
client.setMirror(on); // asks to mirror the machine's screen (true) or extend it
client.state;
client.machine;
client.latency;
client.mirroring; // true while the page shows the machine's whole screen
client.canMirror; // the machine can be mirrored
client.extra; // true while the page is a screen of the machine
client.locked; // true while the machine is locked
client.stripKey(code); // a key of the row below the screen; modifiers hold for the next key
client.rightClick(); // the next tap is a right click
client.report(); // the connection report, as text
```

Events are `CustomEvent`s with their data in `detail`:

- `state`: `{ state, machine, error }`. `state` is `idle`, `connecting`,
  `code` (ask for the machine's code), `pairing`, `connected` (waiting for
  the machine's user to place this device), `linked` (also while mirroring)
  or `error` (`error` is a sentence to show).
- `latency`: `{ ms }` every few seconds while connected.
- `windows`: `{ count }` when shared windows come or go.
- `strip`: `{ keys }`, which keys of the row are held, each with how (`once` for the next key or tap only).
- `toast`: `{ text }`, something to tell the user briefly.
