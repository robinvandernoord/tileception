// The browser handoff client: the connection to a Tileception machine and
// the windows it shares, behind the small API that ui.js uses (see
// README.md). The protocol itself (handshake, messages, pictures) runs in
// wasm, built from Tileception's own code; this file owns the stream, the
// screen and input.

import init, {
  Connection,
  certificateHashes,
  cleanCode,
  protocolVersion,
} from "./pkg/tileception_handoff_web.js";
import { codeOf, typable, typed } from "./keys.js";
import { ago, journal } from "./report.js";

const PORT = 24850;
const PATH = "/handoff";
const STORE = "tileception-handoff-machines";
const OPTIONS = "tileception-handoff-options";
export const SENDING_OFF =
  "Sending copied items is off. Turn it on in Settings > Clipboard.";
const OPENING_MS = 8000;
const PING_MS = 2000;
// A lost connection is tried again this often, at most this far apart (ms).
const RETRIES = 12;
const RETRY_MS = 3000;
// How long a lost connection stays unmentioned, and how long after it is
// back the windows may take to come back, in milliseconds.
const QUIET_MS = 1500;
const RESUME_MS = 4000;
// A connection that held this long was a good one: tries count anew (ms).
const HELD_MS = 10000;
// The machine sends something at least every 2 seconds. One that sent
// nothing for this long is gone, whatever the browser still thinks of the
// connection: it can take half a minute to notice (ms).
const SILENT_MS = 6000;
const WATCH_MS = 1000;
// A page that did not run for this long was asleep, and heard nothing
// because of that (ms).
const ASLEEP_MS = 3000;
// The page drew this recently, so a new picture will show as well (ms).
const PAINTED_MS = 400;
// So many video frames, the first waiting this long (ms), and none of them
// shown: the decoder hangs. A few are normal, as decoders hold some back.
const HUNG_FRAMES = 12;
const HUNG_MS = 1500;
// Linux input button codes.
const BUTTONS = [0x110, 0x112, 0x111, 0x113, 0x114];
// What this browser can do beyond the protocol's basics: H.264, and
// showing the machine's whole screen, being one of its screens, and showing
// one window that stays in use there.
const VIDEO = 1;
const MIRROR = 2;
const EXTRA = 4;
const WINDOW = 8;
// The window that is the machine's whole screen (tileception_handoff::MIRROR).
export const SCREEN = Number.MAX_SAFE_INTEGER;
// How far a mirrored screen zooms in.
const MOST_ZOOM = 6;
// A mirrored window hidden on the machine says so once its last picture is
// this old (ms).
const STALE_MS = 2000;
// Parts of a picture sent later, for sharpness, are numbered from here
// (FIRST_PIECE in stream.rs), and answered apart from the pictures.
const PIECES = 2 ** 52;
const TEXT_TYPES = [
  "text/plain;charset=utf-8",
  "text/plain",
  "UTF8_STRING",
  "TEXT",
  "STRING",
];
const LARGEST_PASTE = 4 * 1024 * 1024;
// Touch: how far a finger may move and still tap, in pixels; how long to
// hold before a drag presses, and between taps for a trackpad drag, in
// milliseconds; how much faster a trackpad finger moves the pointer.
const TAP_SLOP = 12;
const HOLD = 450;
const DOUBLE_TAP = 300;
const TRACKPAD_SPEED = 1.5;
// Room kept between the place being typed into and the keyboard, in pixels.
const KEYBOARD_MARGIN = 72;
// What an on-screen keyboard covers at the least, in pixels: less is a
// browser's own toolbar.
const KEYBOARD_LEAST = 100;
// How long a keyboard's size has to hold before the windows follow it, and
// how long it has to be gone before its field lets go, in milliseconds.
const KEYBOARD_SETTLE = 60;
const KEYBOARD_GONE = 300;
// Windows with less height than this above the keyboard also get the room
// of their bar and of the page's buttons.
const LEAST_HEIGHT = 200;
// Around the windows, between them (where dragging resizes them), the
// height of a window's bar alone, and the least a window is resized to.
const GAP = 8;
const BETWEEN = 14;
const FOLDED = 30;
const LEAST_SHARE = 96;
// Sizes go to the machine at most this often while they are dragged (ms).
const SIZES_MS = 100;
const ALT = 56;
// How much an on-screen keyboard's field keeps before it starts afresh.
const TYPED_KEPT = 200;
// When three or more fingers on a machine's screen make a gesture there, as
// its own touchscreen decides (touch.rs): how far they close or spread for a
// pinch, and how far they travel, in CSS pixels, for a swipe.
const MANY_PINCH_IN = 0.7;
const MANY_PINCH_OUT = 1.4;
const MANY_SWIPE = 80;
// Modifiers that the key strip holds for what comes next.
const MODIFIERS = ["MetaLeft", "ControlLeft", "AltLeft", "ShiftLeft"];
const BACKSPACE = codeOf("Backspace");
const ARROW_LEFT = codeOf("ArrowLeft");
const ARROW_RIGHT = codeOf("ArrowRight");
// How long a paste key waits for the browser's paste, in milliseconds.
const PASTE_WAIT = 300;

// Ctrl+V, Ctrl+Shift+V (terminals) and Shift+Insert paste.
function isPasteKey(event) {
  return (
    (event.ctrlKey && event.code === "KeyV") ||
    (event.shiftKey && !event.ctrlKey && event.code === "Insert")
  );
}

// How far a wheel event scrolls, in pixels; a line counts as 15.
function wheelStep(delta, lines) {
  if (!delta) {
    return null;
  } else if (lines) {
    return delta * 15;
  } else {
    return delta;
  }
}

// A wheel's notches in v120, where one notch is 120. A finger on a
// touchpad has none.
function wheelNotches(delta, lines, finger) {
  if (!delta || finger) {
    return null;
  } else if (lines) {
    return delta * 120;
  } else {
    return (delta / 100) * 120;
  }
}

// The number of characters in a text, counting each emoji once.
function characters(text) {
  return Array.from(text).length;
}

// Where something of `size` lies in `room`: centred when it fits, and
// otherwise as near `wanted` as keeps the room filled.
function placeAlong(wanted, size, room) {
  if (size <= room) {
    return (room - size) / 2;
  } else {
    return Math.min(0, Math.max(room - size, wanted));
  }
}

// How far a window of `size` may slide in `room`: no further than shows
// its far edge.
function slideAlong(wanted, size, room) {
  return Math.min(0, Math.max(Math.min(0, room - size), wanted));
}

// The pixel of a picture with `pixels` pixels, drawn `length` long from
// `start`, at `offset`.
function pixelAt(offset, start, length, pixels) {
  const pixel = ((offset - start) / length) * pixels;
  return Math.min(pixels - 1, Math.max(0, pixel));
}

// What a browser is called on the machine: its brand and system.
export function browserName() {
  const data = navigator.userAgentData;
  const brands = (data?.brands ?? [])
    .map((entry) => entry.brand)
    .filter((brand) => !/Not.?A.?Brand|Chromium/i.test(brand));
  const agent = navigator.userAgent;

  let brand = brands[0];
  if (!brand) {
    if (/Firefox\//.test(agent)) {
      brand = "Firefox";
    } else if (/Chrome\//.test(agent)) {
      brand = "Chrome";
    } else {
      brand = "A browser";
    }
  }

  let platform = data?.platform;
  if (!platform) {
    if (/Android/.test(agent)) {
      platform = "Android";
    } else if (/Linux/.test(agent)) {
      platform = "Linux";
    }
  }

  return platform ? `${brand} on ${platform}` : brand;
}

function toBase64(bytes) {
  return btoa(String.fromCharCode(...bytes));
}

function fromBase64(text) {
  return Uint8Array.from(atob(text), (letter) => letter.charCodeAt(0));
}

// "host", "host:port", "[v6]:port" or a bare IPv6 address, as a URL's host
// and port.
function hostPort(address) {
  const text = address
    .trim()
    .replace(/^https?:\/\//, "")
    .replace(/\/.*$/, "");
  const bracketed = text.match(/^\[([^\]]+)\](?::(\d+))?$/);
  if (bracketed) {
    return { host: `[${bracketed[1]}]`, port: Number(bracketed[2] ?? PORT) };
  }
  if ((text.match(/:/g) ?? []).length > 1) {
    return { host: `[${text}]`, port: PORT };
  }
  const [host, port] = text.split(":");
  return { host, port: Number(port ?? PORT) };
}

function sameAddress(first, second) {
  const one = hostPort(first);
  const two = hostPort(second);
  return (
    one.host.toLowerCase() === two.host.toLowerCase() && one.port === two.port
  );
}

export class Client extends EventTarget {
  state = "idle";
  machine = null;
  latency = null;
  // The machine shows its whole screen here, instead of windows dragged
  // to this device's edge.
  mirroring = false;
  // The machine can show its whole screen.
  canMirror = false;
  // This page is a screen of the machine, rather than windows of it shown
  // here one by one, as with a machine that has an older Tileception.
  extra = false;
  // The machine is locked, so its screen is dark here too.
  locked = false;
  // The machine shares its screen or edge with this page, so it is linked
  // also without a mirrored window.
  #session = false;

