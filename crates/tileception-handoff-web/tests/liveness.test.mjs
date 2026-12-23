// The page's watchdog (public/liveness.js) against a simulated link: the
// page writes pieces into the browser's send buffer, the network takes them
// from there to the machine in order, and the machine answers each ping once
// it arrives, while its pictures may keep coming the other way. The answer
// goes out after what the machine already sent and the page has not had
// yet, as on a real stream. Run with
// `node --test crates/tileception-handoff-web/tests/*.test.mjs`.

import assert from "node:assert/strict";
import { test } from "node:test";

import { Liveness } from "../public/liveness.js";

const PING_MS = 2000;
const WATCH_MS = 1000;
const STEP_MS = 10;
const PIECE = 64 * 1024;
const PING_BYTES = 40;
// What the machine has on its way at most, as the bridge's QUIC send window
// and the socket buffers before it.
const DOWN_WINDOW = 768 * 1024;

class Link {
  live = new Liveness();
  // Writes the browser has not taken: [bytes, what to call once taken,
  // whether it ends in a ping].
  #queue = [];
  // What the browser took and the network has not delivered yet, in order:
  // [bytes left, a ping's answer to send when it arrives, or null].
  #buffer = [];
  #buffered = 0;
  now = 0;
  reason = null;
  answered = 0;
  // What the machine sent and the page has not had yet, in order:
  // [bytes left, whether it ends in a ping's answer].
  #down = [];
  #downed = 0;

  constructor({
    answers = true,
    // Bytes per second from the browser to the machine.
    uplink = 10e6,
    // What the browser takes before a write waits.
    room = 256 * 1024,
    // The browser takes nothing at all.
    stuck = false,
    // The machine sends nothing.
    silent = false,
    // The machine sends a picture of this many bytes every step; without,
    // its screen stands still and it sends only answers to pings.
    pictures = true,
    picture = 4096,
    // Bytes per second from the machine to the browser.
    downlink = 10e6,
    // The machine sends a large item, as fast as its window lets it.
    download = false,
  } = {}) {
    Object.assign(this, {
      answers,
      uplink,
      room,
      stuck,
      silent,
      pictures,
      picture,
      downlink,
      download,
    });
    this.live.linked(0, answers);
  }

  // The page writes `bytes`, as #flush does: in pieces, calling `taken`
  // once the last is taken. A ping is the end of the last piece.
  write(bytes, taken, ping = false) {
    for (let at = 0; at < bytes; at += PIECE) {
      const piece = Math.min(PIECE, bytes - at);
      const last = at + PIECE >= bytes;
      this.live.write(this.now, piece);
      this.#queue.push([piece, last ? taken : null, last && ping]);
    }
  }

  ping() {
    this.write(PING_BYTES, this.answers ? this.live.ping() : undefined, true);
  }

  #take() {
    while (
      !this.stuck &&
      this.#queue.length &&
      this.#buffered + this.#queue[0][0] <= this.room
    ) {
      const [bytes, taken, ping] = this.#queue.shift();
      this.#buffered += bytes;
      this.#buffer.push([bytes, ping]);
      this.live.took(this.now, bytes);
      taken?.(this.now);
    }
  }

  #deliver(ms) {
    let budget = (this.uplink * ms) / 1000;
    while (budget > 0 && this.#buffer.length) {
      const front = this.#buffer[0];
      const part = Math.min(budget, front[0]);
      front[0] -= part;
      this.#buffered -= part;
      budget -= part;
      if (front[0] <= 0) {
        this.#buffer.shift();
        if (front[1] && this.answers && !this.silent) {
          this.#send(PING_BYTES, true);
        }
      }
    }
  }

  // The machine sends `bytes`, ending in a ping's answer if `answer`.
  #send(bytes, answer = false) {
    this.#down.push([bytes, answer]);
    this.#downed += bytes;
  }

  // What the machine sent comes to the page, in order.
  #receive(ms) {
    let budget = (this.downlink * ms) / 1000;
    let came = 0;
    while (budget > 0 && this.#down.length) {
      const front = this.#down[0];
      const part = Math.min(budget, front[0]);
      front[0] -= part;
      this.#downed -= part;
      budget -= part;
      came += part;
      if (front[0] <= 0) {
        this.#down.shift();
        if (front[1]) {
          this.live.hear(this.now, came);
          came = 0;
          this.live.answer(this.now);
          this.answered++;
        }
      }
    }
    if (came) {
      this.live.hear(this.now, came);
    }
  }

  // Runs the link for `ms`, with a ping every 2 s and a check every second
  // as the page does. `each` runs every step. Stops at a reconnect.
  run(ms, each) {
    const end = this.now + ms;
    while (this.now < end && !this.reason) {
      this.now += STEP_MS;
      each?.(this);
      if (this.now % PING_MS === 0) {
        this.ping();
      }
      this.#take();
      this.#deliver(STEP_MS);
      this.#take();
      if (!this.silent) {
        if (this.download) {
          this.#send(Math.max(0, DOWN_WINDOW - this.#downed));
        } else if (this.pictures && this.#downed < DOWN_WINDOW) {
          this.#send(this.picture);
        }
      }
      this.#receive(STEP_MS);
      if (this.now % WATCH_MS === 0) {
        this.reason = this.live.check(this.now);
      }
    }
    return this;
  }
}

