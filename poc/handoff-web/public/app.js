// The page half of the browser handoff proof of concept. The server half and
// the stream formats are described in `src/main.rs`. One button runs every
// test in turn and lists what came out.

import { WEEK, FIRST, HASHES } from "./hashes.js";

const PORT = 4433;
const PING = 1, START = 2, STOP = 3, KEY = 4, BULK = 6;
const PONG = 1, INFO = 5;
const BULK_BYTES = 64 * 1024 * 1024;
// What OpenH264 makes for 1920x1080 at 60 frames a second: Constrained
// Baseline, level 4.2.
const CODEC = "avc1.42C02A";
const VIDEO_SECONDS = 6;
// Left out of the figures: the decoder settling in after the key frame.
const WARM_UP_MS = 1000;

const $ = (id) => document.getElementById(id);
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const unixNow = () => performance.timeOrigin + performance.now();
const fixed = (value, digits = 1) => (Number.isFinite(value) ? value.toFixed(digits) : "-");

const log = [];
function note(text) {
  log.push(`${new Date().toISOString().slice(11, 23)} ${text}`);
  $("log").textContent = log.join("\n");
}

// The list of steps on the page, and the same as text for copying.
const steps = [];
function step(name) {
  const item = document.createElement("li");
  item.className = "running";
  item.innerHTML = `<span class="mark">...</span><span class="name"></span><span class="detail"></span>`;
  item.querySelector(".name").textContent = name;
  $("steps").append(item);
  const entry = { name, status: "running", detail: "" };
  steps.push(entry);
  const set = (status, detail) => {
    entry.status = status;
    entry.detail = detail;
    item.className = status;
    item.querySelector(".mark").textContent = { ok: "ok", fail: "x", skip: "-" }[status];
    item.querySelector(".detail").textContent = detail;
    note(`${name}: ${status}, ${detail}`);
  };
  return {
    ok: (detail) => set("ok", detail),
    fail: (detail) => set("fail", detail),
    skip: (detail) => set("skip", detail),
    progress: (detail) => (item.querySelector(".detail").textContent = detail),
  };
}

function percentile(values, fraction) {
  if (!values.length) return NaN;
  const sorted = [...values].sort((a, b) => a - b);
  return sorted[Math.min(sorted.length - 1, Math.floor(fraction * sorted.length))];
}

// Reads exact byte counts from a ReadableStream of Uint8Array chunks.
class Reader {
  constructor(stream) {
    this.reader = stream.getReader();
    this.chunks = [];
    this.length = 0;
  }
  async fill(count) {
    while (this.length < count) {
      const { value, done } = await this.reader.read();
      if (done) return false;
      this.chunks.push(value);
      this.length += value.length;
    }
    return true;
  }
  async exact(count) {
    if (!(await this.fill(count))) return null;
    const out = new Uint8Array(count);
    let at = 0;
    while (at < count) {
      const chunk = this.chunks[0];
      const take = Math.min(chunk.length, count - at);
      out.set(chunk.subarray(0, take), at);
      at += take;
      if (take === chunk.length) this.chunks.shift();
      else this.chunks[0] = chunk.subarray(take);
    }
    this.length -= count;
    return out;
  }
}

function frame(kind, payload = new Uint8Array(0)) {
  const out = new Uint8Array(5 + payload.length);
  out[0] = kind;
  new DataView(out.buffer).setUint32(1, payload.length);
  out.set(payload, 5);
  return out;
}

// This week's certificate hash by the page's own clock, and its
// neighbours' in case either clock is a few days off.
function certificateHashes() {
  const week = Math.floor(Date.now() / 1000 / WEEK);
  return [week, week - 1, week + 1]
    .map((candidate) => HASHES[candidate - FIRST])
    .filter(Boolean)
    .map((hex) => ({ algorithm: "sha-256", value: new Uint8Array(hex.match(/../g).map((pair) => parseInt(pair, 16))) }));
}

// The open connection and what arrives on it.
let link = null;
// What the server said about itself, kept for the results after closing.
let serverInfo = "";

