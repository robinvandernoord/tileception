// The browser handoff client: the connection to a Tileception machine and
// the windows it shares, behind the small API that ui.js uses (see
// README.md). The protocol itself (handshake, messages, pictures) runs in
// wasm, built from Tileception's own code; this file owns the stream, the
// screen and input.

import init, { Connection, certificateHashes, cleanCode, protocolVersion } from "./pkg/tileception_handoff_web.js";
import { codeOf, typed } from "./keys.js";

const PORT = 24850;
const PATH = "/handoff";
const STORE = "tileception-handoff-machines";
const OPTIONS = "tileception-handoff-options";
const OPENING_MS = 8000;
const PING_MS = 2000;
// Linux input button codes.
const BUTTONS = [0x110, 0x112, 0x111, 0x113, 0x114];
// What this browser can do beyond the protocol's basics: H.264.
const VIDEO = 1;
const TEXT_TYPES = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "TEXT", "STRING"];
const LARGEST_PASTE = 4 * 1024 * 1024;
// How long a paste key waits for the browser's paste, in milliseconds.
const PASTE_WAIT = 300;

// Ctrl+V, Ctrl+Shift+V (terminals) and Shift+Insert paste.
function isPasteKey(event) {
  return (event.ctrlKey && event.code === "KeyV") || (event.shiftKey && !event.ctrlKey && event.code === "Insert");
}