test("a link that works stays", () => {
  const link = new Link().run(60_000);
  assert.equal(link.reason, null);
  assert.ok(link.answered >= 29);
});

// #214: the machine's pictures keep coming, but nothing from the page
// reaches it. The browser still takes every write, as Chromium resolves
// writes it buffered, so only the missing answers show it.
test("a page whose messages stop reaching the machine connects again", () => {
  const link = new Link().run(10_000);
  assert.equal(link.reason, null);
  link.uplink = 0;
  const stalled = link.now;
  link.run(30_000);
  assert.match(link.reason, /answered no ping/);
  assert.ok(link.now - stalled <= 9000, `took ${link.now - stalled} ms`);
});

// A large paste goes out slower than the ping deadline: the pings written
// meanwhile wait behind it, and the machine answers them once the paste is
// through. That is no reason to connect again.
for (const pictures of [true, false]) {
  test(`a paste that takes longer than the ping deadline stays connected${pictures ? "" : ", with a still screen"}`, () => {
    const link = new Link({ uplink: 1024 * 1024, pictures }).run(3000);
    link.write(16 * 1024 * 1024);
    link.run(25_000);
    assert.equal(link.reason, null);
    assert.equal(link.live.writing, 0);
    assert.ok(link.answered >= 12);
  });
}

// The machine sends a copied item at 64 KiB/s, so what it already has on
// its way takes seconds to come: a ping's answer waits behind it.
test("a slow download that holds up the answers to pings stays connected", () => {
  const link = new Link({ downlink: 64 * 1024 }).run(3000);
  link.download = true;
  link.run(30_000);
  assert.equal(link.reason, null);
  link.download = false;
  link.run(20_000);
  assert.equal(link.reason, null);
  assert.ok(link.answered >= 20);
});

test("a page whose messages stop reaching the machine during a download connects again", () => {
  const link = new Link({ downlink: 256 * 1024 }).run(3000);
  link.download = true;
  link.run(10_000);
  assert.equal(link.reason, null);
  link.uplink = 0;
  const stalled = link.now;
  link.run(30_000);
  assert.match(link.reason, /answered no ping/);
  assert.ok(link.now - stalled <= 9000, `took ${link.now - stalled} ms`);
});

test("a paste that stops going out connects again", () => {
  const link = new Link({ uplink: 1024 * 1024 }).run(3000);
  link.write(16 * 1024 * 1024);
  link.run(5000);
  link.uplink = 0;
  link.run(30_000);
  assert.match(link.reason, /sending is stuck/);
});

test("a browser that takes nothing connects again", () => {
  const link = new Link().run(3000);
  link.stuck = true;
  link.run(30_000);
  assert.match(link.reason, /sending is stuck|answered no ping/);
});

for (const pictures of [true, false]) {
  test(`a machine that says nothing is left${pictures ? "" : ", with a still screen"}`, () => {
    const link = new Link({ pictures }).run(3000);
    link.silent = true;
    link.run(30_000);
    assert.match(link.reason, /nothing came from the machine/);
    assert.ok(link.now <= 3000 + 9000, `took ${link.now - 3000} ms`);
  });
}

test("a still screen whose pings stop reaching the machine connects again", () => {
  const link = new Link({ pictures: false }).run(10_000);
  assert.equal(link.reason, null);
  link.uplink = 0;
  link.run(30_000);
  assert.match(link.reason, /nothing came|answered no ping/);
  assert.ok(link.now <= 10_000 + 9000, `took ${link.now - 10_000} ms`);
});

// An older machine pings the page instead of answering its pings.
test("a machine that does not answer pings is not expected to", () => {
  const link = new Link({ answers: false, uplink: 0 }).run(60_000);
  assert.equal(link.reason, null);
});

test("a page that slept does not count the time as unanswered", () => {
  const link = new Link().run(3000);
  link.uplink = 0;
  link.run(3000);
  // The page does not run for 30 s, then wakes and finds the link working.
  link.now += 30_000;
  link.live.woke(link.now);
  link.uplink = 10e6;
  link.run(20_000);
  assert.equal(link.reason, null);
});
