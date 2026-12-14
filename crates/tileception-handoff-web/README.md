# tileception-handoff-web

The browser client for handoff: the page served at `web.tileception.space`.
A tablet or another computer opens it, pairs with a machine once by a code the
machine shows, and then takes windows like another machine. The design
decisions are in [Architecture](../../docs/architecture.md#browsers-as-handoff-clients);
the research behind them in `poc/handoff-web/`.

- `src/lib.rs`: the handoff protocol from `tileception-handoff` (SPAKE2, Noise,
  postcard) compiled to wasm, with the picture assembly. It exports a
  `Connection` that takes the bytes of the stream and returns events.
- `public/client.js`: the connection over WebTransport, saved machines, the
  windows on the desk, H.264 through WebCodecs, pointer, touch, keys and the
  clipboard. `keys.js` maps keys to the machine's key codes.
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

and open `http://localhost:8771` in a Chromium browser. Try it against a
headless Tileception with `[handoff] web = true` as described in
[Development](../../docs/development.md), and target that instance with
`TILECEPTION_SOCKET` when placing the browser (`tileception msg handoff edge
<id> <machine> right`).

## Deploy

The root `docker-compose.yml` builds the page from the checkout and serves
it with Caddy behind the caddy-docker-proxy (`gateway` network):

```sh
git pull
docker compose up -d   # or edwh setup up
```

It serves the page at `web.` before `HOSTINGDOMAIN` from `.env`
(`tileception.space` without it), so `HOSTINGDOMAIN=tileception.dev.su6.nl`
tries a change at `web.tileception.dev.su6.nl` first.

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
const client = new Client();     // loads the wasm, reads saved machines
await client.ready;              // rejects with Error(text) without WebTransport/WebCodecs
client.attach(deskElement);      // where shared windows are drawn

client.machines();               // [{ id, name, address, lastUsed }], newest first
client.connect(address);         // a saved machine uses its key; another pairs
client.enterCode(code);          // while state is "code"
client.disconnect();
client.forget(id);               // returns the record, for undo
client.restore(record);
client.pasteText(text);          // offers text as the machine's clipboard
client.setOption(name, value);   // "decoder": auto|hardware|software; "touch": trackpad|direct
client.showKeyboard();           // shows or hides an on-screen keyboard; true when shown
client.setMirror(on);            // asks to mirror the machine's screen (true) or extend it
client.state; client.machine; client.latency;
client.mirroring;                // true while the page shows the machine's whole screen
client.canMirror;                // the machine can be mirrored
```

Events are `CustomEvent`s with their data in `detail`:

- `state`: `{ state, machine, error }`. `state` is `idle`, `connecting`,
  `code` (ask for the machine's code), `pairing`, `connected` (waiting for
  the machine's user to place this device), `linked` (also while mirroring)
  or `error` (`error` is a sentence to show).
- `latency`: `{ ms }` every few seconds while connected.
- `windows`: `{ count }` when shared windows come or go.
- `toast`: `{ text }`, something to tell the user briefly.