// What a browser is called on the machine: its brand and system.
export function browserName() {
  const data = navigator.userAgentData;
  const brands = (data?.brands ?? []).map((entry) => entry.brand).filter((brand) => !/Not.?A.?Brand|Chromium/i.test(brand));
  const brand = brands[0] ?? (/Firefox\//.test(navigator.userAgent) ? "Firefox" : /Chrome\//.test(navigator.userAgent) ? "Chrome" : "A browser");
  const platform = data?.platform || (/Android/.test(navigator.userAgent) ? "Android" : /Linux/.test(navigator.userAgent) ? "Linux" : "");
  return platform ? `${brand} on ${platform}` : brand;
}

const toBase64 = (bytes) => btoa(String.fromCharCode(...bytes));
const fromBase64 = (text) => Uint8Array.from(atob(text), (letter) => letter.charCodeAt(0));

// "host", "host:port", "[v6]:port" or a bare IPv6 address, as a URL's host
// and port.
function hostPort(address) {
  const text = address.trim().replace(/^https?:\/\//, "").replace(/\/.*$/, "");
  const bracketed = text.match(/^\[([^\]]+)\](?::(\d+))?$/);
  if (bracketed) return { host: `[${bracketed[1]}]`, port: Number(bracketed[2] ?? PORT) };
  if ((text.match(/:/g) ?? []).length > 1) return { host: `[${text}]`, port: PORT };
  const [host, port] = text.split(":");
  return { host, port: Number(port ?? PORT) };
}

function sameAddress(first, second) {
  const one = hostPort(first);
  const two = hostPort(second);
  return one.host.toLowerCase() === two.host.toLowerCase() && one.port === two.port;
}

// A private address: Firefox refuses WebTransport to these from a public
// page (Mozilla bug 2093779).
function isPrivate(host) {
  return /^(10\.|127\.|192\.168\.|172\.(1[6-9]|2\d|3[01])\.|100\.(6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.|\[f[cd]|\[fe80|.*\.local$)/i.test(host);
}

export class Client extends EventTarget {
  state = "idle";
  machine = null;
  latency = null;

  #link = null;
  #desk = null;
  #options = { decoder: "auto", touch: "direct" };
  #closing = false;
  #reconnects = 0;

  constructor() {
    super();
    try {
      Object.assign(this.#options, JSON.parse(localStorage.getItem(OPTIONS) ?? "{}"));
    } catch {}
    this.ready = this.#load();
    document.addEventListener("visibilitychange", () => this.#visible());
  }

  async #load() {
    const missing = [
      !window.isSecureContext && "a secure page",
      !("WebTransport" in window) && "WebTransport",
      !("VideoDecoder" in window) && "WebCodecs",
    ].filter(Boolean);
    if (missing.length) {
      const firefoxAndroid = /Android/.test(navigator.userAgent) && /Firefox/.test(navigator.userAgent);
      throw new Error(
        firefoxAndroid
          ? "Firefox on Android cannot show video from your machine. Use Chrome, Edge, Vivaldi or another Chromium browser."
          : `This browser lacks ${missing.join(" and ")}. Use a recent Chrome, Edge or Vivaldi.`,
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
      .map(({ id, name, address, lastUsed }) => ({ id, name, address, lastUsed }));
  }

  forget(id) {
    const saved = this.#saved();
    const record = saved.find((machine) => machine.id === id) ?? null;
    this.#save(saved.filter((machine) => machine.id !== id));
    return record;
  }

  restore(record) {
    if (!record) return;
    this.#save([...this.#saved().filter((machine) => machine.id !== record.id), record]);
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
    this.state = state;
    this.dispatchEvent(new CustomEvent("state", { detail: { state, machine: this.machine, error } }));
  }

  toast(text) {
    this.dispatchEvent(new CustomEvent("toast", { detail: { text } }));
  }

  connect(address) {
    if (!address?.trim()) return;
    this.#reconnects = 0;
    const record = this.#saved().find((machine) => sameAddress(machine.address, address));
    this.machine = record
      ? { id: record.id, name: record.name, address: record.address }
      : { id: null, name: address.trim(), address: address.trim() };
    this.#open(address.trim(), record).catch(() => {});
  }

  enterCode(code) {
    if (this.state !== "code" || !this.#link) return;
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
    this.#reconnects = Infinity;
    this.#close();
    this.machine = null;
    this.#state("idle");
  }

  pasteText(text) {
    if (this.state !== "linked") return;
    this.#desk?.offer(text);
  }

  showKeyboard() {
    this.#desk?.showKeyboard();
  }

  // Sends one message; false once the connection is gone.
  send(message) {
    const link = this.#link;
    if (!link?.connection.open) return false;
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
    if (!link?.connection.open) return;
    link.connection.data(request, bytes);
    this.#flush();
  }

  async #open(address, record) {
    this.#close();
    this.#closing = false;
    this.#state("connecting");
    const { host, port } = hostPort(address);
    const hashes = Array.from(certificateHashes(Date.now() / 1000), (value) => ({ algorithm: "sha-256", value }));
    let transport;
    try {
      transport = new WebTransport(`https://${host}:${port}${PATH}`, { serverCertificateHashes: hashes });
    } catch {
      this.#state("error", `${address} is not an address this browser can reach.`);
      return;
    }
    const connection = record
      ? Connection.connect(fromBase64(record.client), fromBase64(record.secret), browserName(), VIDEO)
      : Connection.pair(browserName());
    const link = { transport, connection, writer: null, record, address, ping: null };
    this.#link = link;
    const timeout = new Promise((_, reject) => setTimeout(() => reject(new Error("timeout")), OPENING_MS));
    try {
      await Promise.race([transport.ready, timeout]);
      const stream = await transport.createBidirectionalStream();
      link.writer = stream.writable.getWriter();
      this.#flush();
      this.#read(link, stream.readable.getReader());
    } catch {
      if (this.#link !== link) return;
      this.#close();
      const firefox = /Firefox\//.test(navigator.userAgent) && isPrivate(host);
      this.#state(
        "error",
        firefox
          ? "Firefox blocks connections from this page to addresses on your local network (Mozilla bug 2093779). Use your machine's IPv6 address, or a Chromium browser such as Chrome, Edge or Vivaldi."
          : `No answer from ${address}. Check the address, that Tileception runs there with browsers allowed in Settings, Sharing, and that its firewall lets UDP port ${port} in. If your browser asked for access to your local network, allow it.`,
      );
      return;
    }
    transport.closed.then(
      () => this.#ended(link),
      () => this.#ended(link),
    );
  }

  async #read(link, reader) {
    for (;;) {
      let chunk;
      try {
        chunk = await reader.read();
      } catch {
        break;
      }
      if (chunk.done || this.#link !== link) break;
      let events;
      try {
        events = link.connection.receive(chunk.value);
      } catch (error) {
        this.#fail(error);
        return;
      }
      for (const event of events) this.#event(link, event);
      this.#flush();
    }
    this.#ended(link);
  }

  #flush() {
    const link = this.#link;
    if (!link?.writer) return;
    const bytes = link.connection.output();
    if (bytes.length) link.writer.write(bytes).catch(() => {});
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
        this.#save([...this.#saved().filter((machine) => machine.id !== record.id && !sameAddress(machine.address, record.address)), record]);
        this.machine = { id: record.id, name: record.name, address: record.address };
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
            `${event.name} runs a different Tileception version (handoff protocol ${event.protocol}, this page ${protocolVersion()}). Update Tileception there, or wait for this page to catch up after a release.`,
          );
          return;
        }
        this.#reconnects = 0;
        this.machine = { id: event.machine, name: event.name, address: link.address };
        this.#touch(event.machine, event.name);
        this.#state("connected");
        // A browser has no edges to choose: only the machine's user places it.
        this.send("Arranged");
        this.#desk?.connected(event.name);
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
    if (this.#link !== link) return;
    try {
      link.connection.ping();
      this.#flush();
    } catch {}
    // The round trip, as QUIC measures it.
    link.transport
      .getStats?.()
      .then((stats) => {
        const ms = stats?.smoothedRtt;
        if (this.#link !== link || typeof ms !== "number") return;
        this.latency = Math.round(ms * 10) / 10;
        this.dispatchEvent(new CustomEvent("latency", { detail: { ms: this.latency } }));
      })
      .catch(() => {});
  }

  #message(message) {
    const name = typeof message === "string" ? message : Object.keys(message)[0];
    const body = typeof message === "string" ? {} : message[name];
    if (name === "Placed") {
      this.#state("linked");
      this.#desk?.placed(body.side);
      return;
    }
    if (name === "Dismissed") {
      this.#state("connected");
      this.#desk?.dismissed();
      return;
    }
    this.#desk?.message(name, body);
  }

  #fail(error) {
    const link = this.#link;
    const reason = String(error?.message ?? error);
    this.#close();
    const name = this.machine?.name ?? "The machine";
    if (reason === "wrong code" || (link && !link.record && this.state === "pairing")) {
      this.#state("error", "That code did not match. Connect again for a new code.");
    } else if (reason === "refused" && link?.record) {
      this.#state("error", `${name} does not know this browser any more. Forget it under Your machines and connect again to pair.`);
    } else {
      this.#state("error", `${name}: ${reason}.`);
    }
  }

  // The stream or session ended.
  #ended(link) {
    if (this.#link !== link || link.paired) return;
    const was = this.state;
    this.#close();
    if (this.#closing) return;
    if (was === "pairing" || was === "code") {
      this.#state("error", was === "pairing" ? "That code did not match. Connect again for a new code." : `${this.machine?.name ?? "The machine"} stopped waiting for the code. Connect again for a new one.`);
      return;
    }
    if (was === "connecting" && link.record) {
      this.#state("error", `${this.machine?.name ?? "The machine"} does not know this browser any more, or does not allow browsers now. Forget it under Your machines and connect again to pair.`);
      return;
    }
    if ((was === "linked" || was === "connected") && this.#reconnects < 3 && document.visibilityState === "visible") {
      this.#reconnects++;
      this.toast("The connection was lost. Connecting again...");
      setTimeout(() => this.#reopen(), 500 * this.#reconnects);
      return;
    }
    this.#state("error", `The connection to ${this.machine?.name ?? "the machine"} was lost.`);
  }

  #reopen() {
    const record = this.#saved().find((machine) => machine.id === this.machine?.id);
    if (record) this.#open(record.address, record).catch(() => {});
  }

  // After the tab was hidden, its connection may have been dropped.
  #visible() {
    if (document.visibilityState !== "visible") return;
    if (this.state === "error" && this.machine?.id && this.#reconnects !== Infinity) {
      this.#reconnects = 0;
      this.#reopen();
    }
  }

  #close() {
    const link = this.#link;
    this.#link = null;
    if (!link) return;
    this.#closing = true;
    clearInterval(link.ping);
    this.#desk?.disconnected();
    try {
      link.writer?.close().catch(() => {});
    } catch {}
    try {
      link.transport.close();
    } catch {}
    try {
      link.connection.free();
    } catch {}
    this.#closing = false;
    this.latency = null;
  }

  pixels(window, area) {
    return this.#link?.connection.pixels(window, area.left, area.top, area.width, area.height);
  }
}

// The screen of this device as the machine sees it: shared windows side by
// side, the machine's pointer while it is here, and input to the windows.
class Desk {
  #element;
  #client;
  #windows = new Map();
  #order = [];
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
  #touch = null;

  constructor(element, client) {
    this.#element = element;
    this.#client = client;
    element.classList.add("handoff-desk");
    this.#pointer = document.createElement("div");
    this.#pointer.className = "handoff-pointer";
    this.#pointer.hidden = true;
    element.append(this.#pointer);
    this.#keyboard = document.createElement("textarea");
    this.#keyboard.className = "handoff-keyboard";
    this.#keyboard.setAttribute("aria-label", "Type into the focused window");
    this.#keyboard.autocapitalize = "off";
    this.#keyboard.spellcheck = false;
    element.append(this.#keyboard);
    this.#keyboard.addEventListener("input", () => this.#typedText());
    // Pasting here offers the text to the machine, as Paste to machine does.
    this.#keyboard.addEventListener("paste", (event) => {
      // A paste key's paste is #paste's.
      if (this.#pasting) return;
      event.preventDefault();
      const text = event.clipboardData?.getData("text/plain");
      if (text && this.#linked) this.offer(text);
    });
    this.#resize = new ResizeObserver(() => this.#layout());
    this.#resize.observe(element);
    // A paste key lets the browser paste first: what this device copied
    // becomes the machine's clipboard, and then the key reaches the window.
    document.addEventListener("paste", (event) => this.#paste(event));
    document.addEventListener("keydown", (event) => this.#key(event, true));
    document.addEventListener("keyup", (event) => this.#key(event, false));
    window.addEventListener("blur", () => this.#releaseKeys());
  }

  get #linked() {
    return this.#client.state === "linked";
  }

  connected() {
    this.#edge = null;
  }

  dismissed() {
    this.#edge = null;
    this.#clear();
  }

  disconnected() {
    this.#edge = null;
    this.#here = false;
    this.#pointer.hidden = true;
    this.#clear();
  }

  #clear() {
    for (const window of this.#windows.values()) window.close();
    this.#windows.clear();
    this.#order = [];
    this.#hovered = this.#pressed = this.#focused = null;
    this.#count();
  }

  // The machine placed this device at `side` of its screen: it is at the
  // opposite edge here.
  placed(side) {
    this.#edge = { Left: "right", Right: "left", Top: "bottom", Bottom: "top" }[side] ?? "left";
    this.#tellSize();
    this.#count();
  }

  optionChanged(name) {
    if (name === "decoder") for (const window of this.#windows.values()) window.restartVideo();
  }

  // A window's video cannot go on: the machine sends a key frame next.
  lost(id) {
    this.#client.send({ WindowVideoLost: { window: id } });
  }

  #size() {
    const rect = this.#element.getBoundingClientRect();
    return { width: Math.max(1, Math.round(rect.width)), height: Math.max(1, Math.round(rect.height)) };
  }

  #tellSize() {
    const { width, height } = this.#size();
    this.#client.send({ ScreenSize: { width, height } });
    const vertical = this.#edge === "left" || this.#edge === "right";
    this.#client.send({ Span: { length: vertical ? height : width } });
  }

  #count() {
    this.#client.dispatchEvent(new CustomEvent("windows", { detail: { count: this.#windows.size } }));
  }

  // Messages about windows and input from the machine.
  message(name, body) {
    switch (name) {
      case "Enter":
        this.#enter(body.along);
        break;
      case "Leave":
        this.#away();
        break;
      case "Motion":
        this.#motion(body.right, body.down);
        break;
      case "Button":
        this.#button(body.button, body.pressed);
        break;
      case "Scroll":
        if (this.#here) this.#scrollAt(this.#pointerAt(), body);
        break;
      case "Key":
        this.#keyTo(body.key, body.pressed);
        break;
      case "CarriedModifiers":
        for (const key of body.keys) this.#keyTo(key, true);
        break;
      case "WindowShown":
        this.#shown(body);
        break;
      case "WindowInfo":
        this.#windows.get(body.window)?.info(body.title, body.app_id);
        break;
      case "WindowGone":
        this.#gone(body.window);
        break;
      case "WindowsResumed":
        for (const resumed of body.windows) {
          if (!this.#windows.has(resumed.window)) this.#shown({ ...resumed, width: 0, height: 0, button: 0, float: false });
        }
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
        this.#client.toast("Sharing goes on.");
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
        this.#windows.get(event.window)?.video(event, this.#client.option("decoder"));
        break;
      case "videolost":
        this.#client.send({ WindowVideoLost: { window: event.window } });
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
    const window = new SharedWindow(body, this);
    this.#windows.set(body.window, window);
    this.#order.push(body.window);
    this.#element.append(window.element);
    this.#layout();
    this.#focus(body.window);
    this.#count();
  }

  #gone(id) {
    const window = this.#windows.get(id);
    if (!window) return;
    window.close();
    this.#windows.delete(id);
    this.#order = this.#order.filter((other) => other !== id);
    if (this.#hovered === id) this.#hovered = null;
    if (this.#pressed?.window === id) this.#pressed = null;
    if (this.#focused === id) this.#focused = null;
    this.#layout();
    this.#count();
  }

  // Windows share the page side by side, each as wide as its share.
  #layout() {
    const { width, height } = this.#size();
    const count = this.#order.length;
    if (this.#edge) this.#tellSize();
    if (!count) return;
    const gap = 8;
    // Windows start below the page's settings button (desk.css).
    const top = parseFloat(getComputedStyle(this.#element).paddingTop) || gap;
    const share = (width - gap * (count + 1)) / count;
    this.#order.forEach((id, index) => {
      const window = this.#windows.get(id);
      const box = { left: gap + index * (share + gap), top, width: share, height: height - top - gap };
      window.place(box);
      const content = window.content();
      const room = { left: -Math.round(content.left), top: -Math.round(content.top), width, height };
      this.#client.send({
        WindowSize: { window: id, width: Math.max(1, Math.round(content.width)), height: Math.max(1, Math.round(content.height)), room },
      });
    });
  }

  close(id) {
    this.#client.send({ WindowClose: { window: id } });
  }

  sendBack(id) {
    this.#client.send({ WindowBack: { window: id, grab: [0.5, 0.5], button: 0 } });
    this.#gone(id);
  }

  #focus(id) {
    if (this.#focused === id) return;
    if (this.#focused != null) this.#client.send({ WindowFocus: { window: this.#focused, focused: false } });
    this.#focused = id;
    for (const [other, window] of this.#windows) window.focused(other === id);
    if (id != null) this.#client.send({ WindowFocus: { window: id, focused: true } });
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
    if (!this.#here) return;
    this.#here = false;
    this.#drawPointer();
    if (this.#hovered != null) this.#client.send({ WindowLeave: { window: this.#hovered } });
    this.#hovered = null;
    if (this.#pressed) {
      for (const button of this.#pressed.buttons) {
        this.#client.send({ WindowButton: { window: this.#pressed.window, button, pressed: false } });
      }
      this.#pressed = null;
    }
  }

  #pointerAt() {
    return { x: Number(this.#pointer.dataset.x), y: Number(this.#pointer.dataset.y) };
  }

  #motion(right, down) {
    if (!this.#here) return;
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
    if (back && !this.#pressed) {
      this.#client.send({ Return: { along: Math.min(1, Math.max(0, back.along)) } });
      this.#away();
      return;
    }
    at.x = Math.min(width - 1, Math.max(0, at.x));
    at.y = Math.min(height - 1, Math.max(0, at.y));
    this.#pointer.dataset.x = at.x;
    this.#pointer.dataset.y = at.y;
    this.#drawPointer();
    this.#hover(at);
  }

  #drawPointer() {
    const pointer = this.#pointer;
    pointer.hidden = !this.#here;
    if (!this.#here) return;
    const image = this.#hovered != null ? this.#windows.get(this.#hovered)?.cursorImage : null;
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
    for (const id of this.#order) {
      const point = this.#windows.get(id).point(at);
      if (point) return { id, ...point };
    }
    return null;
  }

  #hover(at) {
    const pressed = this.#pressed?.window;
    const under = this.#under(at);
    const target = pressed ?? under?.id ?? null;
    if (this.#hovered !== target) {
      if (this.#hovered != null) this.#client.send({ WindowLeave: { window: this.#hovered } });
      this.#hovered = target;
      this.#drawPointer();
    }
    if (target == null) return;
    const point = this.#windows.get(target).point(at, true);
    if (point) this.#client.send({ WindowPointer: { window: target, across: point.across, down: point.down } });
  }

  #button(button, pressed) {
    if (!this.#here) return;
    this.#buttonAt(this.#pointerAt(), button, pressed);
  }

  #buttonAt(at, button, pressed) {
    if (pressed) {
      const target = this.#pressed?.window ?? this.#under(at)?.id;
      if (target == null) return;
      this.#focus(target);
      this.#pressed = this.#pressed ?? { window: target, buttons: new Set() };
      this.#pressed.buttons.add(button);
      this.#client.send({ WindowButton: { window: target, button, pressed: true } });
    } else if (this.#pressed?.buttons.has(button)) {
      const target = this.#pressed.window;
      this.#pressed.buttons.delete(button);
      if (!this.#pressed.buttons.size) this.#pressed = null;
      this.#client.send({ WindowButton: { window: target, button, pressed: false } });
    }
  }

  #scrollAt(at, scroll) {
    const under = this.#under(at);
    if (under) this.#client.send({ WindowScroll: { window: under.id, scroll } });
  }

  #keyTo(key, pressed) {
    if (this.#focused == null) return;
    this.#client.send({ WindowKey: { window: this.#focused, key, pressed } });
  }

  // --- This device's own input ---

  // Pointer input on a window's picture, from this device's mouse, pen or
  // finger. Touch is a pointer at the finger ("direct") or moves the
  // pointer like a touchpad ("trackpad").
  pointerEvent(event, id) {
    if (!this.#linked) return;
    const at = this.#pagePoint(event);
    if (event.pointerType === "touch" && this.#client.option("touch") === "trackpad") {
      this.#trackpad(event, at);
      return;
    }
    if (event.type === "pointerdown") {
      event.target.setPointerCapture?.(event.pointerId);
      this.#hover(at);
      this.#buttonAt(at, BUTTONS[event.button] ?? BUTTONS[0], true);
    } else if (event.type === "pointerup" || event.type === "pointercancel") {
      this.#buttonAt(at, BUTTONS[event.button] ?? BUTTONS[0], false);
    } else if (event.type === "pointermove") {
      this.#hover(at);
    } else if (event.type === "pointerleave" && !this.#pressed && this.#hovered === id && !this.#here) {
      this.#client.send({ WindowLeave: { window: id } });
      this.#hovered = null;
    }
    event.preventDefault();
  }

  // A finger moves this device's own pointer, drawn like the machine's;
  // a tap clicks.
  #trackpad(event, at) {
    event.preventDefault();
    if (event.type === "pointerdown") {
      this.#touch = { from: at, start: performance.now(), moved: 0 };
      if (!this.#here) {
        this.#here = true;
        this.#pointer.dataset.x = at.x;
        this.#pointer.dataset.y = at.y;
      }
      return;
    }
    if (!this.#touch) return;
    if (event.type === "pointermove") {
      const right = at.x - this.#touch.from.x;
      const down = at.y - this.#touch.from.y;
      this.#touch.from = at;
      this.#touch.moved += Math.abs(right) + Math.abs(down);
      const from = this.#pointerAt();
      const { width, height } = this.#size();
      const to = { x: Math.min(width - 1, Math.max(0, from.x + right * 1.5)), y: Math.min(height - 1, Math.max(0, from.y + down * 1.5)) };
      this.#pointer.dataset.x = to.x;
      this.#pointer.dataset.y = to.y;
      this.#drawPointer();
      this.#hover(to);
    } else if (event.type === "pointerup") {
      const tap = this.#touch.moved < 8 && performance.now() - this.#touch.start < 250;
      this.#touch = null;
      if (tap) {
        const point = this.#pointerAt();
        this.#buttonAt(point, BUTTONS[0], true);
        this.#buttonAt(point, BUTTONS[0], false);
      }
    }
  }

  wheel(event) {
    if (!this.#linked) return;
    event.preventDefault();
    // Pixels for a touchpad, lines for a wheel; one notch is 120 in v120.
    const lines = event.deltaMode === 1;
    const finger = event.deltaMode === 0 && Math.abs(event.deltaY) < 50 && !Number.isInteger(event.deltaY / 100);
    const step = (delta) => (delta ? (lines ? delta * 15 : delta) : null);
    const notches = (delta) => (delta && !finger ? (lines ? delta * 120 : (delta / 100) * 120) : null);
    this.#scrollAt(this.#pagePoint(event), {
      finger,
      horizontal: step(event.deltaX),
      vertical: step(event.deltaY),
      horizontal_v120: notches(event.deltaX),
      vertical_v120: notches(event.deltaY),
    });
  }

  #pagePoint(event) {
    const rect = this.#element.getBoundingClientRect();
    return { x: event.clientX - rect.left, y: event.clientY - rect.top };
  }

  #held = new Set();
  // A paste key waiting for the browser's paste.
  #pasting = null;

  #key(event, pressed) {
    if (!this.#linked || this.#focused == null) return;
    // Typing into the page's own fields (the panel) stays there.
    const target = event.target;
    if (target !== this.#keyboard && target?.closest?.("input, textarea, select, [contenteditable], dialog, [role=dialog]")) return;
    const key = codeOf(event.code);
    if (key == null) return;
    if (pressed && event.repeat) {
      event.preventDefault();
      return;
    }
    // Keys the browser keeps for itself still reach it.
    if (event.code === "F11" || (event.code === "F5" && !event.ctrlKey)) return;
    if (pressed && isPasteKey(event)) {
      // Not prevented, so the browser pastes: #paste sends the key then.
      this.#pasting?.send();
      const pasting = {
        key,
        send: () => {
          clearTimeout(pasting.timer);
          if (this.#pasting !== pasting) return;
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
    if (!pressed && this.#pasting?.key === key) this.#pasting.send();
    if (pressed) this.#held.add(key);
    else if (!this.#held.delete(key)) return;
    this.#keyTo(key, pressed);
  }

  // The paste a paste key started: its text first, then the key.
  #paste(event) {
    const pasting = this.#pasting;
    if (!pasting) return;
    event.preventDefault();
    const text = event.clipboardData?.getData("text/plain");
    if (text) this.offer(text, { quiet: true });
    pasting.send();
  }

  #releaseKeys() {
    for (const key of this.#held) this.#keyTo(key, false);
    this.#held.clear();
  }

  // Text from an on-screen keyboard, which sends no key codes.
  #typedText() {
    const text = this.#keyboard.value;
    this.#keyboard.value = "";
    for (const letter of text) {
      for (const [key, pressed] of typed(letter)) this.#keyTo(key, pressed);
    }
  }

  showKeyboard() {
    if (this.#focused == null) {
      this.#client.toast("Show a window from your machine here first.");
      return;
    }
    this.#keyboard.focus({ preventScroll: true });
  }

  // --- The clipboard ---

  // Offers text as this device's clipboard: the machine fetches it when
  // something there pastes.
  offer(text, { quiet = false } = {}) {
    this.#selection = { version: this.#selection.version + 1, text };
    this.#client.send({ Selection: { target: "Clipboard", version: this.#selection.version, mime_types: TEXT_TYPES } });
    if (!quiet) this.#client.toast("Copied to the machine's clipboard. Paste there as usual.");
  }

  #fetch({ request, target, version, mime_type }) {
    const offered = target === "Clipboard" && version === this.#selection.version && TEXT_TYPES.includes(mime_type);
    if (offered) this.#client.data(request, new TextEncoder().encode(this.#selection.text));
    this.#client.send({ DataEnd: { request, failed: !offered } });
  }

  // The machine copied something: text goes to this device's clipboard.
  #machineSelection({ target, version, mime_types }) {
    if (target !== "Clipboard") return;
    const type = TEXT_TYPES.find((candidate) => mime_types.includes(candidate));
    if (!type) return;
    const request = ++this.#requests;
    this.#fetches.set(request, []);
    this.#client.send({ Fetch: { request, target, version, mime_type: type } });
  }

  #fetched(request, failed) {
    const pieces = this.#fetches.get(request);
    this.#fetches.delete(request);
    if (!pieces || failed) return;
    const size = pieces.reduce((total, piece) => total + piece.length, 0);
    if (size > LARGEST_PASTE) return;
    const bytes = new Uint8Array(size);
    let at = 0;
    for (const piece of pieces) {
      bytes.set(piece, at);
      at += piece.length;
    }
    navigator.clipboard?.writeText(new TextDecoder().decode(bytes)).catch(() => {});
  }
}

// One of the machine's windows: its picture on a canvas, H.264 for the
// part that plays video, and a bar to send it back or close it.
class SharedWindow {
  element;
  cursorImage = null;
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
  #decodeTimes = [];

  constructor({ window, title, app_id: app }, desk) {
    this.#desk = desk;
    this.#id = window;
    this.element = document.createElement("section");
    this.element.className = "handoff-window";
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
    bar.append(back, close);
    this.#content = document.createElement("div");
    this.#content.className = "handoff-window-content";
    this.#canvas = document.createElement("canvas");
    this.#canvas.width = this.#canvas.height = 1;
    this.#context = this.#canvas.getContext("2d");
    this.#content.append(this.#canvas);
    this.element.append(bar, this.#content);
    this.info(title, app);
    for (const type of ["pointerdown", "pointermove", "pointerup", "pointercancel", "pointerleave"]) {
      this.#content.addEventListener(type, (event) => desk.pointerEvent(event, window));
    }
    this.#content.addEventListener("wheel", (event) => desk.wheel(event), { passive: false });
    this.#content.addEventListener("contextmenu", (event) => event.preventDefault());
  }

  info(title, app) {
    this.#title.textContent = title || app || "Window";
    this.element.setAttribute("aria-label", this.#title.textContent);
  }

  focused(focused) {
    this.element.classList.toggle("focused", focused);
  }

  place({ left, top, width, height }) {
    Object.assign(this.element.style, { left: `${left}px`, top: `${top}px`, width: `${width}px`, height: `${height}px` });
  }

  // The window's own area in the page, below its bar.
  content() {
    const page = this.element.parentElement.getBoundingClientRect();
    const rect = this.#content.getBoundingClientRect();
    return { left: rect.left - page.left, top: rect.top - page.top, width: rect.width, height: rect.height };
  }

  // A point of the page in the window's logical pixels, when it is over
  // the window (or anywhere, with `anywhere`).
  point(at, anywhere = false) {
    const box = this.content();
    const across = at.x - box.left;
    const down = at.y - box.top;
    if (!anywhere && (across < 0 || down < 0 || across >= box.width || down >= box.height)) return null;
    return { across, down };
  }

  picture(event, client) {
    const canvas = this.#canvas;
    if (canvas.width !== event.width || canvas.height !== event.height) {
      canvas.width = event.width;
      canvas.height = event.height;
    }
    for (const area of event.dirty) {
      const pixels = client.pixels(this.#id, area);
      if (pixels) this.#context.putImageData(new ImageData(pixels, area.width, area.height), area.left, area.top);
    }
    if (event.scale > 0) this.#scale = event.scale;
    if (event.body?.width) this.#body = event.body;
    // The window itself fills the content; menus reach past it.
    const scale = this.#scale;
    Object.assign(canvas.style, {
      width: `${event.width / scale}px`,
      height: `${event.height / scale}px`,
      left: `${-this.#body.left / scale}px`,
      top: `${-this.#body.top / scale}px`,
    });
  }

  cursor(image) {
    if (image && typeof image === "object") {
      const canvas = document.createElement("canvas");
      canvas.width = image.width;
      canvas.height = image.height;
      canvas.getContext("2d").putImageData(new ImageData(image.pixels, image.width, image.height), 0, 0);
      const scale = image.scale > 0 ? image.scale : 1;
      const url = canvas.toDataURL();
      const hotspot = [image.hotspot[0] / scale, image.hotspot[1] / scale];
      this.cursorImage = { url, width: image.width / scale, height: image.height / scale, hotspot };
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
      if (codec && (codec !== this.#codec || !this.#decoder || preference !== this.#preference)) {
        this.#codec = codec;
        this.#makeDecoder(preference);
      }
    }
    if (!this.#decoder || (this.#waitingForKey && !event.key)) return;
    if (this.#decoder.decodeQueueSize > 8) {
      // Falling behind: start again from a key frame.
      this.#waitingForKey = true;
      this.#desk.lost(this.#id);
      return;
    }
    this.#waitingForKey = false;
    const timestamp = ++this.#frames * 1000;
    this.#timing.set(timestamp, { area: event.area, queued: performance.now() });
    try {
      this.#decoder.decode(new EncodedVideoChunk({ type: event.key ? "key" : "delta", timestamp, data: event.data }));
    } catch {
      this.#lose();
    }
  }

  #makeDecoder(preference) {
    if (this.#decoder && this.#decoder.state !== "closed") this.#decoder.close();
    this.#preference = preference;
    this.#acceleration = chooseAcceleration(preference);
    this.#decodeTimes = [];
    this.#decoder = new VideoDecoder({
      output: (frame) => {
        this.#shown = true;
        const timing = this.#timing.get(frame.timestamp);
        this.#timing.delete(frame.timestamp);
        if (timing) {
          const { area } = timing;
          this.#context.drawImage(frame, 0, 0, area.width, area.height, area.left, area.top, area.width, area.height);
          this.#measure(performance.now() - timing.queued);
        }
        frame.close();
      },
      error: () => {
        if (!this.#shown && SUPPORTED["prefer-software"] && this.#acceleration === "prefer-hardware") {
          decoderFailed(this.#acceleration);
        }
        this.#lose();
      },
    });
    this.#shown = false;
    this.#decoder.configure({ codec: this.#codec, optimizeForLatency: true, hardwareAcceleration: this.#acceleration });
    this.#waitingForKey = true;
  }

  // With "auto", each decoder is timed on its first frames, and the
  // quicker one is kept for this device (on the test phone software
  // decoding was 17 ms quicker).
  #measure(milliseconds) {
    if (this.#preference !== "auto" || this.#decodeTimes.length >= 60) return;
    this.#decodeTimes.push(milliseconds);
    if (this.#decodeTimes.length < 60) return;
    const sorted = [...this.#decodeTimes].sort((first, second) => first - second);
    if (recordDecoder(this.#acceleration, sorted[30])) {
      this.#makeDecoder("auto");
      this.#desk.lost(this.#id);
    }
  }

  restartVideo() {
    if (this.#decoder && this.#decoder.state !== "closed") this.#decoder.close();
    this.#lose();
  }

  #lose() {
    this.#decoder = null;
    this.#waitingForKey = true;
    this.#desk.lost(this.#id);
  }

  close() {
    try {
      if (this.#decoder?.state !== "closed") this.#decoder?.close();
    } catch {}
    this.element.remove();
  }
}

// The codec string of an Annex B key frame, from its sequence parameter set.
function codecOf(bytes) {
  for (let at = 0; at + 4 < bytes.length; at++) {
    if (bytes[at] !== 0 || bytes[at + 1] !== 0) continue;
    const header = bytes[at + 2] === 1 ? at + 3 : bytes[at + 2] === 0 && bytes[at + 3] === 1 ? at + 4 : -1;
    if (header < 0 || (bytes[header] & 0x1f) !== 7) continue;
    const hex = (value) => value.toString(16).padStart(2, "0").toUpperCase();
    return `avc1.${hex(bytes[header + 1])}${hex(bytes[header + 2])}${hex(bytes[header + 3])}`;
  }
  return null;
}

const DECODER = "tileception-handoff-decoder";
// The decoders this browser has for Tileception's H.264 (OpenH264 makes
// Constrained Baseline).
const SUPPORTED = { "prefer-hardware": true, "prefer-software": true };

async function probeDecoders() {
  for (const acceleration of Object.keys(SUPPORTED)) {
    try {
      const { supported } = await VideoDecoder.isConfigSupported({ codec: "avc1.42C01F", hardwareAcceleration: acceleration, optimizeForLatency: true });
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
  if (!hardware || !software) return hardware ? "prefer-hardware" : "prefer-software";
  if (preference === "hardware") return "prefer-hardware";
  if (preference === "software") return "prefer-software";
  let timed = {};
  try {
    timed = JSON.parse(localStorage.getItem(DECODER) ?? "{}");
  } catch {}
  if (timed["prefer-hardware"] == null) return "prefer-hardware";
  if (timed["prefer-software"] == null) return "prefer-software";
  return timed["prefer-software"] < timed["prefer-hardware"] ? "prefer-software" : "prefer-hardware";
}

// A decoder that failed before its first frame is not used again here.
function decoderFailed(acceleration) {
  SUPPORTED[acceleration] = false;
}

// Keeps a decoder's median time; true when the other one is still to be
// timed.
function recordDecoder(acceleration, median) {
  let timed = {};
  try {
    timed = JSON.parse(localStorage.getItem(DECODER) ?? "{}");
  } catch {}
  const first = timed["prefer-hardware"] == null || timed["prefer-software"] == null;
  timed[acceleration] = median;
  try {
    localStorage.setItem(DECODER, JSON.stringify(timed));
  } catch {}
  return first && (timed["prefer-hardware"] == null || timed["prefer-software"] == null);
}