async function connect(host) {
  const hostPart = host.includes(":") && !host.startsWith("[") ? `[${host}]` : host;
  const url = `https://${hostPart}:${PORT}/handoff`;
  const transport = new WebTransport(url, { serverCertificateHashes: certificateHashes() });
  await transport.ready;
  const control = await transport.createBidirectionalStream();
  link = {
    transport,
    writer: control.writable.getWriter(),
    rtts: [], offset: null, bestRtt: Infinity, server: "",
    video: null, bulkDone: null,
  };
  readControl(new Reader(control.readable));
  readIncoming(transport);
  transport.closed.catch((error) => note(`connection lost: ${error}`));
  return url;
}

function send(kind, payload) {
  return link.writer.write(frame(kind, payload)).catch(() => {});
}

async function readControl(reader) {
  for (;;) {
    const head = await reader.exact(5).catch(() => null);
    if (!head) return;
    const payload = await reader.exact(new DataView(head.buffer).getUint32(1)).catch(() => null);
    if (!payload || !link) return;
    if (head[0] === PONG) {
      const view = new DataView(payload.buffer);
      const sent = view.getFloat64(0);
      const rtt = unixNow() - sent;
      link.rtts.push(rtt);
      // The server's clock minus ours, from the quickest ping: the server
      // read its clock about halfway through.
      if (rtt <= link.bestRtt) {
        link.bestRtt = rtt;
        link.offset = view.getFloat64(8) - (sent + rtt / 2);
      }
    } else if (head[0] === INFO) {
      const text = new TextDecoder().decode(payload);
      if (!link.server) link.server = serverInfo = text;
      note(`server: ${text}`);
    }
  }
}

async function readIncoming(transport) {
  const streams = transport.incomingUnidirectionalStreams.getReader();
  for (;;) {
    const { value, done } = await streams.read().catch(() => ({ done: true }));
    if (done) return;
    const reader = new Reader(value);
    const kind = await reader.exact(1).catch(() => null);
    if (kind?.[0] === 0x56) readVideo(reader);
    else if (kind?.[0] === 0x42) readBulk(reader);
  }
}

