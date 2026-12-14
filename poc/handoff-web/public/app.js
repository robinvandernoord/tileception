// The page half of the browser handoff proof of concept. The server half and
// the stream formats are described in `src/main.rs`.

import { WEEK, FIRST, HASHES } from "./hashes.js";

const PING = 1, START = 2, STOP = 3, KEY = 4, BULK = 6;
const PONG = 1, INFO = 5;
const BULK_BYTES = 64 * 1024 * 1024;

const $ = (id) => document.getElementById(id);
const log = [];
let state = null;

function note(text) {
  const line = `${new Date().toISOString().slice(11, 23)} ${text}`;
  log.push(line);
  renderResults();
}

function unixNow() {
  return performance.timeOrigin + performance.now();
}

function table(id, rows) {
  $(id).innerHTML = rows
    .map(([name, value, kind]) => `<tr><td>${name}</td><td class="${kind || ""}">${value}</td></tr>`)
    .join("");
}

function yesNo(value) {
  return value ? ["yes", "good"] : ["no", "bad"];
}

// What this browser offers, before connecting.
const browser = {
  userAgent: navigator.userAgent,
  secureContext: window.isSecureContext,
  webTransport: "WebTransport" in window,
  videoDecoder: "VideoDecoder" in window,
  codecs: {},
};

async function probeCodecs() {
  if (!browser.videoDecoder) return;
  // Constrained baseline, which OpenH264 makes, at levels 3.1, 4.0, 4.2 and
  // 5.1 (it gave 4.2 for 1920x1080 at 60 frames a second).
  for (const codec of ["avc1.42C01F", "avc1.42C028", "avc1.42C02A", "avc1.42C033"]) {
    const results = [];
    for (const hardwareAcceleration of ["prefer-hardware", "prefer-software"]) {
      try {
        const { supported } = await VideoDecoder.isConfigSupported({ codec, hardwareAcceleration, optimizeForLatency: true });
        results.push(`${hardwareAcceleration.slice(7)} ${supported ? "yes" : "no"}`);
      } catch (error) {
        results.push(`${hardwareAcceleration.slice(7)} error`);
      }
    }
    browser.codecs[codec] = results.join(", ");
  }
}

function renderBrowser() {
  const rows = [
    ["Secure context", ...yesNo(browser.secureContext)],
    ["WebTransport", ...yesNo(browser.webTransport)],
    ["VideoDecoder", ...yesNo(browser.videoDecoder)],
  ];
  for (const [codec, result] of Object.entries(browser.codecs)) rows.push([codec, result]);
  rows.push(["Browser", browser.userAgent]);
  table("browser", rows);
}

// The certificate hashes to offer: this week's by the page's own clock, and
// its neighbours' in case either clock is a few days off.
function certificateHashes() {
  const week = Math.floor(Date.now() / 1000 / WEEK);
  const hashes = [];
  for (const candidate of [week, week - 1, week + 1]) {
    const hex = HASHES[candidate - FIRST];
    if (!hex) continue;
    const value = new Uint8Array(hex.match(/../g).map((pair) => parseInt(pair, 16)));
    hashes.push({ algorithm: "sha-256", value });
  }
  return { week, hashes };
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
  const view = new DataView(out.buffer);
  out[0] = kind;
  view.setUint32(1, payload.length);
  out.set(payload, 5);
  return out;
}

function percentile(values, fraction) {
  if (!values.length) return NaN;
  const sorted = [...values].sort((a, b) => a - b);
  return sorted[Math.min(sorted.length - 1, Math.floor(fraction * sorted.length))];
}

function fixed(value, digits = 1) {
  return Number.isFinite(value) ? value.toFixed(digits) : "-";
}