  #link = null;
  #desk = null;
  #options = {
    decoder: "auto",
    touch: "direct",
    clipboardOut: true,
    clipboardIn: false,
  };
  #reconnects = 0;
  // The timer of the next try, for the machine whose connection was lost.
  #retry = null;
  // The connection was lost and is being made again: the windows stay on
  // the page meanwhile, and the page is told nothing.
  #resuming = false;
  #resumeTimer = null;

  constructor() {
    super();
    try {
      Object.assign(
        this.#options,
        JSON.parse(localStorage.getItem(OPTIONS) ?? "{}"),
      );
    } catch {}
    this.ready = this.#load();
    document.addEventListener("visibilitychange", () => this.#visible());
    setInterval(() => this.#watch(), WATCH_MS);
    // A page that closes says so, or the machine keeps its screen a while.
    window.addEventListener("pagehide", (event) => {
      if (!event.persisted) {
        this.#link?.transport.close();
      }
    });
  }

  // The machine makes this page one of its screens.
  #makesScreens = false;
  #watched = performance.now();

  // Looks every second whether the machine still says anything.
  #watch() {
    const now = performance.now();
    const slept = now - this.#watched;
    this.#watched = now;
    const link = this.#link;
    if (slept > ASLEEP_MS) {
      journal.note(`the page did not run for ${(slept / 1000).toFixed(1)} s`);
      // What came meanwhile is still to be read.
      if (link) {
        link.heard = now;
      }
      return;
    }
    if (!link?.since) {
      return;
    }
    this.#desk?.checkVideo();
    if (now - link.heard > SILENT_MS) {
      this.#ended(
        link,
        `nothing came from the machine for ${((now - link.heard) / 1000).toFixed(1)} s`,
      );
    }
  }

  // How the connection does and what happened to it, as text to copy.
  report() {
    const link = this.#link;
    const stats = link?.stats;
    return journal.text([
      ["Protocol", protocolVersion()],
      [
        "State",
        `${this.state}${this.#resuming ? ", connecting again" : ""}${this.extra ? ", a screen of the machine" : ""}${this.mirroring ? ", mirroring" : ""}${this.locked ? ", locked" : ""}`,
      ],
      ["Connected", link?.since ? ago(link.since) : "no"],
      ["Last heard", ago(link?.heard)],
      [
        "Received",
        link ? `${link.bytes} bytes in ${link.chunks} pieces` : "nothing",
      ],
      [
        "Network",
        stats
          ? `round trip ${stats.smoothedRtt} ms, ${stats.packetsLost ?? "unknown"} packets lost of ${stats.packetsSent ?? "unknown"} sent`
          : "not measured",
      ],
      ["Tries", this.#reconnects],
      [
        "Video",
        `${playsVideo() ? "taken" : "not taken"}, hardware ${SUPPORTED["prefer-hardware"]}, software ${SUPPORTED["prefer-software"]}`,
      ],
      ...(this.#desk?.facts() ?? []),
    ]);
  }

  // The page shows one window that stays in use on the machine.
  get viewing() {
    return this.#desk?.viewing ?? false;
  }

  // Linked while anything of the machine shows here or may, and otherwise
  // waiting for its user.
  #settle() {
    this.#state(this.#session || this.#desk?.mirrors ? "linked" : "connected");
  }

  // The machine says it unlocked only to pages that show something of it. Once
  // the last of that went, what it shows next is not locked: it starts no
  // window while it is.
  #forgetLock() {
    if (!this.locked || this.extra || this.mirroring || this.#desk?.mirrors) {
      return;
    }
    this.locked = false;
    journal.note("nothing of the locked machine shows here any more");
    this.#desk?.darken(false);
  }

  // The key strip: `code` is pressed once, or a modifier is held for what
  // comes next.
  stripKey(code) {
    if (this.state === "linked") {
      this.#desk?.stripKey(code);
    }
  }

  // The next tap is a right click.
  rightClick() {
    if (this.state === "linked") {
      this.#desk?.rightClick();
    }
  }

  async #load() {
    const missing = [
      !window.isSecureContext && "a secure connection (HTTPS)",
      !("WebTransport" in window) && "WebTransport",
      !("VideoDecoder" in window) && "WebCodecs",
    ].filter(Boolean);
    if (missing.length) {
      throw new Error(
        `This page needs ${missing.join(", ")}. Use a Chromium-based browser such as Chrome, Edge or Vivaldi. Unfortunately, Firefox and Safari aren't supported.`,
      );
    }
    await init();
    await probeDecoders();
  }

  attach(element) {
    this.#desk = new Desk(element, this);
  }

  // Saved machines, without their keys.
  machines() {
    return this.#saved()
      .sort((first, second) => (second.lastUsed ?? 0) - (first.lastUsed ?? 0))
      .map(({ id, name, address, lastUsed }) => ({
        id,
        name,
        address,
        lastUsed,
      }));
  }

  forget(id) {
    const saved = this.#saved();
    const record = saved.find((machine) => machine.id === id) ?? null;
    this.#save(saved.filter((machine) => machine.id !== id));
    return record;
  }

  restore(record) {
    if (!record) {
      return;
    }
    this.#save([
      ...this.#saved().filter((machine) => machine.id !== record.id),
      record,
    ]);
  }

  #saved() {
    try {
      const list = JSON.parse(localStorage.getItem(STORE) ?? "[]");
      return Array.isArray(list) ? list : [];
    } catch {
      return [];
    }
  }

  #save(list) {
    try {
      localStorage.setItem(STORE, JSON.stringify(list));
    } catch {}
  }

  setOption(name, value) {
    this.#options[name] = value;
    try {
      localStorage.setItem(OPTIONS, JSON.stringify(this.#options));
    } catch {}
    this.#desk?.optionChanged(name);
  }

  option(name) {
    return this.#options[name];
  }

  #state(state, error = null) {
    if (state !== this.state || error) {
      journal.note(
        `state ${state}${error ? " with a message" : ""}${this.#resuming ? " (connecting again)" : ""}`,
      );
    }
    this.state = state;
    if (this.#resuming) {
      if (state === "connecting" || state === "connected") {
        return;
      }
      this.#resumed();
    }
    this.dispatchEvent(
      new CustomEvent("state", {
        detail: { state, machine: this.machine, error },
      }),
    );
  }

  toast(text) {
    this.dispatchEvent(new CustomEvent("toast", { detail: { text } }));
  }

  connect(address) {
    if (!address?.trim()) {
      return;
    }
    this.#close();
    this.#reconnects = 0;
    const record = this.#saved().find((machine) =>
      sameAddress(machine.address, address),
    );
    this.machine = record
      ? { id: record.id, name: record.name, address: record.address }
      : { id: null, name: address.trim(), address: address.trim() };
    this.#open(address.trim(), record).catch(() => {});
  }

  enterCode(code) {
    if (this.state !== "code" || !this.#link) {
      return;
    }
    const digits = cleanCode(code);
    if (digits.length !== 6) {
      this.#state("code", "The code has 6 digits.");
      return;
    }
    try {
      this.#link.connection.code(digits);
      this.#state("pairing");
      this.#flush();
    } catch (error) {
      this.#fail(error);
    }
  }

  disconnect() {
    journal.note("disconnected by the user");
    this.#reconnects = Infinity;
    this.#close();
    this.machine = null;
    this.#state("idle");
  }

  pasteText(text) {
    if (this.state !== "linked") {
      return;
    }
    this.#desk?.offer(text);
  }

  // Asks the machine to show its whole screen here from now on, or to go
  // back to extending its screen with this device. The machine remembers.
  setMirror(on) {
    if (
      !this.canMirror ||
      (this.state !== "connected" && this.state !== "linked")
    ) {
      return false;
    }
    this.#switching = !on;
    return this.send({ Mirror: { wanted: on } });
  }

  // The machine's user stopped sharing with this browser: it stays
  // connected but shares nothing until they allow it again.
  stopped = false;

  // True while this page is stopping mirror mode, so no toast is shown.
  #switching = false;

  // Shows or hides the on-screen keyboard; true when it shows now.
  showKeyboard() {
    return this.#desk?.showKeyboard() ?? false;
  }

  // Sends one message; false once the connection is gone.
  send(message) {
    const link = this.#link;
    if (!link?.connection.open) {
      return false;
    }
    try {
      link.connection.send(message);
      this.#flush();
      return true;
    } catch {
      return false;
    }
  }

  data(request, bytes) {
    const link = this.#link;
    if (!link?.connection.open) {
      return;
    }
    link.connection.data(request, bytes);
    this.#flush();
  }

  // Connected again for good, or given up.
  #resumed() {
    this.#resuming = false;
    clearTimeout(this.#resumeTimer);
    this.#desk?.interrupted(false);
  }

  // The connection was lost: makes it again, keeping the windows on the
  // page. False when it was tried often enough.
  #resume() {
    if (performance.now() - (this.#link?.since ?? Infinity) > HELD_MS) {
      this.#reconnects = 0;
    }
    if (this.#reconnects >= RETRIES || !this.machine?.id) {
      return false;
    }
    if (!this.#resuming) {
      this.#resuming = true;
      this.#resumeTimer = setTimeout(() => {
        this.#desk?.interrupted(true);
        this.toast("The connection was lost. Connecting again...");
      }, QUIET_MS);
    }
    this.#close(true);
    this.state = "connecting";
    this.#reconnects++;
    // A hidden page connects once it is looked at again (#visible).
    if (document.visibilityState === "visible") {
      this.#retry = setTimeout(
        () => this.#reopen(),
        Math.min(RETRY_MS, 250 * this.#reconnects),
      );
    }
    return true;
  }

  async #open(address, record) {
    this.#close(this.#resuming);
    this.#state("connecting");
    const { host, port } = hostPort(address);
    const hashes = Array.from(
      certificateHashes(Date.now() / 1000),
      (value) => ({ algorithm: "sha-256", value }),
    );
    let transport;
    try {
      transport = new WebTransport(`https://${host}:${port}${PATH}`, {
        serverCertificateHashes: hashes,
      });
    } catch {
      this.#state(
        "error",
        `${address} is not a valid address. Enter one such as 192.168.1.20 or name.local.`,
      );
      return;
    }
    let connection;
    if (record) {
      let features = MIRROR | EXTRA | WINDOW;
      if (playsVideo()) {
        features |= VIDEO;
      }
      connection = Connection.connect(
        fromBase64(record.client),
        fromBase64(record.secret),
        browserName(),
        features,
      );
    } else {
      connection = Connection.pair(browserName());
    }
    const link = {
      transport,
      connection,
      writer: null,
      record,
      address,
      ping: null,
      since: 0,
      heard: 0,
      bytes: 0,
      chunks: 0,
      stats: null,
    };
    journal.note(
      `connecting${this.#resuming ? ` again, try ${this.#reconnects}` : ""}`,
    );
    this.#link = link;
    const timeout = new Promise((_, reject) =>
      setTimeout(() => reject(new Error("timeout")), OPENING_MS),
    );
    try {
      await Promise.race([transport.ready, timeout]);
      const stream = await transport.createBidirectionalStream();
      link.writer = stream.writable.getWriter();
      this.#flush();
      this.#read(link, stream.readable.getReader());
    } catch (error) {
      if (this.#link !== link) {
        return;
      }
      journal.note(`no connection: ${error?.message ?? error}`);
      if (this.#resuming && this.#resume()) {
        return;
      }
      this.#close();
      const firefox = /Firefox\//.test(navigator.userAgent);
      this.#state(
        "error",
        firefox
          ? "Unfortunately, Firefox and Safari aren't supported. Use a Chromium-based browser such as Chrome, Edge or Vivaldi."
          : `No answer from ${address}. Check the address. On that machine, make sure Tileception is running, Allow browsers is on in Settings > Sharing, and the firewall allows UDP port ${port}. If this browser asked for local network access, allow it.`,
      );
      return;
    }
    transport.closed.then(
      (info) =>
        this.#ended(
          link,
          `the session closed, code ${info?.closeCode ?? "none"} ${info?.reason ?? ""}`,
        ),
      (error) =>
        this.#ended(link, `the session failed: ${error?.message ?? error}`),
    );
  }

  async #read(link, reader) {
    let reason = "the stream ended";
    for (;;) {
      let chunk;
      try {
        chunk = await reader.read();
      } catch (error) {
        reason = `the stream failed: ${error?.message ?? error}`;
        break;
      }
      if (chunk.done || this.#link !== link) {
        break;
      }
      link.heard = performance.now();
      link.bytes += chunk.value.length;
      link.chunks++;
      let events;
      try {
        events = link.connection.receive(chunk.value);
      } catch (error) {
        this.#fail(error);
        return;
      }
      for (const event of events) {
        this.#event(link, event);
      }
      this.#flush();
    }
    this.#ended(link, reason);
  }

  #flush() {
    const link = this.#link;
    if (!link?.writer) {
      return;
    }
    const bytes = link.connection.output();
    if (bytes.length) {
      link.writer.write(bytes).catch((error) => {
        if (!link.unwritable) {
          journal.note(`sending failed: ${error?.message ?? error}`);
        }
        link.unwritable = true;
      });
    }
  }

  #event(link, event) {
    switch (event.kind) {
      case "ready":
        this.#state("code");
        break;
      case "paired": {
        const record = {
          id: event.machine,
          name: event.name,
          address: link.address,
          client: toBase64(event.client),
          secret: toBase64(event.secret),
          lastUsed: Date.now(),
        };
        this.#save([
          ...this.#saved().filter(
            (machine) =>
              machine.id !== record.id &&
              !sameAddress(machine.address, record.address),
          ),
          record,
        ]);
        this.machine = {
          id: record.id,
          name: record.name,
          address: record.address,
        };
        // The machine hangs up after pairing: connect with the new key.
        link.paired = true;
        this.#open(link.address, record).catch(() => {});
        break;
      }
      case "hello":
        if (!event.compatible) {
          this.#close();
          this.#state(
            "error",
            `${event.name} has a different Tileception version (protocol ${event.protocol}; this page uses ${protocolVersion()}). Update Tileception on ${event.name}, or try again once this page is updated after a release.`,
          );
          return;
        }
        link.since = link.heard = performance.now();
        journal.note(`connected, features ${event.features}`);
        this.stopped = this.locked = this.extra = this.#session = false;
        this.#makesScreens = (event.features & EXTRA) !== 0;
        this.machine = {
          id: event.machine,
          name: event.name,
          address: link.address,
        };
        this.canMirror = (event.features & MIRROR) !== 0;
        this.#touch(event.machine, event.name);
        this.#state("connected");
        if (this.#resuming) {
          // Not placed again, as when the machine started anew meanwhile.
          clearTimeout(this.#resumeTimer);
          this.#resumeTimer = setTimeout(() => {
            if (!this.#resuming) {
              return;
            }
            this.#resumed();
            this.#desk?.dismissed();
            this.#state(this.state);
          }, RESUME_MS);
        }
        // A browser has no edges to choose: only the machine's user places it.
        this.#desk?.connected(event.name);
        // Its screen has the right size from the start.
        if (this.#makesScreens) {
          this.#desk?.tellScreen();
        }
        this.send("Arranged");
        link.ping = setInterval(() => this.#ping(link), PING_MS);
        break;
      case "message":
        this.#message(event.message);
        break;
      default:
        this.#desk?.event(event);
    }
  }

  #touch(id, name) {
    const saved = this.#saved();
    const record = saved.find((machine) => machine.id === id);
    if (record) {
      record.lastUsed = Date.now();
      record.name = name;
      this.#save(saved);
    }
  }

  #ping(link) {
    if (this.#link !== link) {
      return;
    }
    try {
      link.connection.ping();
      this.#flush();
    } catch {}
    // The round trip, as QUIC measures it.
    link.transport
      .getStats?.()
      .then((stats) => {
        link.stats = stats;
        const ms = stats?.smoothedRtt;
        if (this.#link !== link || typeof ms !== "number") {
          return;
        }
        this.latency = Math.round(ms * 10) / 10;
        this.dispatchEvent(
          new CustomEvent("latency", { detail: { ms: this.latency } }),
        );
      })
      .catch(() => {});
  }

  #message(message) {
    const name =
      typeof message === "string" ? message : Object.keys(message)[0];
    const body = typeof message === "string" ? {} : message[name];
    // Allowed again, and waiting to be placed.
    if (name === "Arranged") {
      this.stopped = false;
      if (this.#resuming) {
        return;
      }
      this.#settle();
      return;
    }
    if (name === "Placed") {
      this.stopped = false;
      this.#session = true;
      this.extra = this.#makesScreens;
      journal.note(
        `placed at the ${body.side} side${this.extra ? ", as a screen" : ""}`,
      );
      this.#state("linked");
      this.#desk?.placed(body.side);
      return;
    }
    if (name === "Dismissed") {
      journal.note("the machine stopped sharing");
      this.stopped = true;
      this.mirroring = this.extra = this.#session = false;
      this.#desk?.dismissed();
      this.#forgetLock();
      if (this.#resuming) {
        this.#resumed();
      }
      this.#settle();
      return;
    }
    // One window, which stays in use there. It needs no session.
    if (name === "WindowMirrored") {
      this.#desk?.message(name, body);
      if (this.state !== "linked") {
        journal.note("the machine shows a window here");
        this.#settle();
      }
      return;
    }
    if (name === "WindowGone" && this.#desk?.isMirrored(body.window)) {
      const { title, asked } = this.#desk.unmirrored(body.window);
      journal.note("a mirrored window went");
      this.#forgetLock();
      if (!asked) {
        this.toast(
          `${this.machine?.name ?? "The machine"} no longer shows ${title} here.`,
        );
      }
      if (this.state === "linked") {
        this.#settle();
      }
      return;
    }
    // The whole screen: shown here as long as it comes, used as if placed.
    if (name === "WindowShown" && body.window === SCREEN) {
      journal.note(
        `the machine shows its screen, ${body.width}x${body.height}`,
      );
      this.mirroring = !this.extra;
      this.stopped = false;
      this.#session = true;
      this.#desk?.message(name, { ...body, extra: this.extra });
      this.#state("linked");
      return;
    }
    if (name === "WindowGone" && body.window === SCREEN) {
      const mirrored = this.mirroring;
      journal.note("the machine's screen went");
      this.mirroring = this.extra = this.#session = false;
      this.#desk?.message(name, body);
      this.#forgetLock();
      if (mirrored && !this.#switching) {
        this.toast(
          `${this.machine?.name ?? "The machine"} stopped showing its screen here.`,
        );
      }
      this.#switching = false;
      if (this.state === "linked") {
        this.#settle();
      }
      return;
    }
    // A screen of the machine goes dark with its others, and its windows too.
    if (
      (name === "Paused" || name === "Resumed") &&
      (this.extra || this.mirroring || this.#desk?.mirrors)
    ) {
      this.locked = name === "Paused";
      journal.note(`the machine ${this.locked ? "locked" : "unlocked"}`);
      this.#desk?.darken(this.locked);
      this.#state(this.state);
      return;
    }
    this.#desk?.message(name, body);
  }

  #fail(error) {
    const link = this.#link;
    const reason = String(error?.message ?? error);
    journal.note(`failed: ${reason}`);
    this.#close();
    const name = this.machine?.name ?? "The machine";
    if (
      reason === "wrong code" ||
      (link && !link.record && this.state === "pairing")
    ) {
      this.#state(
        "error",
        "That code did not match. Connect again for a new code.",
      );
    } else if (reason === "refused" && link?.record) {
      this.#state(
        "error",
        `${name} no longer recognises this browser. Forget ${name} in Settings > Machines here, then connect again to pair.`,
      );
    } else {
      this.#state("error", `${name}: ${reason}.`);
    }
  }

  // The stream or session ended.
  #ended(link, reason) {
    if (this.#link !== link || link.paired) {
      return;
    }
    journal.note(
      `connection lost: ${reason}; heard ${ago(link.heard)}, held ${link.since ? ((performance.now() - link.since) / 1000).toFixed(0) : 0} s, ${this.#desk?.summary() ?? ""}`,
    );
    const was = this.state;
    // One that lets go of every try may have forgotten this browser.
    if (this.#resuming && was === "connecting") {
      this.#reconnects += 3;
    }
    if (
      (this.#resuming || was === "linked" || was === "connected") &&
      this.#resume()
    ) {
      return;
    }
    this.#close();
    if (was === "pairing" || was === "code") {
      this.#state(
        "error",
        was === "pairing"
          ? "That code did not match. Connect again for a new code."
          : `${this.machine?.name ?? "The machine"} stopped waiting for the code. Connect again for a new one.`,
      );
      return;
    }
    if (was === "connecting" && link.record) {
      this.#state(
        "error",
        `${this.machine?.name ?? "The machine"} no longer recognises this browser or no longer allows browsers. Check Allow browsers in Settings > Sharing on that computer, then reconnect. If this message returns, choose Forget next to the computer in the browser's Settings > Machines. Reconnect for a new code.`,
      );
      return;
    }
    this.#state(
      "error",
      `The connection to ${this.machine?.name ?? "the machine"} was lost.`,
    );
  }

  // No decoder here plays the machine's video after all: connects again
  // without offering to take it, so every picture comes as tiles.
  videoFailed() {
    journal.note("no decoder plays the video: connecting again without it");
    this.toast(
      "This browser cannot play the video your machine sends. Reconnecting without it: films may be less smooth.",
    );
    this.#reopen();
  }

  #reopen() {
    const record = this.#saved().find(
      (machine) => machine.id === this.machine?.id,
    );
    if (record) {
      this.#open(record.address, record).catch(() => {});
    }
  }

  // After the tab was hidden, its connection may have been dropped.
  #visible() {
    if (document.visibilityState !== "visible") {
      return;
    }
    if (this.#resuming && !this.#link) {
      this.#reconnects = 0;
      clearTimeout(this.#retry);
      this.#reopen();
      return;
    }
    if (
      this.state === "error" &&
      this.machine?.id &&
      this.#reconnects !== Infinity
    ) {
      this.#reconnects = 0;
      this.#reopen();
    }
  }

  // `keep` leaves the windows on the page, for a connection made again.
  #close(keep = false) {
    // Anything that opens or closes a connection takes the place of a retry.
    clearTimeout(this.#retry);
    this.#retry = null;
    if (!keep && this.#resuming) {
      this.#resumed();
      this.#desk?.disconnected();
    }
    const link = this.#link;
    this.#link = null;
    if (!link) {
      return;
    }
    clearInterval(link.ping);
    this.#desk?.disconnected(keep);
    try {
      link.writer?.close().catch(() => {});
    } catch {}
    try {
      link.transport.close();
    } catch {}
    try {
      link.connection.free();
    } catch {}
    this.latency = null;
    this.mirroring = false;
    this.#session = false;
    this.locked = false;
    if (!keep) {
      this.extra = false;
    }
  }

  pixels(window, area) {
    return this.#link?.connection.pixels(
      window,
      area.left,
      area.top,
      area.width,
      area.height,
    );
  }
}

