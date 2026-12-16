// What happened to the connection, for someone to copy from the page's
// settings: a phone has no developer tools at hand. It keeps no addresses,
// names, typed text or pictures.

const STORE = "tileception-handoff-journal";
const MOST = 400;
const SAVE_MS = 1000;

const stamp = (date = new Date()) => {
  const two = (value) => String(value).padStart(2, "0");
  return `${date.getFullYear()}-${two(date.getMonth() + 1)}-${two(date.getDate())} ${two(date.getHours())}:${two(date.getMinutes())}:${two(date.getSeconds())}.${String(date.getMilliseconds()).padStart(3, "0")}`;
};

class Journal {
  #lines = [];
  #saving = 0;

  constructor() {
    try {
      const kept = JSON.parse(localStorage.getItem(STORE) ?? "[]");
      if (Array.isArray(kept)) this.#lines = kept.filter((line) => typeof line === "string");
    } catch {}
    this.note("page opened");
    document.addEventListener("visibilitychange", () => this.note(`page ${document.visibilityState}`));
    for (const type of ["online", "offline"]) window.addEventListener(type, () => this.note(`browser says ${type}`));
    for (const type of ["freeze", "resume"]) document.addEventListener(type, () => this.note(`browser: page ${type}`));
    navigator.connection?.addEventListener?.("change", () => this.note(`network is now ${network()}`));
    window.addEventListener("error", (event) => this.note(`error: ${event.message} at ${event.lineno}:${event.colno}`));
    window.addEventListener("unhandledrejection", (event) => this.note(`error: ${event.reason?.message ?? event.reason}`));
    // The last lines count most when the page goes.
    window.addEventListener("pagehide", () => this.#save());
  }

  note(text) {
    this.#lines.push(`${stamp()} ${text}`);
    if (this.#lines.length > MOST) this.#lines.splice(0, this.#lines.length - MOST);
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
      ["Page", `${innerWidth}x${innerHeight} at ${devicePixelRatio}, ${document.visibilityState}, ${network()}`],
      ...facts,
    ];
    return ["Tileception connection report", ...now.map(([name, value]) => `${name}: ${value}`), "", ...this.#lines].join("\n");
  }
}

function network() {
  const connection = navigator.connection;
  return connection ? [connection.type, connection.effectiveType].filter(Boolean).join(" ") : "network unknown";
}

export const journal = new Journal();
export const ago = (moment) => (moment ? `${((performance.now() - moment) / 1000).toFixed(1)} s ago` : "never");