async function connect() {
  const host = $("host").value.trim();
  const port = $("port").value.trim() || "4433";
  if (!host) return;
  try { localStorage.setItem("handoff-web-host", host); } catch {}
  const hostPart = host.includes(":") && !host.startsWith("[") ? `[${host}]` : host;
  const url = `https://${hostPart}:${port}/handoff`;
  const { week, hashes } = certificateHashes();
  note(`connecting to ${url}, week ${week}, offering ${hashes.length} certificate hashes`);
  $("connect").disabled = true;

  const started = performance.now();
  let transport;
  try {
    transport = new WebTransport(url, { serverCertificateHashes: hashes });
    await transport.ready;
  } catch (error) {
    note(`connection failed after ${fixed(performance.now() - started, 0)} ms: ${error}`);
    $("connect").disabled = false;
    table("link", [["Connection", `failed: ${error}`, "bad"]]);
    return;
  }
  const connectMs = performance.now() - started;
  note(`connected in ${fixed(connectMs, 0)} ms`);

  const control = await transport.createBidirectionalStream();
  const writer = control.writable.getWriter();
  state = {
    transport, writer, connectMs, url,
    rtts: [], offset: null, bestRtt: Infinity, info: [],
    video: null, bulk: null, pinger: null,
  };
  $("disconnect").disabled = false;
  $("start").disabled = false;
  $("bulk").disabled = false;

  transport.closed
    .then(() => note("connection closed"))
    .catch((error) => note(`connection lost: ${error}`))
    .finally(() => teardown());

  readControl(new Reader(control.readable));
  readIncoming(transport);
  state.pinger = setInterval(() => {
    const payload = new Uint8Array(8);
    new DataView(payload.buffer).setFloat64(0, unixNow());
    writer.write(frame(PING, payload)).catch(() => {});
  }, 250);
  state.ticker = setInterval(renderLink, 500);
}

function teardown() {
  if (!state) return;
  clearInterval(state.pinger);
  clearInterval(state.ticker);
  if (state.video?.decoder && state.video.decoder.state !== "closed") state.video.decoder.close();
  renderLink();
  renderVideo();
  state = null;
  $("connect").disabled = false;
  for (const id of ["disconnect", "start", "stop", "bulk"]) $(id).disabled = true;
}