// The screen of this device as the machine sees it: shared windows side by
// side, the machine's pointer while it is here, and input to the windows.
class Desk {
  #element;
  #client;
  #windows = new Map();
  #order = [];
  // The machine's windows that stay in use there, in #windows too but not in
  // #order, and which of them the page shows. None: it shows its other
  // view, the machine's screen or the windows in #order.
  #mirrored = [];
  #view = null;
  // The bar to switch between those, and to stop one.
  #views;
  // The last pictures of a view out of sight, answered once it is shown.
  #unseen = new Map();
  // The edge of this page where the machine is, and the machine's pointer.
  #edge = null;
  #pointer = null;
  #here = false;
  #hovered = null;
  #pressed = null;
  #focused = null;
  #selection = { version: 0, text: "" };
  #fetches = new Map();
  #requests = 0;
  #keyboard;
  #resize;
  // Each window's part of the page next to the others', and whether only
  // the focused one is shown, with the others as bars.
  #shares = new Map();
  #single = false;
  #dividers = [];
  // A bar or divider being dragged.
  #grab = null;
  // The machine's pointer pressed a button of a bar, and its Alt is down.
  #hostPress = null;
  #hostAlt = false;
  #told = "";
  #sizing = 0;
  #sized = 0;

  constructor(element, client) {
    this.#element = element;
    this.#client = client;
    element.classList.add("handoff-desk");
    this.#pointer = document.createElement("div");
    this.#pointer.className = "handoff-pointer";
    this.#pointer.hidden = true;
    element.append(this.#pointer);
    this.#views = document.createElement("nav");
    this.#views.className = "handoff-views";
    this.#views.setAttribute("aria-label", "What this page shows");
    this.#views.hidden = true;
    element.append(this.#views);
    this.#keyboard = document.createElement("textarea");
    this.#keyboard.className = "handoff-keyboard";
    this.#keyboard.setAttribute("aria-label", "Type into the focused window");
    // Ask the on-screen keyboard for no suggestions or corrections. Some
    // keyboards offer them anyway; #typedText then follows what they replace.
    this.#keyboard.autocapitalize = "off";
    this.#keyboard.spellcheck = false;
    for (const [name, value] of [
      ["autocomplete", "off"],
      ["autocorrect", "off"],
      ["writingsuggestions", "false"],
    ]) {
      this.#keyboard.setAttribute(name, value);
    }
    element.append(this.#keyboard);
    this.#keyboard.addEventListener("input", () => this.#typedText());
    this.#keyboard.addEventListener(
      "compositionstart",
      () => (this.#composing = true),
    );
    this.#keyboard.addEventListener("compositionend", () => {
      this.#composing = false;
      this.#typedText();
    });
    document.addEventListener("selectionchange", () => this.#typedCaret());
    this.#keyboard.addEventListener("blur", () => {
      if (navigator.virtualKeyboard) {
        navigator.virtualKeyboard.overlaysContent = false;
      }
      this.#keyboardMoved();
    });
    navigator.virtualKeyboard?.addEventListener("geometrychange", () =>
      this.#keyboardMoved(),
    );
    window.visualViewport?.addEventListener("resize", () =>
      this.#keyboardMoved(),
    );
    // A tap beside the windows or on a bar must not close the keyboard.
    element.addEventListener("mousedown", (event) => {
      if (document.activeElement === this.#keyboard) {
        event.preventDefault();
      }
    });
    // Pasting here offers the text to the machine, as Send clipboard does.
    this.#keyboard.addEventListener("paste", (event) => {
      // A paste key's paste is #paste's.
      if (this.#pasting) {
        return;
      }
      event.preventDefault();
      const text = event.clipboardData?.getData("text/plain");
      if (!text || !this.#linked) {
        return;
      }
      if (this.#client.option("clipboardOut")) {
        this.offer(text);
      } else {
        this.#client.toast(SENDING_OFF);
      }
    });
    this.#resize = new ResizeObserver(() => this.#layout());
    this.#resize.observe(element);
    // A paste key lets the browser paste first: what this device copied
    // becomes the machine's clipboard, and then the key reaches the window.
    document.addEventListener("paste", (event) => this.#paste(event), {
      capture: true,
    });
    document.addEventListener("keydown", (event) => this.#key(event, true));
    document.addEventListener("keyup", (event) => this.#key(event, false));
    window.addEventListener("blur", () => this.#releaseKeys());
  }

  get #linked() {
    return this.#client.state === "linked";
  }

  connected() {
    this.#edge = null;
    this.#screenTold = "";
    // A new connection shows a window only once the machine's user asks.
    for (const id of [...this.#mirrored]) {
      this.#gone(id);
    }
    this.darken(false);
  }

  // Sharing stopped; a window that is mirrored here goes on.
  dismissed() {
    this.#edge = null;
    this.#clear(true);
  }

  // --- Windows that stay in use on the machine ---

  get mirrors() {
    return this.#mirrored.length > 0;
  }

  get viewing() {
    return this.#view != null;
  }

  isMirrored(id) {
    return this.#mirrored.includes(id);
  }

  // Shows one of the machine's windows here, or says what changed about it.
  #mirror(body) {
    const known = this.#windows.get(body.window);
    if (known && this.isMirrored(body.window)) {
      known.info(body.title, body.app_id);
      known.hiddenThere = body.hidden;
      this.#drawViews();
      return;
    }
    if (known) {
      this.#gone(body.window);
    }
    const window = new SharedWindow({ ...body, mirrored: true }, this);
    window.hiddenThere = body.hidden;
    window.note(`Hidden on ${this.#client.machine?.name ?? "the machine"}`);
    this.#windows.set(body.window, window);
    this.#mirrored.push(body.window);
    this.#element.append(window.element);
    this.#show(body.window);
  }

  // The machine ended one: what it was called, and whether this page asked.
  unmirrored(id) {
    const { title, stopping: asked } = this.#windows.get(id);
    this.#gone(id);
    return { title, asked };
  }

  // Switches to a mirrored window, or with null to the page's other view.
  #show(view) {
    this.#letGo();
    this.#view = view;
    this.#element.classList.toggle("handoff-viewing", view != null);
    for (const id of this.#mirrored) {
      this.#windows.get(id).element.classList.toggle("shown", id === view);
    }
    let focus = view;
    if (view == null) {
      focus = this.#order.at(-1) ?? null;
    }
    this.#focus(focus);
    this.#drawViews();
    this.#layout();
    this.#count();
    for (const [id, serials] of [...this.#unseen]) {
      if (this.#inSight(id)) {
        this.#unseen.delete(id);
        for (const serial of Object.values(serials)) {
          this.drawn(id, serial);
        }
      }
    }
  }

  // Whether the view of a window is the one the page shows.
  #inSight(id) {
    return this.#view == null ? !this.isMirrored(id) : this.#view === id;
  }

  // Whatever is held down in the view comes up before another is shown.
  #letGo() {
    this.#liftFingers();
    this.#fingers.clear();
    if (this.#gesture) {
      clearTimeout(this.#gesture.hold);
      this.#gesture = null;
    }
    for (const button of [...(this.#pressed?.buttons ?? [])]) {
      this.#buttonAt(null, button, false);
    }
    if (this.#hovered != null) {
      this.#client.send({ WindowLeave: { window: this.#hovered } });
      this.#hovered = null;
    }
    this.#releaseKeys();
    for (const code of [...this.#strip.keys()]) {
      this.#liftStrip(code);
    }
    this.#right = false;
    this.#tellStrip();
    this.#forgetTyped();
  }

  // The bar with a tab for each view and a button that stops the one shown.
  #drawViews() {
    this.#views.hidden = !this.mirrors;
    if (!this.mirrors) {
      this.#views.replaceChildren();
      return;
    }
    const tabs = this.#mirrored.map((id) => [id, this.#windows.get(id).title]);
    if (this.#order.length || this.#edge) {
      tabs.unshift([
        null,
        this.#windows.has(SCREEN) || !this.#order.length ? "Screen" : "Windows",
      ]);
    }
    const list = document.createElement("div");
    list.className = "handoff-view-tabs";
    for (const [id, title] of tabs) {
      const tab = document.createElement("button");
      tab.type = "button";
      tab.className = "handoff-view-tab";
      tab.textContent = tab.title = title;
      tab.setAttribute("aria-pressed", String(this.#view === id));
      tab.addEventListener("click", () => this.#show(id));
      list.append(tab);
    }
    const parts = [list];
    if (this.#view != null) {
      const id = this.#view;
      const stop = document.createElement("button");
      stop.type = "button";
      stop.className = "handoff-view-stop";
      stop.textContent = "Stop";
      stop.title = "Stop showing this window here";
      stop.addEventListener("click", () => {
        this.#windows.get(id).stopping = true;
        this.#client.send({ Unmirror: { window: id } });
      });
      parts.push(stop);
    }
    this.#views.replaceChildren(...parts);
  }

  // The window in sight that is zoomed and moved here: a mirrored one, or
  // the machine's screen while this page is not one of its screens.
  get #zoomable() {
    if (this.#view != null) {
      return this.#windows.get(this.#view);
    }
    const screen = this.#windows.get(SCREEN);
    return screen && !screen.extra ? screen : null;
  }

  // The machine is locked: nothing of its screen stays in sight.
  darken(dark) {
    this.#element.classList.toggle("handoff-dark", dark);
  }

  // --- This page as one of the machine's screens ---

  #screenTold = "";
  // When the page last drew, and pictures to acknowledge at its next draw.
  #painted = 0;
  #unpainted = [];
  #painting = 0;

  // The machine's screen here, when this page is one of its screens and
  // shows it.
  get #extra() {
    if (this.#view != null) {
      return null;
    }
    const screen = this.#windows.get(SCREEN);
    return screen?.extra ? screen : null;
  }

  // Tells the machine how large its screen here is, less an on-screen
  // keyboard: in this device's pixels, and in the page's as `room`.
  tellScreen() {
    // Before the page shows it, about as large as the page.
    const shown = this.#element.offsetParent !== null;
    const { width, height } = shown
      ? this.#size()
      : { width: window.innerWidth, height: window.innerHeight };
    const room = Math.max(1, this.#roomAbove(height) - this.#viewsHeight());
    const logical = { left: 0, top: 0, width, height: room };
    const scale = window.devicePixelRatio || 1;
    const size = {
      width: Math.round(width * scale),
      height: Math.round(logical.height * scale),
      room: logical,
    };
    const told = JSON.stringify(size);
    if (told === this.#screenTold) {
      return;
    }
    if (this.#client.send({ WindowSize: { window: SCREEN, ...size } })) {
      this.#screenTold = told;
      journal.note(`this screen is ${size.width}x${size.height} pixels`);
    }
  }

  // How much of the page the bar with the views takes.
  #viewsHeight() {
    return this.#views.offsetHeight;
  }

  // A picture of the machine's screen or a mirrored window is on the canvas.
  // The machine hears so once the page draws: at once while it does, else at
  // its next draw, which a page that is out of sight or stuck never gets to.
  // One in a view out of sight waits until that is shown.
  drawn(id, serial) {
    if (!this.#inSight(id)) {
      const kind = serial >= PIECES ? "piece" : "picture";
      this.#unseen.set(id, { ...this.#unseen.get(id), [kind]: serial });
      return;
    }
    const ack = () => this.#client.send({ WindowAck: { window: id, serial } });
    if (performance.now() - this.#painted < PAINTED_MS) {
      ack();
    } else {
      this.#unpainted.push(ack);
    }
    this.#painting ||= requestAnimationFrame(() => {
      this.#painting = 0;
      this.#painted = performance.now();
      for (const late of this.#unpainted.splice(0)) {
        late();
      }
    });
  }

  // A decoder that takes frames and shows none starts again.
  checkVideo() {
    for (const window of this.#windows.values()) {
      window.checkVideo();
      window.checkHidden();
    }
  }

  // For the connection report.
  summary() {
    const screen = this.#windows.get(SCREEN);
    return `last drew ${ago(this.#painted)}, ${screen ? screen.summary() : `${this.#windows.size} windows`}`;
  }

  facts() {
    const { width, height } = this.#size();
    return [
      [
        "Shown",
        `${width}x${height}, ${this.#unpainted.length} pictures wait to be drawn, ${this.summary()}`,
      ],
      [
        "Input",
        `${this.#client.option("touch")}, ${this.#contacts.size} fingers down, keyboard ${this.#keyboardTop == null ? "closed" : "open"}`,
      ],
    ];
  }

  // Keys of the strip. A modifier stays down for the next key or tap, after
  // a second press until a third, and shows as such ("once", "held").
  #strip = new Map();
  #right = false;

  stripKey(code) {
    const key = codeOf(code);
    if (key == null || this.#focused == null) {
      return;
    }
    if (!MODIFIERS.includes(code)) {
      this.#tap(key);
      this.#forgetTyped();
      this.#spent();
      return;
    }
    const held = this.#strip.get(code);
    if (!held) {
      this.#strip.set(code, "once");
      this.#keyTo(key, true);
    } else if (held === "once") {
      this.#strip.set(code, "held");
    } else {
      this.#liftStrip(code);
    }
    this.#tellStrip();
  }

  rightClick() {
    this.#right = !this.#right;
    this.#tellStrip();
  }

  #liftStrip(code) {
    this.#strip.delete(code);
    this.#keyTo(codeOf(code), false);
  }

  // What the strip held for one key or tap is used.
  #spent() {
    for (const [code, held] of [...this.#strip]) {
      if (held === "once") {
        this.#liftStrip(code);
      }
    }
    this.#right = false;
    this.#tellStrip();
  }

  #tellStrip() {
    const keys = Object.fromEntries(this.#strip);
    if (this.#right) {
      keys.right = "once";
    }
    this.#client.dispatchEvent(new CustomEvent("strip", { detail: { keys } }));
  }

  // Fingers on this machine's screen are fingers on a touchscreen there. With
  // a modifier of the strip held, or for a right click, one is the mouse.
  #contacts = new Map();
  #moves = 0;
  #mouse = null;

  #touchScreen(event, at) {
    event.preventDefault();
    const { type, pointerId } = event;
    if (type === "pointerdown") {
      // One still known when the first finger lands was lifted unseen.
      if (event.isPrimary) {
        this.#liftFingers();
      }
      event.target.setPointerCapture?.(pointerId);
      if (this.#mouse) {
        return;
      }
      this.#forgetTyped();
      if (!this.#contacts.size && (this.#strip.size || this.#right)) {
        this.#mouse = {
          pointerId,
          button: this.#right ? BUTTONS[2] : BUTTONS[0],
        };
        this.#hover(at);
        this.#buttonAt(at, this.#mouse.button, true);
        return;
      }
      let contact = 0;
      while (
        [...this.#contacts.values()].some((other) => other.contact === contact)
      ) {
        contact++;
      }
      this.#contacts.set(pointerId, { contact, at, moved: false });
      this.#sendTouch(contact, "Down", at);
      return;
    }
    if (this.#mouse) {
      if (this.#mouse.pointerId !== pointerId) {
        return;
      }
      if (type === "pointermove") {
        this.#hover(at);
      } else if (type === "pointerup" || type === "pointercancel") {
        this.#liftFingers();
      }
      return;
    }
    const finger = this.#contacts.get(pointerId);
    if (!finger) {
      return;
    }
    if (type === "pointermove") {
      finger.at = at;
      finger.moved = true;
      this.#moves ||= requestAnimationFrame(() => this.#sendMoves());
    } else if (type === "pointercancel") {
      this.#liftFingers();
    } else if (type === "pointerup") {
      this.#sendMoves();
      this.#contacts.delete(pointerId);
      this.#sendTouch(finger.contact, "Up", at);
    }
  }

  // Moves go once a frame, as a finger reports several.
  #sendMoves() {
    cancelAnimationFrame(this.#moves);
    this.#moves = 0;
    for (const finger of this.#contacts.values()) {
      if (!finger.moved) {
        continue;
      }
      finger.moved = false;
      this.#sendTouch(finger.contact, "Move", finger.at);
    }
  }

  #sendTouch(contact, phase, at) {
    const point = this.#windows.get(SCREEN)?.point(at, true);
    if (point) {
      this.#client.send({
        WindowTouch: {
          window: SCREEN,
          contact,
          phase,
          across: point.across,
          down: point.down,
        },
      });
    }
  }

  // No finger is down any more, whatever was thought.
  #liftFingers() {
    if (this.#mouse) {
      const { button } = this.#mouse;
      this.#mouse = null;
      this.#buttonAt(this.#pointerAt(), button, false);
      this.#spent();
    }
    if (!this.#contacts.size) {
      return;
    }
    this.#contacts.clear();
    this.#sendTouch(0, "Cancel", { x: 0, y: 0 });
  }

  // With `keep` the connection is made again: the windows stay as they are.
  disconnected(keep = false) {
    this.#edge = null;
    if (this.#moving) {
      cancelAnimationFrame(this.#moving.frame);
    }
    this.#moving = null;
    this.#here = false;
    this.#pointer.hidden = true;
    this.#hovered = this.#pressed = this.#hostPress = null;
    this.#hostAlt = false;
    this.#release();
    this.#held.clear();
    // The machine lets go of all of it as the connection goes.
    this.#contacts.clear();
    this.#mouse = null;
    this.#unpainted = [];
    this.#unseen.clear();
    this.#strip.clear();
    this.#right = false;
    this.#tellStrip();
    if (!keep) {
      this.#clear();
    }
  }

  // The windows show that they are waiting for the connection.
  interrupted(waiting) {
    this.#element.classList.toggle("handoff-waiting", waiting);
  }

  // The machine's windows that go on here after a lost connection. Their
  // pictures start over, and the machine is told their sizes again.
  #resumed(windows) {
    const kept = new Set(windows.map((resumed) => resumed.window));
    for (const id of [...this.#order]) {
      if (!kept.has(id)) {
        this.#gone(id);
      }
    }
    for (const resumed of windows) {
      const window = this.#windows.get(resumed.window);
      if (window) {
        window.info(resumed.title, resumed.app_id);
        window.restart();
      } else {
        this.#shown({
          ...resumed,
          width: 0,
          height: 0,
          button: 0,
          float: false,
        });
      }
    }
    if (this.#view == null) {
      const focused = this.#focused;
      this.#focused = null;
      this.#focus(focused ?? this.#order.at(-1) ?? null);
    }
    this.#layout();
  }

  // Takes every window off the page, or with `keep` all but the mirrored.
  #clear(keep = false) {
    if (keep && this.mirrors) {
      for (const id of [...this.#order]) {
        this.#gone(id);
      }
      this.#drawViews();
      return;
    }
    for (const window of this.#windows.values()) {
      window.close();
    }
    this.#windows.clear();
    this.#mirrored = [];
    this.#view = null;
    this.#unseen.clear();
    this.#element.classList.remove("handoff-viewing");
    this.#drawViews();
    this.#order = [];
    this.#shares.clear();
    this.#single = false;
    this.#release();
    this.#divide([]);
    this.#hovered = this.#pressed = this.#focused = null;
    this.#count();
  }

  // The machine placed this device at `side` of its screen: it is at the
  // opposite edge here.
  placed(side) {
    this.#edge =
      { Left: "right", Right: "left", Top: "bottom", Bottom: "top" }[side] ??
      "left";
    this.#told = "";
    this.#tellSize();
    this.#drawViews();
    this.#count();
  }

  optionChanged(name) {
    if (name === "decoder") {
      for (const window of this.#windows.values()) {
        window.restartVideo();
      }
    }
  }

  // This browser has no working decoder left.
  videoFailed() {
    this.#client.videoFailed();
  }

  // A window's video cannot go on: the machine sends a key frame next.
  lost(id, reason) {
    journal.note(`video starts again: ${reason}`);
    this.#client.send({ WindowVideoLost: { window: id } });
  }

  #size() {
    // Not as drawn: the page grows a little as it comes into sight.
    const { offsetWidth, offsetHeight } = this.#element;
    return {
      width: Math.max(1, offsetWidth),
      height: Math.max(1, offsetHeight),
    };
  }

  #tellSize() {
    const { width, height } = this.#size();
    const told = `${width} ${height} ${this.#edge}`;
    if (told === this.#told) {
      return;
    }
    this.#told = told;
    this.#client.send({ ScreenSize: { width, height } });
    const vertical = this.#edge === "left" || this.#edge === "right";
    this.#client.send({ Span: { length: vertical ? height : width } });
  }

  #count() {
    this.#client.dispatchEvent(
      new CustomEvent("windows", { detail: { count: this.#windows.size } }),
    );
  }

  // Messages about windows and input from the machine.
  message(name, body) {
    // Whatever comes after a move happens where the pointer moved to.
    if (name !== "Motion") {
      this.#moveNow();
    }
    switch (name) {
      case "Enter":
        this.#enter(body.along);
        break;
      case "Leave":
        this.#away();
        break;
      case "Motion":
        this.#moveSoon(body.right, body.down);
        break;
      case "Button":
        this.#button(body.button, body.pressed);
        break;
      case "Scroll":
        if (this.#here) {
          this.#scrollAt(this.#pointerAt(), body);
        }
        break;
      case "Key":
        if (body.key === ALT) {
          this.#hostAlt = body.pressed;
        }
        this.#keyTo(body.key, body.pressed);
        break;
      case "CarriedModifiers":
        this.#hostAlt = body.keys.includes(ALT);
        for (const key of body.keys) {
          this.#keyTo(key, true);
        }
        break;
      case "WindowShown":
        this.#shown(body);
        break;
      case "WindowMirrored":
        this.#mirror(body);
        break;
      case "WindowInfo":
        this.#windows.get(body.window)?.info(body.title, body.app_id);
        break;
      case "WindowGone":
        this.#gone(body.window);
        break;
      case "WindowsResumed":
        this.#resumed(body.windows);
        break;
      case "Selection":
        this.#machineSelection(body);
        break;
      case "Fetch":
        this.#fetch(body);
        break;
      case "DataEnd":
        this.#fetched(body.request, body.failed);
        break;
      case "Paused":
        this.#client.toast("Sharing is paused on the machine.");
        this.#away();
        break;
      case "Resumed":
        this.#client.toast("Sharing resumed.");
        break;
      default:
        break;
    }
  }

  // Events made by the wasm half: pictures, video, cursors, data.
  event(event) {
    switch (event.kind) {
      case "picture":
        this.#windows.get(event.window)?.picture(event, this.#client);
        break;
      case "video":
        this.#windows
          .get(event.window)
          ?.video(event, this.#client.option("decoder"));
        break;
      case "videolost":
        this.lost(event.window, "a part of a frame is missing");
        break;
      case "cursor":
        this.#windows.get(event.window)?.cursor(event.image);
        this.#drawPointer();
        break;
      case "data":
        this.#fetches.get(event.request)?.push(event.bytes);
        break;
      default:
        break;
    }
  }

  #shown(body) {
    // Windows shown one by one before, which the screen takes the place of.
    if (body.window === SCREEN) {
      for (const id of [...this.#order]) {
        if (id !== SCREEN) {
          this.#gone(id);
        }
      }
    }
    const known = this.#windows.get(body.window);
    if (known?.extra && body.extra) {
      // The same screen after a lost connection: it stays in sight, and
      // its pictures start over.
      known.restart();
      if (this.#view == null) {
        this.#focused = null;
        this.#focus(SCREEN);
        this.tellScreen();
      }
      return;
    }
    // Shown again after a lost connection.
    known?.close();
    this.#order = this.#order.filter((other) => other !== body.window);
    if (this.#focused === body.window) {
      this.#focused = null;
    }
    const window = new SharedWindow(body, this);
    this.#windows.set(body.window, window);
    this.#order.push(body.window);
    this.#element.append(window.element);
    this.#drawViews();
    this.#layout();
    // It waits behind its tab while the page shows a mirrored window.
    if (this.#view == null) {
      this.#focus(body.window);
    }
    this.#count();
  }

  #gone(id) {
    const window = this.#windows.get(id);
    if (!window) {
      return;
    }
    window.close();
    this.#windows.delete(id);
    this.#shares.delete(id);
    if (this.#grab) {
      this.#release();
    }
    this.#order = this.#order.filter((other) => other !== id);
    this.#mirrored = this.#mirrored.filter((other) => other !== id);
    this.#unseen.delete(id);
    if (this.#order.length < 2) {
      this.#single = false;
    }
    if (this.#hovered === id) {
      this.#hovered = null;
    }
    if (this.#pressed?.window === id) {
      this.#pressed = null;
    }
    if (this.#focused === id) {
      // Typing goes on in a window that is still here.
      this.#focused = null;
      if (this.#view == null) {
        this.#focus(this.#order.at(-1) ?? null);
      }
    }
    // Its view went with it: the other one comes, or a mirrored window that
    // is left when nothing else is.
    const other = this.#order.length ? null : (this.#mirrored.at(-1) ?? null);
    if (this.#view === id || (this.#view == null && other != null)) {
      this.#show(other);
      return;
    }
    this.#drawViews();
    this.#layout();
    this.#count();
  }

  // Windows share the page, above each other or side by side, each as large
  // as its share, or only the focused one is open (#single, or with little
  // room above an on-screen keyboard). The
  // machine's whole screen fills the page. An on-screen keyboard makes them
  // less high, so programs keep what is typed into in sight themselves.
  #layout() {
    const { width, height } = this.#size();
    const count = this.#order.length;
    if (this.#edge) {
      this.#tellSize();
    }
    const screen = this.#windows.get(SCREEN);
    const room = this.#roomAbove(height);
    // Below the bar, when the page has more than one view.
    const views = this.#viewsHeight();
    const whole = {
      left: 0,
      top: views,
      width,
      height: Math.max(1, room - views),
    };
    for (const id of this.#mirrored) {
      this.#windows.get(id).place(whole);
    }
    const viewed = this.#windows.get(this.#view);
    if (viewed) {
      if (room < height) {
        viewed.reveal();
      }
      this.#askSize(viewed);
    }
    if (screen) {
      // With an on-screen keyboard up, the screen fits in what it leaves.
      screen.place(whole);
      // Out of sight it keeps the size it had on the machine.
      if (viewed) {
        return;
      }
      // Zoomed in, the place last pointed at stays above the keyboard.
      if (screen.extra) {
        this.tellScreen();
        return;
      }
      if (room < height) {
        screen.reveal();
      }
      this.#askSize(screen);
      return;
    }
    this.#element.classList.toggle("handoff-many", count > 1);
    if (!count) {
      return;
    }
    // Windows start below the page's settings button (desk.css).
    let top = parseFloat(getComputedStyle(this.#element).paddingTop) || GAP;
    top = Math.max(top, views ? views + GAP : 0);
    // Hardly any room above the keyboard, as on a phone held sideways: the
    // windows get all of it.
    const tight = room < height && room - top - GAP < LEAST_HEIGHT;
    if (tight) {
      top = views + GAP;
    }
    this.#element.classList.toggle("handoff-tight", tight);
    const free = room - top - GAP;
    const rows = this.#rows();
    const crowded =
      rows &&
      room < height &&
      (free - BETWEEN * (count - 1)) / count < LEAST_HEIGHT;
    const single = count > 1 && (this.#single || crowded);
    this.#element.classList.toggle("handoff-single", this.#single);
    const across = { left: GAP, width: width - 2 * GAP };
    if (single) {
      // The focused window, with the others as bars above and below it.
      const open = this.#focused ?? this.#order.at(-1);
      const bar = tight ? 0 : FOLDED + GAP;
      let at = top;
      for (const id of this.#order) {
        const folded = id !== open;
        const size = folded ? bar - GAP : free - bar * (count - 1);
        // Folded windows show only their bar, or nothing where room is tight.
        let fold = "";
        if (folded) {
          fold = tight ? "hidden" : "folded";
        }
        this.#windows
          .get(id)
          .place({ ...across, top: at, height: Math.max(1, size) }, fold);
        at += folded ? bar : size + GAP;
      }
      this.#divide([]);
    } else {
      const length = (rows ? free : width - 2 * GAP) - BETWEEN * (count - 1);
      const total = this.#order.reduce((sum, id) => sum + this.#share(id), 0);
      const dividers = [];
      let at = rows ? top : GAP;
      this.#order.forEach((id, index) => {
        const size = Math.max(1, (length * this.#share(id)) / total);
        this.#windows
          .get(id)
          .place(
            rows
              ? { ...across, top: at, height: size }
              : { left: at, top, width: size, height: Math.max(1, free) },
          );
        at += size;
        if (index < count - 1) {
          dividers.push(
            rows
              ? { ...across, top: at, height: BETWEEN }
              : { left: at, top, width: BETWEEN, height: Math.max(1, free) },
          );
        }
        at += BETWEEN;
      });
      this.#divide(dividers);
    }
    this.#sizesSoon();
  }

  // On an upright page the windows are above each other, else side by side.
  #rows() {
    const { width, height } = this.#size();
    return height > width;
  }

  #share(id) {
    return this.#shares.get(id) ?? 1;
  }

  // Puts the dividers between the windows.
  #divide(boxes) {
    while (this.#dividers.length > boxes.length) {
      this.#dividers.pop().remove();
    }
    while (this.#dividers.length < boxes.length) {
      const divider = document.createElement("div");
      divider.className = "handoff-divider";
      divider.dataset.index = this.#dividers.length;
      this.grip(divider);
      this.#element.append(divider);
      this.#dividers.push(divider);
    }
    const rows = this.#rows();
    boxes.forEach((box, index) => {
      const divider = this.#dividers[index];
      divider.classList.toggle("rows", rows);
      for (const side of ["left", "top", "width", "height"]) {
        divider.style[side] = `${box[side]}px`;
      }
    });
  }

  // Tells the machine the windows' sizes: at once, or now and then while
  // they keep changing.
  #sizesSoon() {
    clearTimeout(this.#sizing);
    const wait = this.#sized + SIZES_MS - performance.now();
    if (this.#grab && wait > 0) {
      this.#sizing = setTimeout(() => this.#tellSizes(), wait);
      return;
    }
    this.#tellSizes();
  }

  #tellSizes() {
    this.#sized = performance.now();
    // Out of sight they keep the sizes they had.
    if (this.#view != null) {
      return;
    }
    const { width, height } = this.#size();
    const room = this.#roomAbove(height);
    for (const [id, window] of this.#windows) {
      if (id === SCREEN || window.folded) {
        continue;
      }
      const content = window.content();
      const around = {
        left: -Math.round(content.left),
        top: -Math.round(content.top),
        width,
        height: room,
      };
      const size = {
        width: Math.max(1, Math.round(content.width)),
        height: Math.max(1, Math.round(content.height)),
        room: around,
      };
      const told = JSON.stringify(size);
      if (told === window.told) {
        continue;
      }
      if (this.#client.send({ WindowSize: { window: id, ...size } })) {
        window.told = told;
      }
    }
  }

  // --- Dragging bars and dividers ---

  // Makes a bar or divider one to drag, with this device's own pointers.
  grip(element, id = null) {
    let pointer = null;
    element.addEventListener("pointerdown", (event) => {
      if (
        !this.#linked ||
        event.button !== 0 ||
        event.target.closest("button")
      ) {
        return;
      }
      element.setPointerCapture?.(event.pointerId);
      pointer = event.pointerId;
      this.#take(element, id, this.#pagePoint(event));
    });
    element.addEventListener("pointermove", (event) => {
      if (event.pointerId === pointer) {
        this.#drag(this.#pagePoint(event));
      }
    });
    for (const type of ["pointerup", "pointercancel"]) {
      element.addEventListener(type, (event) => {
        if (event.pointerId !== pointer) {
          return;
        }
        pointer = null;
        this.#release();
      });
    }
  }

  #take(element, id, at) {
    this.#release();
    if (id != null) {
      this.#focus(id);
      this.#grab = { id, start: at, moved: false };
      return;
    }
    const index = Number(element.dataset.index);
    const pair = [this.#order[index], this.#order[index + 1]];
    if (pair.includes(undefined)) {
      return;
    }
    const rows = this.#rows();
    const sizes = pair.map(
      (other) => this.#windows.get(other).box[rows ? "height" : "width"],
    );
    this.#grab = { pair, rows, sizes, start: at, divider: element };
    element.classList.add("held");
  }

  #drag(at) {
    const grab = this.#grab;
    if (!grab) {
      return;
    }
    if (grab.pair) {
      const [first, second] = grab.sizes;
      const all = first + second;
      const least = Math.min(LEAST_SHARE, all / 2);
      const wanted =
        first + (grab.rows ? at.y - grab.start.y : at.x - grab.start.x);
      const size = Math.min(all - least, Math.max(least, wanted));
      const shares = this.#share(grab.pair[0]) + this.#share(grab.pair[1]);
      this.#shares.set(grab.pair[0], (shares * size) / all);
      this.#shares.set(grab.pair[1], (shares * (all - size)) / all);
      this.#layout();
      return;
    }
    if (
      !grab.moved &&
      Math.hypot(at.x - grab.start.x, at.y - grab.start.y) <= TAP_SLOP
    ) {
      return;
    }
    grab.moved = true;
    this.#windows.get(grab.id)?.element.classList.add("moving");
    // Only where windows have places of their own to swap.
    if (!this.#dividers.length) {
      return;
    }
    const over = this.#order.find((id) => {
      const { left, top, width, height } = this.#windows.get(id).box;
      return (
        at.x >= left &&
        at.y >= top &&
        at.x < left + width &&
        at.y < top + height
      );
    });
    if (over == null || over === grab.id) {
      return;
    }
    // They swap places, sizes included, so the pointer is in its own now.
    const [from, to] = [
      this.#order.indexOf(grab.id),
      this.#order.indexOf(over),
    ];
    const [mine, theirs] = [this.#share(grab.id), this.#share(over)];
    this.#order[from] = over;
    this.#order[to] = grab.id;
    this.#shares.set(grab.id, theirs);
    this.#shares.set(over, mine);
    this.#layout();
  }

  #release() {
    const grab = this.#grab;
    if (!grab) {
      return;
    }
    this.#grab = null;
    grab.divider?.classList.remove("held");
    if (grab.id != null) {
      this.#windows.get(grab.id)?.element.classList.remove("moving");
    }
    if (this.#linked) {
      this.#tellSizes();
    }
  }

  // Shows one window as large as it goes, or all of them again.
  zoomWindow(id) {
    if (!this.#linked) {
      return;
    }
    this.#single =
      !(this.#single && this.#focused === id) && this.#order.length > 1;
    this.#focus(id);
    this.#layout();
  }

  // The machine's pointer pressed or let go beside the windows' contents:
  // on a bar, its buttons or a divider. True when it was for those.
  #hostButton(at, button, pressed) {
    if (button !== BUTTONS[0]) {
      return false;
    }
    const rect = this.#element.getBoundingClientRect();
    const hit = document.elementFromPoint(at.x + rect.left, at.y + rect.top);
    const press = hit?.closest?.(".handoff-window-button");
    if (!pressed) {
      if (this.#grab) {
        this.#release();
        return true;
      }
      const held = this.#hostPress;
      this.#hostPress = null;
      if (held && held === press) {
        held.click();
      }
      return held != null;
    }
    if (this.#pressed || this.#view != null || this.#windows.has(SCREEN)) {
      return false;
    }
    const under = this.#under(at);
    if (under && !this.#hostAlt) {
      return false;
    }
    const element = hit?.closest?.(".handoff-divider, .handoff-window");
    if (!element || !this.#element.contains(element)) {
      return false;
    }
    if (press && !this.#hostAlt) {
      this.#hostPress = press;
    } else {
      const id =
        this.#order.find(
          (other) => this.#windows.get(other).element === element,
        ) ?? null;
      this.#take(element, id, at);
    }
    return true;
  }

  // The machine sends its screen, or a mirrored window, at the size it shows
  // here, in this device's pixels, zoom included.
  #askSize(window) {
    const wanted = window.extra ? null : window.wanted();
    if (!wanted) {
      return;
    }
    const told = JSON.stringify(wanted);
    if (told === window.told) {
      return;
    }
    const sent = this.#client.send({
      WindowSize: {
        window: window.id,
        ...wanted,
        room: { left: 0, top: 0, width: wanted.width, height: wanted.height },
      },
    });
    if (sent) {
      window.told = told;
    }
  }

  close(id) {
    this.#client.send({ WindowClose: { window: id } });
  }

  sendBack(id) {
    this.#client.send({
      WindowBack: { window: id, grab: [0.5, 0.5], button: 0 },
    });
    this.#gone(id);
  }

  #focus(id) {
    if (this.#focused === id) {
      return;
    }
    if (this.#focused != null) {
      this.#client.send({
        WindowFocus: { window: this.#focused, focused: false },
      });
    }
    this.#focused = id;
    for (const [other, window] of this.#windows) {
      window.focused(other === id);
    }
    if (id != null) {
      this.#client.send({ WindowFocus: { window: id, focused: true } });
    }
    // Another window may be the open one now.
    if (this.#order.length > 1) {
      this.#layout();
    }
  }

  // --- The machine's pointer, while it is on this device ---

  #enter(along) {
    if (!this.#linked || !this.#edge) {
      this.#client.send({ Return: { along } });
      return;
    }
    const { width, height } = this.#size();
    const inside = 1;
    const at = {
      left: { x: inside, y: along * height },
      right: { x: width - 1 - inside, y: along * height },
      top: { x: along * width, y: inside },
      bottom: { x: along * width, y: height - 1 - inside },
    }[this.#edge];
    this.#here = true;
    this.#pointer.dataset.x = at.x;
    this.#pointer.dataset.y = at.y;
    this.#drawPointer();
    this.#hover(at);
  }

  #away() {
    if (!this.#here) {
      return;
    }
    this.#here = false;
    this.#hostAlt = false;
    this.#hostPress = null;
    this.#release();
    this.#drawPointer();
    if (this.#hovered != null) {
      this.#client.send({ WindowLeave: { window: this.#hovered } });
    }
    this.#hovered = null;
    if (this.#pressed) {
      for (const button of this.#pressed.buttons) {
        this.#client.send({
          WindowButton: {
            window: this.#pressed.window,
            button,
            pressed: false,
          },
        });
      }
      this.#pressed = null;
    }
  }

  #pointerAt() {
    return {
      x: Number(this.#pointer.dataset.x),
      y: Number(this.#pointer.dataset.y),
    };
  }

  // Movement of the machine's pointer not shown yet.
  #moving = null;

  // A mouse can report a thousand moves a second. Handling each by itself
  // stalls a phone and holds up its pings until the machine disconnects, so
  // they are added up and applied once per frame.
  #moveSoon(right, down) {
    if (!this.#here) {
      return;
    }
    if (this.#moving) {
      this.#moving.right += right;
      this.#moving.down += down;
      return;
    }
    this.#moving = {
      right,
      down,
      frame: requestAnimationFrame(() => this.#moveNow()),
    };
  }

  #moveNow() {
    const moving = this.#moving;
    if (!moving) {
      return;
    }
    this.#moving = null;
    cancelAnimationFrame(moving.frame);
    this.#motion(moving.right, moving.down);
  }

  #motion(right, down) {
    if (!this.#here) {
      return;
    }
    const { width, height } = this.#size();
    const from = this.#pointerAt();
    const at = { x: from.x + right, y: from.y + down };
    // Past the edge the machine is at: the pointer goes back.
    const back = {
      left: at.x < 0 && { along: at.y / height },
      right: at.x >= width && { along: at.y / height },
      top: at.y < 0 && { along: at.x / width },
      bottom: at.y >= height && { along: at.x / width },
    }[this.#edge];
    if (back && !this.#pressed && !this.#grab?.pair) {
      // A window dragged along goes home, still held there.
      const id = this.#grab?.id;
      if (id != null) {
        const { left, width: wide } = this.#windows.get(id).box;
        const grab = [Math.min(1, Math.max(0, (from.x - left) / wide)), 0.02];
        this.#client.send({
          WindowBack: { window: id, grab, button: BUTTONS[0] },
        });
        this.#gone(id);
      }
      this.#client.send({
        Return: { along: Math.min(1, Math.max(0, back.along)) },
      });
      this.#away();
      return;
    }
    at.x = Math.min(width - 1, Math.max(0, at.x));
    at.y = Math.min(height - 1, Math.max(0, at.y));
    this.#pointer.dataset.x = at.x;
    this.#pointer.dataset.y = at.y;
    this.#drawPointer();
    if (this.#grab) {
      this.#drag(at);
    } else {
      this.#hover(at);
    }
  }

  #drawPointer() {
    const pointer = this.#pointer;
    pointer.hidden = !this.#here;
    if (!this.#here) {
      return;
    }
    const image =
      this.#hovered != null
        ? this.#windows.get(this.#hovered)?.cursorImage
        : null;
    pointer.classList.toggle("hidden-cursor", image === "hidden");
    if (image && typeof image === "object") {
      pointer.style.backgroundImage = `url(${image.url})`;
      pointer.style.width = `${image.width}px`;
      pointer.style.height = `${image.height}px`;
      pointer.style.transform = `translate(${pointer.dataset.x - image.hotspot[0]}px, ${pointer.dataset.y - image.hotspot[1]}px)`;
      pointer.classList.add("picture");
    } else {
      pointer.style.backgroundImage = "";
      pointer.style.width = pointer.style.height = "";
      pointer.style.transform = `translate(${pointer.dataset.x}px, ${pointer.dataset.y}px)`;
      pointer.classList.remove("picture");
    }
  }

  // Which window is at a point of the page, and where in it.
  #under(at) {
    const shown = this.#view == null ? this.#order : [this.#view];
    for (const id of shown) {
      const point = this.#windows.get(id).point(at);
      if (point) {
        return { id, ...point };
      }
    }
    return null;
  }

  #hover(at) {
    const pressed = this.#pressed?.window;
    const under = this.#under(at);
    const target = pressed ?? under?.id ?? null;
    if (this.#hovered !== target) {
      if (this.#hovered != null) {
        this.#client.send({ WindowLeave: { window: this.#hovered } });
      }
      this.#hovered = target;
      this.#drawPointer();
    }
    if (target == null) {
      return;
    }
    const point = this.#windows.get(target).point(at, true);
    if (point) {
      this.#client.send({
        WindowPointer: {
          window: target,
          across: point.across,
          down: point.down,
        },
      });
    }
  }

  #button(button, pressed) {
    if (!this.#here) {
      return;
    }
    if (this.#hostButton(this.#pointerAt(), button, pressed)) {
      return;
    }
    this.#buttonAt(this.#pointerAt(), button, pressed);
  }

  #buttonAt(at, button, pressed) {
    if (pressed) {
      const target = this.#pressed?.window ?? this.#under(at)?.id;
      if (target == null) {
        return;
      }
      this.#focus(target);
      this.#pressed = this.#pressed ?? { window: target, buttons: new Set() };
      this.#pressed.buttons.add(button);
      this.#client.send({
        WindowButton: { window: target, button, pressed: true },
      });
    } else if (this.#pressed?.buttons.has(button)) {
      const target = this.#pressed.window;
      this.#pressed.buttons.delete(button);
      if (!this.#pressed.buttons.size) {
        this.#pressed = null;
      }
      this.#client.send({
        WindowButton: { window: target, button, pressed: false },
      });
    }
  }

  #scrollAt(at, scroll) {
    const under = this.#under(at);
    if (under) {
      this.#client.send({ WindowScroll: { window: under.id, scroll } });
    }
  }

  #keyTo(key, pressed) {
    if (this.#focused == null) {
      return;
    }
    this.#client.send({ WindowKey: { window: this.#focused, key, pressed } });
  }

  // --- This device's own input ---

  // Pointer input on a window's picture, from this device's mouse, pen or
  // finger. A mouse or pen is the machine's pointer where it points; touch
  // goes through #touchInput.
  pointerEvent(event, id) {
    if (!this.#linked) {
      return;
    }
    const at = this.#pagePoint(event);
    if (event.pointerType === "touch") {
      if (this.#extra && this.#client.option("touch") !== "trackpad") {
        this.#touchScreen(event, at);
      } else {
        this.#touchInput(event, at);
      }
      return;
    }
    if (event.type === "pointerdown") {
      event.target.setPointerCapture?.(event.pointerId);
      this.#hover(at);
      this.#buttonAt(at, BUTTONS[event.button] ?? BUTTONS[0], true);
      this.#looking(at);
    } else if (event.type === "pointerup" || event.type === "pointercancel") {
      this.#buttonAt(at, BUTTONS[event.button] ?? BUTTONS[0], false);
    } else if (event.type === "pointermove") {
      this.#hover(at);
    } else if (
      event.type === "pointerleave" &&
      !this.#pressed &&
      this.#hovered === id &&
      !this.#here
    ) {
      this.#client.send({ WindowLeave: { window: id } });
      this.#hovered = null;
    }
    event.preventDefault();
  }

  // Fingers on the windows, as on a phone ("direct"): a tap clicks where it
  // lands, a drag scrolls, holding still and then dragging presses and drags
  // (to select or move), and a tap with two fingers right-clicks. Two
  // fingers dragging move a window too large for its place. Or as on a
  // laptop's touchpad ("trackpad"): a finger moves the pointer, a tap
  // clicks where it is, tapping and then holding drags, and two fingers
  // scroll or, tapped, right-click.
  #fingers = new Map();
  #gesture = null;
  #lastTap = 0;

  #touchInput(event, at) {
    event.preventDefault();
    const trackpad = this.#client.option("touch") === "trackpad";
    const { type, pointerId } = event;
    if (type === "pointerdown") {
      // The first finger down: one still known was lifted unseen, such as
      // on a window that went away, and would spoil every gesture after it.
      if (event.isPrimary && this.#fingers.size) {
        this.#fingers.clear();
        if (this.#gesture) {
          this.#endGesture(true, trackpad);
        }
      }
      event.target.setPointerCapture?.(pointerId);
      this.#fingers.set(pointerId, { ...at, start: at });
      if (this.#fingers.size === 1) {
        this.#startGesture(at, trackpad);
      } else if (this.#gesture && !this.#gesture.dragging) {
        this.#gesture.two = true;
        clearTimeout(this.#gesture.hold);
        if (
          this.#fingers.size >= 3 &&
          this.#view == null &&
          this.#windows.has(SCREEN)
        ) {
          this.#startMany(trackpad);
        }
      }
      return;
    }
    const from = this.#fingers.get(pointerId);
    const gesture = this.#gesture;
    if (!from || !gesture) {
      return;
    }
    if (type === "pointermove") {
      this.#fingers.set(pointerId, { ...at, start: from.start });
      const right = at.x - from.x;
      const down = at.y - from.y;
      // How far from where it landed, not the way it went: a finger held
      // still trembles, and that adds up.
      gesture.moved = Math.max(
        gesture.moved,
        Math.hypot(at.x - from.start.x, at.y - from.start.y),
      );
      gesture.at = at;
      if (gesture.many) {
        this.#moveMany(gesture.many);
        return;
      }
      // Two fingers on the machine's screen or a mirrored window zoom and
      // move it, here only.
      const zoomed = this.#zoomable;
      if (
        zoomed &&
        gesture.two &&
        this.#fingers.size > 1 &&
        !gesture.dragging
      ) {
        clearTimeout(gesture.hold);
        this.#pinch(zoomed, gesture);
        return;
      }
      // With two fingers each moves half of the scroll.
      const share = this.#fingers.size > 1 ? 0.5 : 1;
      if (gesture.dragging && !trackpad) {
        this.#hover(at);
      } else if (trackpad && !gesture.two) {
        this.#movePointer(right * TRACKPAD_SPEED, down * TRACKPAD_SPEED);
      } else if (gesture.moved > TAP_SLOP) {
        clearTimeout(gesture.hold);
        const place = trackpad ? this.#pointerAt() : gesture.start;
        // The machine scrolls what its pointer is on: the finger's window,
        // not the one tapped last.
        if (!gesture.scrolling && !trackpad) {
          this.#hover(place);
        }
        gesture.scrolling = true;
        let rest = { x: right * share, y: down * share };
        // Two fingers first move a window that is larger than its place here.
        if (gesture.two) {
          rest = this.#windows.get(this.#under(place)?.id)?.slide(rest) ?? rest;
        }
        if (rest.x || rest.y) {
          this.#scrollFinger(place, -rest.x, -rest.y);
        }
      }
    } else if (type === "pointerup" || type === "pointercancel") {
      this.#fingers.delete(pointerId);
      // A finger lifted before the gesture was clear: the others would move
      // its middle, so it ends here.
      if (gesture.many) {
        gesture.many.done = true;
      }
      if (this.#fingers.size === 0) {
        this.#endGesture(type === "pointercancel", trackpad);
      }
    }
  }

  // Three or more fingers on the machine's screen make a gesture there, as
  // on its own touchscreen: a swipe or a pinch, once it is clear which.
  // Each finger that joins starts it again from where they are.
  #startMany(trackpad) {
    const gesture = this.#gesture;
    if (gesture.scrolling) {
      this.#scrollFinger(trackpad ? this.#pointerAt() : gesture.start, 0, 0);
      gesture.scrolling = false;
    }
    if (gesture.many?.done) {
      return;
    }
    gesture.many = { count: this.#fingers.size, ...this.#shape(), done: false };
  }

  #moveMany(many) {
    if (many.done) {
      return;
    }
    const { centre, spread } = this.#shape();
    const ratio = many.spread > 1 ? spread / many.spread : 1;
    const right = centre.x - many.centre.x;
    const down = centre.y - many.centre.y;
    let found = null;
    if (ratio <= MANY_PINCH_IN) {
      found = "PinchIn";
    } else if (ratio >= MANY_PINCH_OUT) {
      found = "PinchOut";
    } else if (Math.hypot(right, down) >= MANY_SWIPE) {
      if (Math.abs(right) > Math.abs(down)) {
        found = right > 0 ? "SwipeRight" : "SwipeLeft";
      } else {
        found = down > 0 ? "SwipeDown" : "SwipeUp";
      }
    }
    if (!found) {
      return;
    }
    many.done = true;
    // Commands such as zooming in aim where the fingers are.
    if (this.#client.option("touch") !== "trackpad") {
      this.#hover(centre);
    }
    this.#client.send({
      ScreenGesture: { fingers: Math.min(5, many.count), gesture: found },
    });
  }

  // The middle of the fingers and their mean distance from it.
  #shape() {
    const points = [...this.#fingers.values()];
    const centre = {
      x: points.reduce((sum, point) => sum + point.x, 0) / points.length,
      y: points.reduce((sum, point) => sum + point.y, 0) / points.length,
    };
    const spread =
      points.reduce(
        (sum, point) =>
          sum + Math.hypot(point.x - centre.x, point.y - centre.y),
        0,
      ) / points.length;
    return { centre, spread };
  }

  #startGesture(at, trackpad) {
    const gesture = {
      start: at,
      at,
      began: performance.now(),
      moved: 0,
      two: false,
      scrolling: false,
      dragging: false,
      hold: null,
    };
    this.#gesture = gesture;
    if (trackpad) {
      if (!this.#here) {
        this.#here = true;
        this.#pointer.dataset.x = at.x;
        this.#pointer.dataset.y = at.y;
        this.#drawPointer();
      }
      this.#looking(this.#pointerAt());
      // A tap and then a finger held down drags.
      if (performance.now() - this.#lastTap < DOUBLE_TAP) {
        gesture.dragging = true;
        this.#buttonAt(this.#pointerAt(), BUTTONS[0], true);
      }
      return;
    }
    this.#looking(at);
    gesture.hold = setTimeout(() => {
      if (
        this.#gesture !== gesture ||
        gesture.moved > TAP_SLOP ||
        gesture.two
      ) {
        return;
      }
      gesture.dragging = true;
      navigator.vibrate?.(15);
      this.#hover(gesture.start);
      this.#buttonAt(gesture.start, BUTTONS[0], true);
    }, HOLD);
  }

  // Zooms a picture by how far the fingers moved apart, about the point
  // between them, which also moves it along.
  #pinch(screen, gesture) {
    const [first, second] = [...this.#fingers.values()];
    const distance = Math.hypot(first.x - second.x, first.y - second.y);
    const middle = { x: (first.x + second.x) / 2, y: (first.y + second.y) / 2 };
    const last = gesture.pinch;
    gesture.pinch = { distance, middle };
    if (!last) {
      return;
    }
    gesture.pinched = true;
    const box = screen.content();
    const at = { x: middle.x - box.left, y: middle.y - box.top };
    screen.zoom(distance / Math.max(1, last.distance), at, {
      x: middle.x - last.middle.x,
      y: middle.y - last.middle.y,
    });
  }

  #endGesture(cancelled, trackpad) {
    const gesture = this.#gesture;
    this.#gesture = null;
    clearTimeout(gesture.hold);
    if (gesture.pinched) {
      // Sharper now that it is larger, or lighter now that it is smaller.
      const zoomed = this.#zoomable;
      if (zoomed) {
        this.#askSize(zoomed);
      }
      return;
    }
    if (gesture.many) {
      return;
    }
    const point = trackpad ? this.#pointerAt() : gesture.start;
    if (gesture.dragging) {
      this.#buttonAt(trackpad ? point : gesture.at, BUTTONS[0], false);
      return;
    }
    if (gesture.scrolling) {
      this.#scrollFinger(point, 0, 0);
      return;
    }
    const tap =
      !cancelled &&
      gesture.moved <= TAP_SLOP &&
      performance.now() - gesture.began < HOLD;
    if (!tap) {
      return;
    }
    if (trackpad) {
      this.#looking(point);
    } else {
      this.#hover(point);
    }
    const button = gesture.two ? BUTTONS[2] : BUTTONS[0];
    this.#buttonAt(point, button, true);
    this.#buttonAt(point, button, false);
    if (!gesture.two) {
      this.#lastTap = performance.now();
    }
  }

  // Moves this device's own pointer, drawn like the machine's.
  #movePointer(right, down) {
    const from = this.#pointerAt();
    const { width, height } = this.#size();
    const to = {
      x: Math.min(width - 1, Math.max(0, from.x + right)),
      y: Math.min(height - 1, Math.max(0, from.y + down)),
    };
    this.#pointer.dataset.x = to.x;
    this.#pointer.dataset.y = to.y;
    this.#drawPointer();
    this.#hover(to);
  }

  // Scrolling as a touchpad does: the content follows the finger, and
  // zero amounts end the scroll.
  #scrollFinger(at, horizontal, vertical) {
    this.#scrollAt(at, {
      finger: true,
      horizontal,
      vertical,
      horizontal_v120: null,
      vertical_v120: null,
    });
  }

  // --- Room for an on-screen keyboard ---

  // The top of the on-screen keyboard in the page, or null while hidden.
  #keyboardTop = null;
  #keyboardSettling = 0;

  // The user pointed here: kept above an on-screen keyboard.
  #looking(at) {
    const under = this.#under(at);
    if (under) {
      this.#windows.get(under.id).looked(under);
    }
    // The caret moves on the machine: what was typed is no longer before it.
    this.#forgetTyped();
  }

  // How much of the page's height an on-screen keyboard leaves.
  #roomAbove(height) {
    if (this.#keyboardTop == null) {
      return height;
    }
    const top = this.#element.getBoundingClientRect().top;
    // The key strip goes up with the keyboard, and needs its own room.
    const strip =
      this.#client.extra || this.#view != null
        ? parseFloat(
            getComputedStyle(document.documentElement).getPropertyValue(
              "--strip-h",
            ),
          ) || 0
        : 0;
    return Math.max(
      1,
      Math.min(height, Math.round(this.#keyboardTop - strip - top)),
    );
  }

  wheel(event) {
    if (!this.#linked) {
      return;
    }
    event.preventDefault();
    // Pinching a touchpad (or Ctrl and the wheel) zooms the screen here.
    const screen = this.#zoomable;
    if (screen && event.ctrlKey) {
      const at = this.#pagePoint(event);
      const box = screen.content();
      screen.zoom(
        Math.exp(-event.deltaY / 200),
        { x: at.x - box.left, y: at.y - box.top },
        { x: 0, y: 0 },
      );
      clearTimeout(this.#zoomed);
      this.#zoomed = setTimeout(() => this.#askSize(screen), 250);
      return;
    }
    // Pixels for a touchpad, lines for a wheel; one notch is 120 in v120.
    const lines = event.deltaMode === 1;
    const finger =
      event.deltaMode === 0 &&
      Math.abs(event.deltaY) < 50 &&
      !Number.isInteger(event.deltaY / 100);
    this.#scrollAt(this.#pagePoint(event), {
      finger,
      horizontal: wheelStep(event.deltaX, lines),
      vertical: wheelStep(event.deltaY, lines),
      horizontal_v120: wheelNotches(event.deltaX, lines, finger),
      vertical_v120: wheelNotches(event.deltaY, lines, finger),
    });
  }

  #zoomed = 0;

  #pagePoint(event) {
    const rect = this.#element.getBoundingClientRect();
    return { x: event.clientX - rect.left, y: event.clientY - rect.top };
  }

  #held = new Set();
  // A paste key waiting for the browser's paste.
  #pasting = null;

  #key(event, pressed) {
    if (!this.#linked || this.#focused == null) {
      return;
    }
    // Typing into the page's own fields (the panel) stays there.
    const target = event.target;
    if (
      target !== this.#keyboard &&
      target?.closest?.(
        "input, textarea, select, [contenteditable], dialog, [role=dialog]",
      )
    ) {
      return;
    }
    // An on-screen keyboard's own key presses come without a code, as
    // Backspace with nothing left in its field does.
    const key =
      codeOf(event.code) ??
      (target === this.#keyboard ? codeOf(event.key) : null);
    if (key == null) {
      return;
    }
    if (pressed && event.repeat) {
      event.preventDefault();
      return;
    }
    // Keys the browser keeps for itself still reach it.
    if (event.code === "F11" || (event.code === "F5" && !event.ctrlKey)) {
      return;
    }
    // With sending off it is a key like any other: the machine pastes its own.
    if (pressed && isPasteKey(event) && this.#client.option("clipboardOut")) {
      // Not prevented, so the browser pastes: #paste sends the key then.
      this.#pasting?.send();
      const pasting = {
        key,
        send: () => {
          clearTimeout(pasting.timer);
          if (this.#pasting !== pasting) {
            return;
          }
          this.#pasting = null;
          this.#held.add(key);
          this.#keyTo(key, true);
        },
      };
      // Without text to paste the browser fires nothing; the key goes anyway.
      pasting.timer = setTimeout(pasting.send, PASTE_WAIT);
      this.#pasting = pasting;
      return;
    }
    event.preventDefault();
    // A key of its own moves the caret or types where the field cannot see.
    if (pressed) {
      this.#forgetTyped();
    }
    if (!pressed && this.#strip.size) {
      this.#spent();
    }
    if (!pressed && this.#pasting?.key === key) {
      this.#pasting.send();
    }
    if (pressed) {
      this.#held.add(key);
    } else if (!this.#held.delete(key)) {
      return;
    }
    this.#keyTo(key, pressed);
  }

  // The paste a paste key started: its text first, then the key.
  #paste(event) {
    const pasting = this.#pasting;
    if (!pasting) {
      return;
    }
    event.preventDefault();
    const text = event.clipboardData?.getData("text/plain");
    if (text) {
      this.offer(text, { quiet: true });
    }
    pasting.send();
  }

  #releaseKeys() {
    for (const key of this.#held) {
      this.#keyTo(key, false);
    }
    this.#held.clear();
  }

  // What the on-screen keyboard's field held when it last told the
  // machine, and where its caret was. The field keeps its text, so a
  // keyboard that replaces a word (a suggestion, a correction) replaces it
  // on the machine too: the part that changed is deleted there and typed
  // again.
  #sent = "";
  #caret = 0;
  #composing = false;
  // Characters in the field the machine has no key for, as last told.
  #left = "";

  // Text from an on-screen keyboard, which sends no key codes. Only what
  // was typed on the machine counts as sent: a character without a key
  // there is left out, or taking it back would delete the one before it.
  #typedText() {
    const value = this.#keyboard.value;
    const text = typable(value);
    this.#tellLeft(value);
    const old = this.#sent;
    let start = 0;
    while (
      start < old.length &&
      start < text.length &&
      old[start] === text[start]
    ) {
      start++;
    }
    let end = 0;
    while (
      end < old.length - start &&
      end < text.length - start &&
      old[old.length - 1 - end] === text[text.length - 1 - end]
    ) {
      end++;
    }
    this.#moveCaret(
      characters(old.slice(0, old.length - end)) -
        characters(old.slice(0, this.#caret)),
    );
    for (
      let index = characters(old.slice(start, old.length - end));
      index > 0;
      index--
    ) {
      this.#tap(BACKSPACE);
    }
    for (const letter of text.slice(start, text.length - end)) {
      for (const [key, pressed] of typed(letter)) {
        this.#keyTo(key, pressed);
      }
    }
    this.#sent = text;
    this.#caret = text.length - end;
    this.#typedCaret();
    // A shortcut types nothing, so there is nothing to correct later.
    if (text !== old && this.#strip.size) {
      this.#spent();
      this.#forgetTyped();
    }
    // A finished line, or a long one, starts afresh.
    if (!this.#composing && (/\n$/.test(value) || value.length > TYPED_KEPT)) {
      this.#forgetTyped();
    }
  }

  // Says which characters did not go, once for each time they are typed.
  #tellLeft(value) {
    if (this.#composing) {
      return;
    }
    const left = Array.from(value).filter((letter) => !typable(letter));
    const fresh = left.length > Array.from(this.#left).length;
    this.#left = left.join("");
    if (fresh) {
      this.#client.toast(
        `Cannot type ${left.at(-1)} from the on-screen keyboard. Copy and paste it instead.`,
      );
    }
  }

  // The keyboard moved the field's caret (some slide along the space bar).
  #typedCaret() {
    const field = this.#keyboard;
    if (
      document.activeElement !== field ||
      this.#composing ||
      typable(field.value) !== this.#sent
    ) {
      return;
    }
    const caret = typable(field.value.slice(0, field.selectionEnd)).length;
    if (caret === this.#caret) {
      return;
    }
    const [from, to] = [
      Math.min(caret, this.#caret),
      Math.max(caret, this.#caret),
    ];
    const steps = Array.from(this.#sent.slice(from, to)).length;
    this.#moveCaret(caret > this.#caret ? steps : -steps);
    this.#caret = caret;
  }

  #moveCaret(steps) {
    for (let index = 0; index < Math.abs(steps); index++) {
      this.#tap(steps < 0 ? ARROW_LEFT : ARROW_RIGHT);
    }
  }

  #tap(key) {
    this.#keyTo(key, true);
    this.#keyTo(key, false);
  }

  #forgetTyped() {
    if (this.#composing) {
      return;
    }
    this.#keyboard.value = "";
    this.#sent = this.#left = "";
    this.#caret = 0;
  }

  // Shows the on-screen keyboard, or hides it when it shows. Returns
  // whether it shows now.
  showKeyboard() {
    if (document.activeElement === this.#keyboard) {
      this.#keyboard.blur();
      return false;
    }
    if (this.#focused == null) {
      this.#client.toast(
        "No window is selected here. Show or tap a window first.",
      );
      return false;
    }
    // The keyboard covers the page, and #layout fits the windows above it;
    // other fields keep the browser's own behaviour.
    if (navigator.virtualKeyboard) {
      navigator.virtualKeyboard.overlaysContent = true;
    }
    this.#keyboard.focus({ preventScroll: true });
    return true;
  }

  // Where the keyboard's top is now. A browser that lets it cover the page
  // says so (showKeyboard); others make the visible part of the page smaller.
  #findKeyboard() {
    if (document.activeElement !== this.#keyboard) {
      return null;
    }
    const tops = [];
    const covering = navigator.virtualKeyboard?.boundingRect;
    if (covering?.height > 0) {
      tops.push(covering.y);
    }
    const visible = window.visualViewport;
    if (
      visible &&
      window.innerHeight - visible.height * visible.scale > KEYBOARD_LEAST
    ) {
      tops.push(visible.offsetTop + visible.height);
    }
    return tops.length ? Math.min(...tops) : null;
  }

  // The keyboard came, went or changed size, perhaps in many small steps:
  // the windows follow once it stays.
  #keyboardMoved() {
    clearTimeout(this.#keyboardSettling);
    this.#keyboardSettling = setTimeout(() => {
      const top = this.#findKeyboard();
      if (top === this.#keyboardTop) {
        return;
      }
      this.#keyboardTop = top;
      document.documentElement.style.setProperty(
        "--keyboard-h",
        `${top == null ? 0 : Math.max(0, Math.round(window.innerHeight - top))}px`,
      );
      this.#layout();
      // Closed with the phone's own key: its field lets go too, so that the
      // keyboard button shows it again at the first press.
      if (top == null && document.activeElement === this.#keyboard) {
        this.#keyboardSettling = setTimeout(() => {
          if (this.#findKeyboard() == null) {
            this.#keyboard.blur();
          }
        }, KEYBOARD_GONE);
      }
    }, KEYBOARD_SETTLE);
  }

  // --- The clipboard ---

  // Offers text as this device's clipboard: the machine fetches it when
  // something there pastes.
  offer(text, { quiet = false } = {}) {
    this.#selection = { version: this.#selection.version + 1, text };
    this.#client.send({
      Selection: {
        target: "Clipboard",
        version: this.#selection.version,
        mime_types: TEXT_TYPES,
      },
    });
    if (!quiet) {
      this.#client.toast(
        "Copied to the machine's clipboard. Paste there as usual.",
      );
    }
  }

  #fetch({ request, target, version, mime_type }) {
    const offered =
      target === "Clipboard" &&
      version === this.#selection.version &&
      TEXT_TYPES.includes(mime_type);
    if (offered) {
      this.#client.data(
        request,
        new TextEncoder().encode(this.#selection.text),
      );
    }
    this.#client.send({ DataEnd: { request, failed: !offered } });
  }

  // The machine's copy being fetched, and the last one put on this device's
  // clipboard.
  #copying = null;
  #copied = null;

  // The machine copied something: text goes to this device's clipboard.
  #machineSelection({ target, version, mime_types }) {
    if (target !== "Clipboard" || !this.#client.option("clipboardIn")) {
      return;
    }
    const type = TEXT_TYPES.find((candidate) => mime_types.includes(candidate));
    if (!type) {
      return;
    }
    const request = ++this.#requests;
    this.#fetches.set(request, []);
    this.#copying = { request, version };
    this.#client.send({ Fetch: { request, target, version, mime_type: type } });
  }

  #fetched(request, failed) {
    const pieces = this.#fetches.get(request);
    this.#fetches.delete(request);
    if (!pieces || failed) {
      return;
    }
    const size = pieces.reduce((total, piece) => total + piece.length, 0);
    if (size > LARGEST_PASTE) {
      return;
    }
    const bytes = new Uint8Array(size);
    let at = 0;
    for (const piece of pieces) {
      bytes.set(piece, at);
      at += piece.length;
    }
    // Receiving may have been turned off since.
    if (
      this.#copying?.request !== request ||
      !this.#client.option("clipboardIn")
    ) {
      return;
    }
    const copied = {
      machine: this.#client.machine?.id,
      version: this.#copying.version,
      text: new TextDecoder().decode(bytes),
    };
    const last = this.#copied;
    // The machine offers its clipboard again after a reconnect. Writing the
    // same copy twice would replace what this device copied since.
    if (
      last &&
      last.machine === copied.machine &&
      last.version === copied.version &&
      last.text === copied.text
    ) {
      return;
    }
    navigator.clipboard?.writeText(copied.text).then(
      () => (this.#copied = copied),
      () => {},
    );
  }
}

