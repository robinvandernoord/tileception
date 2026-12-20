// What happened to the connection, for someone to copy from the page's
// settings: a phone has no developer tools at hand. It keeps no addresses,
// names, typed text or pictures.

const STORE = "tileception-handoff-journal";
const MOST = 400;
const SAVE_MS = 1000;

// A date and time to the millisecond, like 2026-12-17 09:05:03.042.
function stamp(date = new Date()) {
  const day = [
    date.getFullYear(),
    padded(date.getMonth() + 1, 2),
    padded(date.getDate(), 2),
  ].join("-");
  const time = [
    padded(date.getHours(), 2),
    padded(date.getMinutes(), 2),
    padded(date.getSeconds(), 2),
  ].join(":");
  return `${day} ${time}.${padded(date.getMilliseconds(), 3)}`;
}

// A number with leading zeros up to `digits` digits.
function padded(value, digits) {
  return String(value).padStart(digits, "0");
}

class Journal {
  #lines = [];
  #saving = 0;

  constructor() {
    try {
      const kept = JSON.parse(localStorage.getItem(STORE) ?? "[]");
      if (Array.isArray(kept)) {
        this.#lines = kept.filter((line) => typeof line === "string");
      }
    } catch {}
    this.note("page opened");
    document.addEventListener("visibilitychange", () =>
      this.note(`page ${document.visibilityState}`),
    );
    for (const type of ["online", "offline"]) {
      window.addEventListener(type, () => this.note(`browser says ${type}`));
    }
    for (const type of ["freeze", "resume"]) {
      document.addEventListener(type, () => this.note(`browser: page ${type}`));
    }
    navigator.connection?.addEventListener?.("change", () =>
      this.note(`network is now ${network()}`),
    );
    window.addEventListener("error", (event) =>
      this.note(`error: ${event.message} at ${event.lineno}:${event.colno}`),
    );
    window.addEventListener("unhandledrejection", (event) =>
      this.note(`error: ${event.reason?.message ?? event.reason}`),
    );
    // The last lines count most when the page goes.
    window.addEventListener("pagehide", () => this.#save());
  }

  note(text) {
    this.#lines.push(`${stamp()} ${text}`);
    if (this.#lines.length > MOST) {
      this.#lines.splice(0, this.#lines.length - MOST);
    }
    this.#saving ||= setTimeout(() => this.#save(), SAVE_MS);
  }

  #save() {
    clearTimeout(this.#saving);
    this.#saving = 0;
    try {
      localStorage.setItem(STORE, JSON.stringify(this.#lines));
    } catch {}
  }

  // `facts` is how things are now, as [name, value] pairs.
  text(facts) {
    const now = [
      ["Made", stamp()],
      ["Browser", navigator.userAgent],
      [
        "Page",
        `${innerWidth}x${innerHeight} at ${devicePixelRatio}, ${document.visibilityState}, ${network()}`,
      ],
      ...facts,
    ];
    return scrub(
      [
        "Tileception connection report",
        ...now.map(([name, value]) => `${name}: ${value}`),
        "",
        ...this.#lines,
      ].join("\n"),
    );
  }
}

// Takes out addresses and host names, which the browser's own error messages
// can contain. Times such as 22:49:34 have neither letters nor "::", so stay.
export function scrub(text) {
  return (
    text
      .replace(/\b[a-z][a-z0-9+.-]*:\/\/[^\s)'"]+/gi, "<address>")
      .replace(/\b\d{1,3}(?:\.\d{1,3}){3}(?::\d+)?\b/g, "<address>")
      // Not error names such as net::ERR_QUIC_PROTOCOL_ERROR.
      .replace(
        /(?<![\w:])\[?[0-9a-f]*(?::[0-9a-f]*){2,7}\]?(?::\d+)?(?![\w:])/gi,
        (match) => (/::|[a-f]/i.test(match) ? "<address>" : match),
      )
      .replace(
        /\b[\w-]+(?:\.[\w-]+)*\.(?:local|lan|home|internal)\b/gi,
        "<address>",
      )
  );
}

function network() {
  const connection = navigator.connection;
  return connection
    ? [connection.type, connection.effectiveType].filter(Boolean).join(" ")
    : "network unknown";
}

export const journal = new Journal();
// How long ago a moment of performance.now() was, for the journal.
export function ago(moment) {
  if (!moment) {
    return "never";
  } else {
    const seconds = (performance.now() - moment) / 1000;
    return `${seconds.toFixed(1)} s ago`;
  }
}