async function readBulk(reader) {
  let bytes = 0;
  while (await reader.fill(1).catch(() => false)) {
    bytes += reader.length;
    reader.chunks = [];
    reader.length = 0;
  }
  link?.bulkDone?.(bytes);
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

async function readVideo(reader) {
  const video = link?.video;
  if (!video) return;
  const canvas = $("picture");
  const context = canvas.getContext("2d");
  let decoder = null;
  let waitingForKey = true;
  let sequence = 0;
  const pending = new Map();

  const makeDecoder = () =>
    new VideoDecoder({
      output: (picture) => {
        const timing = pending.get(picture.timestamp);
        pending.delete(picture.timestamp);
        if (canvas.width !== picture.displayWidth) canvas.width = picture.displayWidth;
        if (canvas.height !== picture.displayHeight) canvas.height = picture.displayHeight;
        context.drawImage(picture, 0, 0);
        picture.close();
        const now = performance.now();
        video.shown.push(now);
        if (timing && link?.offset != null) {
          video.latencies.push({ at: now, value: unixNow() - (timing.server - link.offset) });
          video.decodes.push({ at: now, value: now - timing.queued });
        }
      },
      error: (error) => {
        video.errors++;
        note(`decoder error: ${error}`);
        decoder = null;
        waitingForKey = true;
        send(KEY);
      },
    });

  for (;;) {
    const head = await reader.exact(13).catch(() => null);
    if (!head || link?.video !== video) break;
    const view = new DataView(head.buffer);
    const key = head[0] === 1;
    const server = view.getFloat64(1);
    const bytes = await reader.exact(view.getUint32(9)).catch(() => null);
    if (!bytes) break;
    video.received.push({ at: performance.now(), bytes: bytes.length });
    if (key && !video.codec) video.codec = codecOf(bytes);
    if (!decoder) {
      if (!key || !video.codec) continue;
      decoder = makeDecoder();
      decoder.configure({ codec: video.codec, optimizeForLatency: true, hardwareAcceleration: video.acceleration });
    }
    if (waitingForKey && !key) continue;
    // Falling behind: skip to the next key frame instead of queueing.
    if (decoder.decodeQueueSize > 8) {
      video.dropped++;
      waitingForKey = true;
      send(KEY);
      continue;
    }
    waitingForKey = false;
    const timestamp = sequence++ * 1000;
    pending.set(timestamp, { server, queued: performance.now() });
    decoder.decode(new EncodedVideoChunk({ type: key ? "key" : "delta", timestamp, data: bytes }));
  }
  if (decoder && decoder.state !== "closed") decoder.close();
}

// Plays one kind of video for a few seconds and sums it up.
async function videoTest({ width, height, rate, content, acceleration }) {
  link.video = {
    acceleration, codec: null, received: [], shown: [], latencies: [], decodes: [], errors: 0, dropped: 0,
  };
  const video = link.video;
  const payload = new Uint8Array(6);
  const view = new DataView(payload.buffer);
  view.setUint16(0, width);
  view.setUint16(2, height);
  payload[4] = rate;
  payload[5] = content;
  const started = performance.now();
  $("picture").classList.add("live");
  await send(START, payload);
  await sleep(VIDEO_SECONDS * 1000);
  await send(STOP);
  link.video = null;
  $("picture").classList.remove("live");

  const from = started + WARM_UP_MS;
  const seconds = (performance.now() - from) / 1000;
  const counted = (entries) => entries.filter((entry) => entry.at >= from);
  const shown = video.shown.filter((at) => at >= from).length;
  const bytes = counted(video.received).reduce((sum, entry) => sum + entry.bytes, 0);
  const latencies = counted(video.latencies).map((entry) => entry.value);
  const decodes = counted(video.decodes).map((entry) => entry.value);
  return {
    codec: video.codec,
    fps: shown / seconds,
    mbits: (bytes * 8) / seconds / 1e6,
    latency: percentile(latencies, 0.5),
    latency95: percentile(latencies, 0.95),
    decode: percentile(decodes, 0.5),
    errors: video.errors,
    dropped: video.dropped,
  };
}

function describe(result, rate) {
  return (
    `${fixed(result.fps)} of ${rate} fps, ${fixed(result.mbits)} Mbit/s, ` +
    `capture to screen ${fixed(result.latency)} ms (95%: ${fixed(result.latency95)} ms), ` +
    `decode ${fixed(result.decode)} ms, ${result.errors} errors, ${result.dropped} skipped`
  );
}

async function supported(acceleration) {
  try {
    const { supported } = await VideoDecoder.isConfigSupported({ codec: CODEC, hardwareAcceleration: acceleration, optimizeForLatency: true });
    return supported;
  } catch {
    return false;
  }
}

// The real platform version and device: the user agent string of Chromium
// on Android always says "Android 10; K".
let platform = "";
async function readPlatform() {
  try {
    const values = await navigator.userAgentData?.getHighEntropyValues(["platformVersion", "model", "fullVersionList"]);
    if (!values) return;
    const brands = (values.fullVersionList || []).filter((brand) => !/Not.A.Brand/i.test(brand.brand));
    platform = [
      `${values.platform} ${values.platformVersion}`,
      values.model && `model ${values.model}`,
      brands.map((brand) => `${brand.brand} ${brand.version}`).join(", "),
    ].filter(Boolean).join("; ");
  } catch {}
}

async function run() {
  const host = $("host").value.trim();
  if (!host) {
    $("host").focus();
    return;
  }
  try { localStorage.setItem("handoff-web-host", host); } catch {}
  $("run").disabled = true;
  $("copy").disabled = true;
  $("report").hidden = false;
  $("steps").replaceChildren();
  steps.length = 0;
  log.length = 0;
  serverInfo = "";
  await readPlatform();
  note(`browser ${navigator.userAgent}, page ${location.origin}`);
  if (platform) note(`platform ${platform}`);

  try {
    await runSteps(host);
  } catch (error) {
    note(`stopped: ${error}`);
  } finally {
    if (link) {
      try { link.transport.close(); } catch {}
      link = null;
    }
    $("run").disabled = false;
    $("copy").disabled = false;
  }
}

async function runSteps(host) {
  const browser = step("Browser");
  const missing = [
    !window.isSecureContext && "secure context",
    !("WebTransport" in window) && "WebTransport",
    !("VideoDecoder" in window) && "WebCodecs",
  ].filter(Boolean);
  if (missing.length) {
    const firefoxOnAndroid = /Android/.test(navigator.userAgent) && /Firefox/.test(navigator.userAgent);
    const advice = firefoxOnAndroid ? ". Firefox on Android has no WebCodecs: use Chrome, Vivaldi, Edge or another Chromium browser" : "";
    browser.fail(`missing ${missing.join(", ")}${advice}`);
    return;
  }
  const hardware = await supported("prefer-hardware");
  const software = await supported("prefer-software");
  if (!hardware && !software) {
    browser.fail(`cannot decode ${CODEC}`);
    return;
  }
  browser.ok(`H.264 decoding in ${[hardware && "hardware", software && "software"].filter(Boolean).join(" and ")}`);

  const connecting = step("Connect");
  const started = performance.now();
  let url;
  try {
    url = await connect(host);
  } catch (error) {
    connecting.fail(`${error.message || error}. Is the server running, and does the firewall let UDP ${PORT} in?`);
    return;
  }
  connecting.ok(`${url} in ${fixed(performance.now() - started, 0)} ms`);

  const pinging = step("Round trip");
  for (let count = 0; count < 20; count++) {
    const payload = new Uint8Array(8);
    new DataView(payload.buffer).setFloat64(0, unixNow());
    await send(PING, payload);
    await sleep(100);
  }
  await sleep(200);
  if (!link.rtts.length) {
    pinging.fail("no answers");
    return;
  }
  pinging.ok(`median ${fixed(percentile(link.rtts, 0.5))} ms, 95%: ${fixed(percentile(link.rtts, 0.95))} ms`);
  if (link.server.startsWith("no H.264")) {
    step("Video").fail(link.server);
    return;
  }

  const tests = [
    { name: "Video, everything moving", content: 0, acceleration: "no-preference" },
    { name: "Video, scrolling text", content: 1, acceleration: "no-preference" },
    { name: "Video in hardware", content: 0, acceleration: "prefer-hardware", needs: hardware, otherwise: "software" },
    { name: "Video in software", content: 0, acceleration: "prefer-software", needs: software, otherwise: "hardware" },
  ];
  for (const test of tests) {
    const testing = step(test.name);
    if (test.needs === false) {
      testing.skip(`this browser decodes H.264 in ${test.otherwise} only`);
      continue;
    }
    testing.progress(`1920x1080 at 60 fps for ${VIDEO_SECONDS} s`);
    const result = await videoTest({ width: 1920, height: 1080, rate: 60, ...test });
    const good = result.fps > 50 && result.errors === 0;
    testing[good ? "ok" : "fail"](describe(result, 60));
    await sleep(300);
  }

  const throughput = step("Throughput");
  throughput.progress(`receiving ${BULK_BYTES / 1048576} MiB`);
  const bulkStarted = performance.now();
  const arrived = new Promise((resolve) => (link.bulkDone = resolve));
  const payload = new Uint8Array(4);
  new DataView(payload.buffer).setUint32(0, BULK_BYTES);
  await send(BULK, payload);
  const bytes = await Promise.race([arrived, sleep(30000).then(() => null)]);
  if (bytes == null) {
    throughput.fail("nothing arrived within 30 s");
    return;
  }
  const seconds = (performance.now() - bulkStarted) / 1000;
  throughput.ok(`${fixed((bytes * 8) / seconds / 1e6, 0)} Mbit/s (${bytes / 1048576} MiB in ${fixed(seconds, 2)} s)`);
}

function resultsText() {
  return [
    `browser: ${navigator.userAgent}`,
    platform ? `platform: ${platform}` : null,
    `page: ${location.origin}`,
    serverInfo ? `server: ${serverInfo}` : null,
    "",
    ...steps.map((entry) => `${entry.status.padEnd(4)} ${entry.name}: ${entry.detail}`),
    "",
    ...log,
  ]
    .filter((line) => line !== null)
    .join("\n");
}

$("run").addEventListener("click", run);
$("host").addEventListener("keydown", (event) => event.key === "Enter" && run());
$("copy").addEventListener("click", async () => {
  try {
    await navigator.clipboard.writeText(resultsText());
    $("copy").textContent = "Copied";
  } catch (error) {
    $("copy").textContent = `Copy failed: ${error.name}`;
  }
  setTimeout(() => ($("copy").textContent = "Copy results"), 2000);
});

const fromHash = new URLSearchParams(location.hash.slice(1)).get("host");
let remembered = null;
try { remembered = localStorage.getItem("handoff-web-host"); } catch {}
$("host").value = fromHash || remembered || "";