// One of the machine's windows: its picture on a canvas, H.264 for the
// part that plays video, and a bar to send it back or close it.
class SharedWindow {
  element;
  cursorImage = null;
  // Where it is on the page, whether only its bar shows (or nothing), and
  // the size the machine was last told.
  box = { left: 0, top: 0, width: 0, height: 0 };
  folded = false;
  told = "";
  #desk;
  #id;
  #canvas;
  #context;
  #content;
  #title;
  #scale = 1;
  #body = { left: 0, top: 0, width: 0, height: 0 };
  #decoder = null;
  #codec = null;
  #waitingForKey = true;
  #frames = 0;
  #acceleration = null;
  #preference = "auto";
  // The decoder showed a frame.
  #shown = false;
  #timing = new Map();
  // Exact parts painted while older video frames were still being decoded.
  #covers = [];
  #decodeTimes = [];
  // The machine's whole screen, or a window that stays in use there, rather
  // than one of the windows shown only here: no bar, its shape kept, zoomed
  // and moved here.
  #screen = false;
  #mirrored = false;
  // Such a window shows on no screen there, and this page asked to stop it.
  hiddenThere = false;
  stopping = false;
  #note = null;
  // That screen is this page itself, one of the machine's.
  extra = false;
  #pictures = 0;
  #pictured = 0;
  #videos = 0;
  #videosShown = 0;
  #zoom = 1;
  // Where the screen's picture is in the content, in page pixels.
  #view = null;
  // How far a window larger than its place is moved here, and where the
  // user last pointed in it: in its logical pixels, or for the screen as a
  // part of its picture.
  #slide = { x: 0, y: 0 };
  #looked = null;

