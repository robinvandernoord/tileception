// Whether a connection to the machine still works in both directions. The
// page tells it what came, what it wrote and what the browser took, and asks
// it every second whether to connect again. It keeps no timers and reads no
// clock of its own, so tests can run it with made-up times
// (tests/liveness.test.mjs).

// A machine that says nothing for this long is gone, whatever the browser
// still thinks of the connection: it can take half a minute to notice. One
// that answers pings may have nothing else to say, so its time counts only
// from when the browser took the oldest ping it has not answered (ms).
export const SILENT_MS = 6000;
// Writes to the stream that the browser took none of for this long, while
// the page runs, are stuck: the machine hears nothing more on this stream,
// not even pings, while what it sends still arrives here. A new connection
// gets them going again (ms).
export const STUCK_MS = 5000;
// A machine that answers pings and left one unanswered for this long after
// the browser took it does not hear this page, though what it sends still
// comes: the page's pings, input and answers to pictures are lost on the
// way. A new connection gets them going again, where waiting showed the
// machine's pictures standing still until it gave up after 20 s (ms).
export const UNANSWERED_MS = 6000;
// The machine answers a ping before what it has yet to send, but after what
// is already on its way: the bridge's QUIC send window (512 KiB,
// tileception_handoff::bridge) and the socket buffers between the machine
// and the bridge. While what comes still moves, a ping's answer may wait
// behind up to this many bytes that the machine sent before the ping
// reached it, as in a slow download of a copied item (bytes).
export const QUEUED_BYTES = 1024 * 1024;
// What comes still moves while something came this recently (ms).
export const MOVING_MS = 1500;

export class Liveness {
  // When something last came from the machine, and how many bytes came.
  heard = 0;
  received = 0;
  // The machine answers pings, and when it last did.
  answers = false;
  answered = 0;
  // Writes the browser has not taken yet, their bytes, the bytes it took,
  // and when it last took one (or when one started waiting).
  writing = 0;
  waiting = 0;
  sent = 0;
  wrote = 0;
  // The pings not answered yet, oldest first: when the browser took each,
  // or null while it waits behind what was written before it, and how many
  // bytes had come by then.
  #pings = [];

  // The connection is up: `answers` when the machine answers pings.
  linked(now, answers) {
    this.heard = this.answered = now;
    this.answers = answers;
    this.#pings = [];
  }

  // `bytes` came from the machine.
  hear(now, bytes = 0) {
    this.heard = now;
    this.received += bytes;
  }

  // The machine answered the oldest ping.
  answer(now) {
    this.answered = now;
    this.#pings.shift();
  }

  // A ping was written; call what this returns once the browser took the
  // write that carries it. A ping counts as unanswered only from then: one
  // behind a large paste reaches the machine only after the paste, however
  // well the connection works.
  ping() {
    const ping = { taken: null, received: 0 };
    this.#pings.push(ping);
    return (now) => {
      ping.taken = now;
      ping.received = this.received;
    };
  }

  // A write of `bytes` waits for the browser to take it.
  write(now, bytes) {
    if (!this.writing) {
      this.wrote = now;
    }
    this.writing++;
    this.waiting += bytes;
  }

  // The browser took a write of `bytes`, or `failed` it.
  took(now, bytes, failed = false) {
    this.writing--;
    this.waiting -= bytes;
    if (!failed) {
      this.sent += bytes;
      this.wrote = now;
    }
  }

  // The page did not run until `now`: what came meanwhile is still to be
  // read, and what waits to be sent had no chance to go.
  woke(now) {
    this.heard = this.answered = now;
    if (this.writing) {
      this.wrote = now;
    }
    for (const ping of this.#pings) {
      if (ping.taken !== null) {
        ping.taken = now;
      }
    }
  }

  // Why to connect again at `now`, or null while the connection works.
  check(now) {
    // The oldest ping not answered yet, if the browser took it.
    const oldest = this.#pings[0];
    const waited = oldest?.taken ?? null;
    let silent = now - this.heard;
    if (this.answers) {
      // Pings that wait behind a large paste ask nothing yet, and the
      // machine sends nothing unasked when its screen stands still.
      silent = waited === null ? 0 : Math.min(silent, now - waited);
    }
    if (silent > SILENT_MS) {
      return `nothing came from the machine for ${seconds(now - this.heard)}${this.answers ? ", not even answers to pings" : ""}`;
    }
    // Its answer may still wait behind what the machine sent before the
    // ping reached it, while that keeps coming: all of it comes after the
    // browser took the ping.
    const queued =
      waited !== null &&
      now - this.heard < MOVING_MS &&
      this.received - oldest.received < QUEUED_BYTES;
    if (
      this.answers &&
      waited !== null &&
      now - waited > UNANSWERED_MS &&
      !queued
    ) {
      return `the machine answered no ping for ${seconds(now - waited)} after the browser took it, so it does not hear this page`;
    }
    const stuck = this.writing ? now - this.wrote : 0;
    if (stuck > STUCK_MS) {
      return `sending is stuck: the browser took nothing for ${seconds(stuck)}`;
    }
    return null;
  }

  // What waits to be sent, in words; `ago` says how long ago a moment was.
  sending(ago) {
    if (!this.writing) {
      return `${this.sent} bytes sent, nothing waits, last taken ${ago(this.wrote)}`;
    }
    return `${this.sent} bytes sent, ${this.writing} writes of ${this.waiting} bytes wait, last taken ${ago(this.wrote)}`;
  }
}

function seconds(ms) {
  return `${(ms / 1000).toFixed(1)} s`;
}