async function readControl(reader) {
  for (;;) {
    const head = await reader.exact(5).catch(() => null);
    if (!head) return;
    const length = new DataView(head.buffer).getUint32(1);
    const payload = await reader.exact(length).catch(() => null);
    if (!payload || !state) return;
    if (head[0] === PONG) {
      const view = new DataView(payload.buffer);
      const sent = view.getFloat64(0);
      const server = view.getFloat64(8);
      const now = unixNow();
      const rtt = now - sent;
      state.rtts.push(rtt);
      if (state.rtts.length > 200) state.rtts.shift();
      // The server's clock minus ours, from the quickest ping: it was read
      // about halfway through.
      if (rtt <= state.bestRtt) {
        state.bestRtt = rtt;
        state.offset = server - (sent + rtt / 2);
      }
    } else if (head[0] === INFO) {
      const text = new TextDecoder().decode(payload);
      state.info.push(text);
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
    if (!kind) continue;
    if (kind[0] === 0x56) readVideo(reader);
    else if (kind[0] === 0x42) readBulk(reader);
  }
}

async function readBulk(reader) {
  let bytes = 0;
  for (;;) {
    if (!(await reader.fill(1).catch(() => false))) break;
    bytes += reader.length;
    reader.chunks = [];
    reader.length = 0;
  }
  if (!state?.bulk) return;
  const seconds = (performance.now() - state.bulk.started) / 1000;
  state.bulk.result = `${(bytes / 1048576).toFixed(0)} MiB in ${seconds.toFixed(2)} s, ${fixed((bytes * 8) / seconds / 1e6)} Mbit/s`;
  note(`throughput: ${state.bulk.result}`);
  $("bulk").disabled = false;
  renderVideo();
}

// The codec string of an Annex B key frame, from its sequence parameter set.
function codecOf(bytes) {
  for (let at = 0; at + 4 < bytes.length; at++) {
    const start = bytes[at] === 0 && bytes[at + 1] === 0 && (bytes[at + 2] === 1 || (bytes[at + 2] === 0 && bytes[at + 3] === 1));
    if (!start) continue;
    const header = at + (bytes[at + 2] === 1 ? 3 : 4);
    if ((bytes[header] & 0x1f) === 7) {
      const hex = (value) => value.toString(16).padStart(2, "0").toUpperCase();
      return `avc1.${hex(bytes[header + 1])}${hex(bytes[header + 2])}${hex(bytes[header + 3])}`;
    }
  }
  return null;
}

async function readVideo(reader) {
  const video = state.video;
  if (!video) return;
  const canvas = $("picture");
  const context = canvas.getContext("2d");
  const startedAt = performance.now();

  const makeDecoder = () =>
    new VideoDecoder({
      output: (picture) => {
        const captured = video.pending.get(picture.timestamp);
        video.pending.delete(picture.timestamp);
        if (canvas.width !== picture.displayWidth || canvas.height !== picture.displayHeight) {
          canvas.width = picture.displayWidth;
          canvas.height = picture.displayHeight;
        }
        context.drawImage(picture, 0, 0);
        picture.close();
        const now = performance.now();
        video.shown.push(now);
        if (captured && state?.offset != null) {
          video.latencies.push(unixNow() - (captured.server - state.offset));
          video.decodeTimes.push(now - captured.queued);
        }
        if (video.latencies.length > 600) video.latencies.shift();
        if (video.decodeTimes.length > 600) video.decodeTimes.shift();
      },
      error: (error) => {
        video.errors++;
        note(`decoder error: ${error}`);
        video.decoder = null;
        video.waitingForKey = true;
        state?.writer.write(frame(KEY)).catch(() => {});
      },
    });

  for (;;) {
    const head = await reader.exact(13).catch(() => null);
    if (!head || state?.video !== video) return;
    const view = new DataView(head.buffer);
    const key = head[0] === 1;
    const server = view.getFloat64(1);
    const length = view.getUint32(9);
    const bytes = await reader.exact(length).catch(() => null);
    if (!bytes) return;
    video.bytes += length;
    video.received.push({ at: performance.now(), bytes: length });
    if (video.received.length > 600) video.received.shift();

    if (key && !video.codec) {
      video.codec = codecOf(bytes);
      note(`first key frame after ${fixed(performance.now() - startedAt, 0)} ms, codec ${video.codec}`);
    }
    if (!video.decoder) {
      if (!key || !video.codec) continue;
      video.decoder = makeDecoder();
      const config = { codec: video.codec, optimizeForLatency: true, hardwareAcceleration: video.acceleration };
      const { supported } = await VideoDecoder.isConfigSupported(config).catch(() => ({ supported: false }));
      note(`decoder ${JSON.stringify(config)}: ${supported ? "supported" : "NOT supported"}`);
      video.decoder.configure(config);
      video.waitingForKey = false;
    }
    if (video.waitingForKey && !key) continue;
    // Falling behind: drop until the next key frame instead of queueing.
    if (video.decoder.decodeQueueSize > 8) {
      video.dropped++;
      video.waitingForKey = true;
      state.writer.write(frame(KEY)).catch(() => {});
      continue;
    }
    video.waitingForKey = false;
    const timestamp = video.sequence++ * 1000;
    video.pending.set(timestamp, { server, queued: performance.now() });
    video.decoder.decode(new EncodedVideoChunk({ type: key ? "key" : "delta", timestamp, data: bytes }));
  }
}

function startVideo() {
  if (!state) return;
  const [width, height] = $("size").value.split("x").map(Number);
  const rate = Number($("rate").value);
  const content = Number($("content").value);
  if (state.video?.decoder && state.video.decoder.state !== "closed") state.video.decoder.close();
  state.video = {
    width, height, rate, content, acceleration: $("acceleration").value,
    decoder: null, codec: null, sequence: 0, pending: new Map(),
    bytes: 0, received: [], shown: [], latencies: [], decodeTimes: [],
    errors: 0, dropped: 0, waitingForKey: true, started: performance.now(),
  };
  const payload = new Uint8Array(6);
  const view = new DataView(payload.buffer);
  view.setUint16(0, width);
  view.setUint16(2, height);
  payload[4] = rate;
  payload[5] = content;
  state.writer.write(frame(START, payload));
  note(`asked for video ${width}x${height} at ${rate} fps, content ${content}, decoder ${state.video.acceleration}`);
  $("stop").disabled = false;
}

function stopVideo() {
  if (!state?.video) return;
  state.writer.write(frame(STOP));
  note(`video summary: ${videoSummary()}`);
  if (state.video.decoder && state.video.decoder.state !== "closed") state.video.decoder.close();
  state.video = null;
  $("stop").disabled = true;
}

function measureBulk() {
  if (!state) return;
  const payload = new Uint8Array(4);
  new DataView(payload.buffer).setUint32(0, BULK_BYTES);
  state.bulk = { started: performance.now(), result: null };
  state.writer.write(frame(BULK, payload));
  note(`asked for ${BULK_BYTES / 1048576} MiB of bulk data`);
  $("bulk").disabled = true;
}

function rate(times, now, window = 2000) {
  return times.filter((time) => now - time < window).length / (window / 1000);
}

function videoSummary() {
  const video = state?.video;
  if (!video) return "";
  const now = performance.now();
  const recent = video.received.filter((entry) => now - entry.at < 2000);
  const mbits = (recent.reduce((sum, entry) => sum + entry.bytes, 0) * 8) / 2 / 1e6;
  return [
    `${video.width}x${video.height}@${video.rate} content ${video.content}`,
    `codec ${video.codec || "-"}`,
    `${fixed(rate(video.shown, now))} fps shown`,
    `${fixed(mbits)} Mbit/s`,
    `latency median ${fixed(percentile(video.latencies, 0.5))} ms, p95 ${fixed(percentile(video.latencies, 0.95))} ms`,
    `decode median ${fixed(percentile(video.decodeTimes, 0.5))} ms`,
    `errors ${video.errors}, dropped ${video.dropped}`,
  ].join("; ");
}

function renderLink() {
  if (!state) {
    table("link", [["Connection", "closed"]]);
    return;
  }
  table("link", [
    ["Connection", `open to ${state.url}`, "good"],
    ["Set up in", `${fixed(state.connectMs, 0)} ms`],
    ["Round trip", `median ${fixed(percentile(state.rtts, 0.5))} ms, p95 ${fixed(percentile(state.rtts, 0.95))} ms, best ${fixed(state.bestRtt)} ms`],
    ["Clock difference", state.offset == null ? "-" : `${fixed(state.offset, 0)} ms (server minus this device)`],
  ]);
  renderVideo();
}

function renderVideo() {
  const video = state?.video;
  const rows = [];
  if (video) {
    const now = performance.now();
    const recent = video.received.filter((entry) => now - entry.at < 2000);
    const mbits = (recent.reduce((sum, entry) => sum + entry.bytes, 0) * 8) / 2 / 1e6;
    rows.push(
      ["Codec", video.codec || "waiting for a key frame"],
      ["Shown", `${fixed(rate(video.shown, now))} fps`],
      ["Received", `${fixed(rate(recent.map((entry) => entry.at), now))} fps, ${fixed(mbits)} Mbit/s`],
      ["Capture to screen", `median ${fixed(percentile(video.latencies, 0.5))} ms, p95 ${fixed(percentile(video.latencies, 0.95))} ms`],
      ["Decode", `median ${fixed(percentile(video.decodeTimes, 0.5))} ms, queue ${video.decoder?.decodeQueueSize ?? "-"}`],
      ["Errors, dropped", `${video.errors}, ${video.dropped}`, video.errors ? "bad" : ""],
    );
  }
  if (state?.bulk?.result) rows.push(["Throughput", state.bulk.result]);
  table("video", rows);
}

function renderResults() {
  const lines = [
    `browser: ${browser.userAgent}`,
    `secure context ${browser.secureContext}, WebTransport ${browser.webTransport}, VideoDecoder ${browser.videoDecoder}`,
    ...Object.entries(browser.codecs).map(([codec, result]) => `${codec}: ${result}`),
    `page origin: ${location.origin}`,
  ];
  if (state) {
    lines.push(`round trip median ${fixed(percentile(state.rtts, 0.5))} ms, p95 ${fixed(percentile(state.rtts, 0.95))} ms`);
    if (state.video) lines.push(`video now: ${videoSummary()}`);
  }
  lines.push("", ...log);
  $("results").textContent = lines.join("\n");
}

$("connect").addEventListener("click", connect);
$("disconnect").addEventListener("click", () => state?.transport.close());
$("start").addEventListener("click", startVideo);
$("stop").addEventListener("click", stopVideo);
$("bulk").addEventListener("click", measureBulk);
$("copy").addEventListener("click", async () => {
  renderResults();
  try {
    await navigator.clipboard.writeText($("results").textContent);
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

renderBrowser();
probeCodecs().then(() => { renderBrowser(); renderResults(); });
renderResults();
setInterval(renderResults, 1000);