  constructor(
    { window, title, app_id: app, extra = false, mirrored = false },
    desk,
  ) {
    this.#desk = desk;
    this.#id = window;
    this.#mirrored = mirrored;
    this.#screen = window === SCREEN || mirrored;
    this.extra = window === SCREEN && extra;
    this.element = document.createElement("section");
    this.element.className = this.#screen
      ? `handoff-window handoff-screen${mirrored ? " handoff-mirrored" : ""}`
      : "handoff-window";
    this.element.setAttribute("aria-label", title || app || "Window");
    const bar = document.createElement("header");
    bar.className = "handoff-window-bar";
    this.#title = document.createElement("span");
    this.#title.className = "handoff-window-title";
    bar.append(this.#title);
    const back = document.createElement("button");
    back.type = "button";
    back.className = "handoff-window-button";
    back.textContent = "Send back";
    back.addEventListener("click", () => desk.sendBack(window));
    const close = document.createElement("button");
    close.type = "button";
    close.className = "handoff-window-button";
    close.textContent = "Close";
    close.addEventListener("click", () => desk.close(window));
    const zoom = document.createElement("button");
    zoom.type = "button";
    zoom.className = "handoff-window-button handoff-window-zoom";
    zoom.setAttribute("aria-label", "Show only this window, or all");
    zoom.innerHTML =
      '<svg width="14" height="14" viewBox="0 0 14 14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M8.5 2H12v3.5M12 2 8 6M5.5 12H2V8.5M2 12l4-4"/></svg>';
    zoom.addEventListener("click", () => desk.zoomWindow(window));
    bar.append(zoom, back, close);
    desk.grip(bar, window);
    this.#content = document.createElement("div");
    this.#content.className = "handoff-window-content";
    this.#canvas = document.createElement("canvas");
    this.#canvas.width = this.#canvas.height = 1;
    this.#context = this.#canvas.getContext("2d");
    this.#content.append(this.#canvas);
    if (this.#screen) {
      this.element.append(this.#content);
    } else {
      this.element.append(bar, this.#content);
    }
    this.info(title, app);
    for (const type of [
      "pointerdown",
      "pointermove",
      "pointerup",
      "pointercancel",
      "pointerleave",
    ]) {
      this.#content.addEventListener(type, (event) =>
        desk.pointerEvent(event, window),
      );
    }
    // A finger on the window is input for the machine only: the browser
    // makes no tap of it, which would take the focus (and with it the
    // on-screen keyboard) from the field typing goes through.
    this.#content.addEventListener(
      "touchstart",
      (event) => event.preventDefault(),
      { passive: false },
    );
    this.#content.addEventListener("wheel", (event) => desk.wheel(event), {
      passive: false,
    });
    this.#content.addEventListener("contextmenu", (event) =>
      event.preventDefault(),
    );
  }

  get id() {
    return this.#id;
  }

  get title() {
    return this.#title.textContent;
  }

  // What to say over the picture once it is old and its window hidden there.
  note(text) {
    this.#note = document.createElement("p");
    this.#note.className = "handoff-hidden-note";
    this.#note.textContent = text;
    this.#note.hidden = true;
    this.element.append(this.#note);
  }

  checkHidden() {
    if (this.#note) {
      this.#note.hidden =
        !this.hiddenThere || performance.now() - this.#pictured < STALE_MS;
    }
  }

  info(title, app) {
    this.#title.textContent = title || app || "Window";
    this.element.setAttribute("aria-label", this.#title.textContent);
  }

  focused(focused) {
    this.element.classList.toggle("focused", focused);
  }

  // `fold` is "folded" for the bar alone and "hidden" for nothing at all.
  place({ left, top, width, height }, fold = "") {
    this.box = { left, top, width, height };
    this.folded = fold !== "";
    this.element.classList.toggle("folded", fold === "folded");
    this.element.hidden = fold === "hidden";
    Object.assign(this.element.style, {
      left: `${left}px`,
      top: `${top}px`,
      width: `${width}px`,
      height: `${height}px`,
    });
    if (this.#screen) {
      this.#fit();
    } else if (!this.folded) {
      this.reveal();
    }
  }

  looked({ across, down }) {
    const canvas = this.#canvas;
    this.#looked = this.#screen
      ? { x: across / canvas.width, y: down / canvas.height }
      : { x: across, y: down };
  }

  // Moves the picture, where it is larger than its place, so that where the
  // user last pointed is in sight with some room below it.
  reveal() {
    const looked = this.#looked;
    const { height } = this.#content.getBoundingClientRect();
    const lowest = height - Math.min(KEYBOARD_MARGIN, height / 3);
    if (this.#screen) {
      if (!looked || !this.#view) {
        return;
      }
      const y = this.#view.y + looked.y * this.#view.height;
      this.zoom(1, { x: 0, y: 0 }, { x: 0, y: Math.min(0, lowest - y) });
      return;
    }
    this.slide({
      x: 0,
      y: looked ? Math.min(0, lowest - (looked.y + this.#slide.y)) : 0,
    });
  }

  // Moves a window larger than its place by as much as is out of sight
  // there. Returns the movement left over.
  slide({ x, y }) {
    if (this.#screen) {
      return { x, y };
    }
    const box = this.#content.getBoundingClientRect();
    const before = this.#slide;
    this.#slide = {
      x: slideAlong(before.x + x, this.#body.width / this.#scale, box.width),
      y: slideAlong(before.y + y, this.#body.height / this.#scale, box.height),
    };
    this.#placePicture();
    return {
      x: x - (this.#slide.x - before.x),
      y: y - (this.#slide.y - before.y),
    };
  }

  // The window itself fills the content; menus reach past it.
  #placePicture() {
    const scale = this.#scale;
    Object.assign(this.#canvas.style, {
      width: `${this.#canvas.width / scale}px`,
      height: `${this.#canvas.height / scale}px`,
      left: `${this.#slide.x - this.#body.left / scale}px`,
      top: `${this.#slide.y - this.#body.top / scale}px`,
    });
  }

  summary() {
    const oldest = this.#timing.values().next().value?.queued;
    const decoder = this.#decoder
      ? `${this.#decoder.state} ${this.#acceleration} ${this.#codec}, ${this.#decoder.decodeQueueSize} queued`
      : "none";
    return `${this.#pictures} pictures, the last ${ago(this.#pictured)}, ${this.#canvas.width}x${this.#canvas.height}, video ${this.#videosShown} of ${this.#videos} frames shown, ${this.#timing.size} waiting${oldest ? ` since ${ago(oldest)}` : ""}, decoder ${decoder}`;
  }

  checkVideo() {
    const oldest = this.#timing.values().next().value?.queued;
    if (
      this.#timing.size < HUNG_FRAMES ||
      performance.now() - oldest < HUNG_MS
    ) {
      return;
    }
    const reason = `the decoder hangs: ${this.summary()}`;
    if (this.#decoder && this.#decoder.state !== "closed") {
      this.#decoder.close();
    }
    this.#decoderStopped(reason);
  }

  // The size to ask for the machine's screen, in this device's pixels.
  wanted() {
    if (!this.#screen) {
      return null;
    }
    const rect = this.#content.getBoundingClientRect();
    const scale = (window.devicePixelRatio || 1) * this.#zoom;
    return {
      width: Math.max(1, Math.round(rect.width * scale)),
      height: Math.max(1, Math.round(rect.height * scale)),
    };
  }

  // Zooms the screen by `factor` about `at` (in the content), moving it
  // along by `shift`. Zoomed all the way out, it fits the content.
  zoom(factor, at, shift) {
    if (!this.#screen || !this.#view || !Number.isFinite(factor)) {
      return;
    }
    const zoom = Math.min(MOST_ZOOM, Math.max(1, this.#zoom * factor));
    const change = zoom / this.#zoom;
    this.#zoom = zoom;
    const view = this.#view;
    this.#fit({
      x: at.x - (at.x - view.x) * change + shift.x,
      y: at.y - (at.y - view.y) * change + shift.y,
    });
  }

  // Places the screen's picture: as large as it fits at zoom 1, centred,
  // and when zoomed in never leaving a gap it could fill.
  #fit(at = null) {
    const box = this.#content.getBoundingClientRect();
    const canvas = this.#canvas;
    if (!box.width || !box.height || canvas.width <= 1) {
      return;
    }
    const fits = Math.min(box.width / canvas.width, box.height / canvas.height);
    const width = canvas.width * fits * this.#zoom;
    const height = canvas.height * fits * this.#zoom;
    // Keep a zoomed picture where it was, unless asked for a place.
    let wanted = { x: -Infinity, y: -Infinity };
    if (at) {
      wanted = at;
    } else if (this.#view && this.#zoom > 1) {
      wanted = this.#view;
    }
    const x = placeAlong(wanted.x, width, box.width);
    const y = placeAlong(wanted.y, height, box.height);
    this.#view = { x, y, width, height };
    Object.assign(canvas.style, {
      left: `${x}px`,
      top: `${y}px`,
      width: `${width}px`,
      height: `${height}px`,
    });
  }

  // The window's own area in the page, below its bar.
  content() {
    const page = this.element.parentElement.getBoundingClientRect();
    const rect = this.#content.getBoundingClientRect();
    return {
      left: rect.left - page.left,
      top: rect.top - page.top,
      width: rect.width,
      height: rect.height,
    };
  }

  // A point of the page in the window's logical pixels, when it is over
  // the window (or anywhere, with `anywhere`).
  point(at, anywhere = false) {
    const box = this.content();
    const across = at.x - box.left;
    const down = at.y - box.top;
    if (
      !anywhere &&
      (across < 0 || down < 0 || across >= box.width || down >= box.height)
    ) {
      return null;
    }
    const view = this.#view;
    if (this.#screen && view) {
      // Beside a window's picture is nothing of it.
      if (
        this.#mirrored &&
        !anywhere &&
        (across < view.x ||
          down < view.y ||
          across >= view.x + view.width ||
          down >= view.y + view.height)
      ) {
        return null;
      }
      // The pointer is in the picture's pixels.
      return {
        across: pixelAt(across, view.x, view.width, this.#canvas.width),
        down: pixelAt(down, view.y, view.height, this.#canvas.height),
      };
    } else {
      return { across: across - this.#slide.x, down: down - this.#slide.y };
    }
  }

  // Scale the previous screen image to fit until the new image replaces it.
  #resize({ width, height }) {
    const canvas = this.#canvas;
    if (canvas.width === width && canvas.height === height) {
      return;
    }
    let before = null;
    if (this.#screen && canvas.width > 1) {
      before = document.createElement("canvas");
      before.width = canvas.width;
      before.height = canvas.height;
      before.getContext("2d").drawImage(canvas, 0, 0);
    }
    canvas.width = width;
    canvas.height = height;
    if (before) {
      this.#context.drawImage(before, 0, 0, width, height);
    }
    this.#covers = [];
    if (this.#screen) {
      this.#fit();
    }
  }

  picture(event, client) {
    this.#resize(event);
    for (const area of event.dirty) {
      const pixels = client.pixels(this.#id, area);
      if (!pixels) {
        continue;
      }
      const image = new ImageData(pixels, area.width, area.height);
      this.#context.putImageData(image, area.left, area.top);
      // A frame still being decoded is older than this.
      if (this.#timing.size) {
        this.#covers.push({ frame: this.#frames, image, area });
      }
    }
    this.#pictures++;
    this.#pictured = performance.now();
    if (this.#screen) {
      this.#fit();
      this.#desk.drawn(this.#id, event.serial);
      return;
    }
    const before = this.#body;
    if (event.scale > 0) {
      this.#scale = event.scale;
    }
    if (event.body?.width) {
      this.#body = event.body;
    }
    // The window took another size: what was pointed at stays in sight.
    if (
      before.width !== this.#body.width ||
      before.height !== this.#body.height
    ) {
      this.reveal();
    } else {
      this.#placePicture();
    }
  }

  cursor(image) {
    if (image && typeof image === "object") {
      const canvas = document.createElement("canvas");
      canvas.width = image.width;
      canvas.height = image.height;
      canvas
        .getContext("2d")
        .putImageData(
          new ImageData(image.pixels, image.width, image.height),
          0,
          0,
        );
      const scale = image.scale > 0 ? image.scale : 1;
      const url = canvas.toDataURL();
      const hotspot = [image.hotspot[0] / scale, image.hotspot[1] / scale];
      this.cursorImage = {
        url,
        width: image.width / scale,
        height: image.height / scale,
        hotspot,
      };
      this.#content.style.cursor = `url(${url}) ${Math.round(image.hotspot[0])} ${Math.round(image.hotspot[1])}, default`;
    } else {
      this.cursorImage = image;
      this.#content.style.cursor = image === "hidden" ? "none" : "default";
    }
  }

  // One H.264 frame for the area of the picture that plays video.
  video(event, preference) {
    if (event.key) {
      const codec = codecOf(event.data);
      if (
        codec &&
        (codec !== this.#codec ||
          !this.#decoder ||
          preference !== this.#preference)
      ) {
        this.#codec = codec;
        this.#makeDecoder(preference);
      }
    }
    if (!this.#decoder || (this.#waitingForKey && !event.key)) {
      return;
    }
    if (this.#decoder.decodeQueueSize > 8) {
      // Falling behind: start again from a key frame.
      this.#waitingForKey = true;
      this.#desk.lost(this.#id, "the decoder falls behind");
      return;
    }
    this.#waitingForKey = false;
    // The first video frame at the new size can arrive before its tiles.
    this.#resize(event);
    this.#videos++;
    const timestamp = ++this.#frames * 1000;
    this.#timing.set(timestamp, {
      area: event.area,
      width: event.width,
      height: event.height,
      queued: performance.now(),
    });
    try {
      this.#decoder.decode(
        new EncodedVideoChunk({
          type: event.key ? "key" : "delta",
          timestamp,
          data: event.data,
        }),
      );
    } catch (error) {
      this.#lose(`a frame was refused: ${error?.message ?? error}`);
    }
  }

  #makeDecoder(preference) {
    if (this.#decoder && this.#decoder.state !== "closed") {
      this.#decoder.close();
    }
    this.#preference = preference;
    this.#acceleration = chooseAcceleration(preference);
    this.#decodeTimes = [];
    this.#decoder = new VideoDecoder({
      output: (frame) => {
        this.#shown = true;
        this.#videosShown++;
        decoderFailures = 0;
        const timing = this.#timing.get(frame.timestamp);
        this.#timing.delete(frame.timestamp);
        if (timing) {
          const { area, width, height } = timing;
          // Skip frames whose dimensions no longer match the canvas.
          if (width === this.#canvas.width && height === this.#canvas.height) {
            this.#context.drawImage(
              frame,
              0,
              0,
              area.width,
              area.height,
              area.left,
              area.top,
              area.width,
              area.height,
            );
          }
          this.#cover(frame.timestamp / 1000);
          this.#measure(performance.now() - timing.queued);
        }
        frame.close();
      },
      error: (error) => {
        journal.note(
          `the ${this.#acceleration} decoder failed: ${error?.message ?? error}`,
        );
        this.#decoderStopped("its decoder failed");
      },
    });
    this.#shown = false;
    this.#decoder.configure({
      codec: this.#codec,
      optimizeForLatency: true,
      hardwareAcceleration: this.#acceleration,
    });
    this.#waitingForKey = true;
  }

  // Exact pixels that came after frame `number` go over it again. Those no
  // older frame is still to come for are done.
  #cover(number) {
    for (const { frame, image, area } of this.#covers) {
      if (frame >= number) {
        this.#context.putImageData(image, area.left, area.top);
      }
    }
    const oldest = this.#timing.size
      ? this.#timing.keys().next().value / 1000
      : Infinity;
    this.#covers = this.#covers.filter(({ frame }) => frame >= oldest);
  }

  // With "auto", each decoder is timed on its first frames, and the
  // faster one is kept for this device (software decoding can be faster).
  #measure(milliseconds) {
    // Without a second decoder there is nothing to compare.
    if (!SUPPORTED["prefer-hardware"] || !SUPPORTED["prefer-software"]) {
      return;
    }
    if (this.#preference !== "auto" || this.#decodeTimes.length >= 60) {
      return;
    }
    this.#decodeTimes.push(milliseconds);
    if (this.#decodeTimes.length < 60) {
      return;
    }
    const sorted = [...this.#decodeTimes].sort(
      (first, second) => first - second,
    );
    if (recordDecoder(this.#acceleration, sorted[30])) {
      this.#makeDecoder("auto");
      this.#desk.lost(this.#id, "to time the other decoder");
    }
  }

  // A new connection: pictures and video start over.
  restart() {
    this.told = "";
    if (this.#decoder && this.#decoder.state !== "closed") {
      this.#decoder.close();
    }
    this.#decoder = null;
    this.#waitingForKey = true;
    this.#timing.clear();
    this.#covers = [];
  }

  restartVideo() {
    if (this.#decoder && this.#decoder.state !== "closed") {
      this.#decoder.close();
    }
    this.#lose("another decoder was chosen");
  }

  // The decoder failed or hangs. One that never showed a frame is given up.
  #decoderStopped(reason) {
    if (!this.#shown && playsVideo()) {
      decoderFailed(this.#acceleration);
      if (!playsVideo()) {
        journal.note(`video stops: ${reason}`);
        this.#decoder = null;
        this.#timing.clear();
        this.#covers = [];
        this.#desk.videoFailed();
        return;
      }
    }
    this.#lose(reason);
  }

  #lose(reason) {
    this.#timing.clear();
    this.#covers = [];
    this.#decoder = null;
    this.#waitingForKey = true;
    this.#desk.lost(this.#id, reason);
  }

  close() {
    try {
      if (this.#decoder?.state !== "closed") {
        this.#decoder?.close();
      }
    } catch {}
    this.element.remove();
  }
}

// The codec string of an Annex B key frame, from its sequence parameter set.
function codecOf(bytes) {
  for (let at = 0; at + 4 < bytes.length; at++) {
    const header = afterStartCode(bytes, at);
    if (header < 0 || (bytes[header] & 0x1f) !== 7) {
      continue;
    }
    const profile = hexByte(bytes[header + 1]);
    const constraints = hexByte(bytes[header + 2]);
    const level = hexByte(bytes[header + 3]);
    return `avc1.${profile}${constraints}${level}`;
  }
  return null;
}

// Where the unit after an Annex B start code at `at` begins, or -1 when no
// start code is there. Start codes are 00 00 01 or 00 00 00 01.
function afterStartCode(bytes, at) {
  if (bytes[at] !== 0 || bytes[at + 1] !== 0) {
    return -1;
  } else if (bytes[at + 2] === 1) {
    return at + 3;
  } else if (bytes[at + 2] === 0 && bytes[at + 3] === 1) {
    return at + 4;
  } else {
    return -1;
  }
}

// A byte as two upper-case hexadecimal digits.
function hexByte(value) {
  return value.toString(16).padStart(2, "0").toUpperCase();
}

const DECODER = "tileception-handoff-decoder";
// The decoders this browser has for Tileception's H.264 (OpenH264 makes
// Constrained Baseline).
const SUPPORTED = { "prefer-hardware": true, "prefer-software": true };

async function probeDecoders() {
  for (const acceleration of Object.keys(SUPPORTED)) {
    try {
      const { supported } = await VideoDecoder.isConfigSupported({
        codec: "avc1.42C01F",
        hardwareAcceleration: acceleration,
        optimizeForLatency: true,
      });
      SUPPORTED[acceleration] = Boolean(supported);
    } catch {
      SUPPORTED[acceleration] = false;
    }
  }
}

// Which decoder to use: the chosen one, or with "auto" the one not timed
// yet, then the quicker of the two. One the browser lacks is never chosen.
function chooseAcceleration(preference) {
  const hardware = SUPPORTED["prefer-hardware"];
  const software = SUPPORTED["prefer-software"];
  if (!hardware) {
    return "prefer-software";
  } else if (!software) {
    return "prefer-hardware";
  } else if (preference === "hardware") {
    return "prefer-hardware";
  } else if (preference === "software") {
    return "prefer-software";
  }
  let timed = {};
  try {
    timed = JSON.parse(localStorage.getItem(DECODER) ?? "{}");
  } catch {}
  const hardwareTime = timed["prefer-hardware"];
  const softwareTime = timed["prefer-software"];
  if (hardwareTime == null) {
    return "prefer-hardware";
  } else if (softwareTime == null) {
    return "prefer-software";
  } else if (softwareTime < hardwareTime) {
    return "prefer-software";
  } else {
    return "prefer-hardware";
  }
}

// Whether this browser has a decoder for the machine's video.
function playsVideo() {
  return SUPPORTED["prefer-hardware"] || SUPPORTED["prefer-software"];
}

// How often the last decoder may fail in a row before its first frame.
const LAST_DECODER_TRIES = 3;
let decoderFailures = 0;

// A decoder that failed before its first frame is not used again here. The
// only one left gets a few tries, as without it there is no video.
function decoderFailed(acceleration) {
  if (!SUPPORTED["prefer-hardware"] || !SUPPORTED["prefer-software"]) {
    decoderFailures++;
    if (decoderFailures < LAST_DECODER_TRIES) {
      return;
    }
  }
  SUPPORTED[acceleration] = false;
}

// Keeps a decoder's median time; true when the other one is still to be
// timed.
function recordDecoder(acceleration, median) {
  let timed = {};
  try {
    timed = JSON.parse(localStorage.getItem(DECODER) ?? "{}");
  } catch {}
  const first =
    timed["prefer-hardware"] == null || timed["prefer-software"] == null;
  timed[acceleration] = median;
  try {
    localStorage.setItem(DECODER, JSON.stringify(timed));
  } catch {}
  return (
    first &&
    (timed["prefer-hardware"] == null || timed["prefer-software"] == null)
  );
}
