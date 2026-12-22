// The page of Tileception's browser client: home screen, settings panel,
// toasts. It works only through the Client of client.js (see README.md)
// and never touches the protocol.
import { Client, SENDING_OFF } from "./client.js";

// The element with an id.
function $(id) {
  return document.getElementById(id);
}

// Every element in `scope` that matches a selector.
function $$(selector, scope = document) {
  return Array.from(scope.querySelectorAll(selector));
}
const root = document.documentElement;
const body = document.body;
const reduced = matchMedia("(prefers-reduced-motion: reduce)");
const EASE = "cubic-bezier(.7,0,.15,1)";
const DUR = 520;

/* ---------- Preferences kept in this browser ---------- */
const STORE = "tileception-web:ui";
const prefs = Object.assign(
  { decoder: "auto", touch: "direct", scheme: "dark", switches: {} },
  readPrefs(),
);
function readPrefs() {
  try {
    return JSON.parse(localStorage.getItem(STORE)) || {};
  } catch {
    return {};
  }
}
function savePrefs() {
  try {
    localStorage.setItem(STORE, JSON.stringify(prefs));
  } catch {
    /* private mode */
  }
}

/* ---------- Appearance ---------- */
const deviceLight = matchMedia("(prefers-color-scheme: light)");
function applyTheme() {
  const light =
    prefs.scheme === "light" ||
    (prefs.scheme === "device" && deviceLight.matches);
  if (light) {
    root.dataset.scheme = "light";
  } else {
    delete root.dataset.scheme;
  }
}
deviceLight.addEventListener("change", applyTheme);
applyTheme();

/* ---------- Posture: the pointer decides targets, the panel's form follows ---------- */
const coarse = matchMedia("(pointer: coarse)");
function setPosture() {
  root.dataset.posture = coarse.matches ? "touch" : "mouse";
}
setPosture();
function wantTile() {
  return root.dataset.posture === "mouse" && innerWidth >= 820;
}

/* ---------- The client ---------- */
let client = null;
let ready;
try {
  client = new Client();
  ready = client.ready;
} catch (e) {
  ready = Promise.reject(e);
}
let unavailable = false; // the browser cannot run the client
let state = "idle"; // the client's last state
let active = null; // the machine being reached or connected
let onDesk = null; // the machine whose windows are shown, or null
let windowCount = 0;
let enterTimer = 0;

const stage = $("stage"),
  pill = $("pill"),
  panel = $("panel");
const tile = $("tile"),
  sheet = $("sheet");
const addForm = $("add"),
  pairForm = $("pair");
const address = $("address"),
  code = $("code");
const connectBtn = $("connect"),
  pairBtn = $("pair-btn");

function machines() {
  if (!client) {
    return [];
  }
  try {
    return client.machines() || [];
  } catch {
    return [];
  }
}
function nameOf(m) {
  return (m && (m.name || m.address)) || "your machine";
}
function isActive(m) {
  return (
    !!active &&
    (m.id === active.id || (!!m.address && m.address === active.address))
  );
}

/* ---------- Small DOM helpers ---------- */
function el(tag, cls, text) {
  const e = document.createElement(tag);
  if (cls) {
    e.className = cls;
  }
  if (text != null) {
    e.textContent = text;
  }
  return e;
}
function glyph(icon) {
  const g = el("span", "glyph");
  g.setAttribute("aria-hidden", "true");
  g.innerHTML = `<svg width="18" height="18"><use href="#${icon}"/></svg>`;
  return g;
}
function play(node, cls) {
  node.classList.remove("enter-forward", "enter-back", "arrive", "step-in");
  void node.offsetWidth;
  node.classList.add(cls);
}

/* Short label for when a machine was last used. */
function when(lastUsed) {
  if (lastUsed == null) {
    return "";
  }
  const d = new Date(lastUsed);
  if (Number.isNaN(d.getTime())) {
    return "";
  }
  const day = 86400000;
  const midnight = new Date();
  midnight.setHours(0, 0, 0, 0);
  const days = Math.ceil((midnight - d) / day);
  if (days <= 0) {
    return "Today";
  } else if (days === 1) {
    return "Yesterday";
  } else if (days < 7) {
    return `${days} days ago`;
  } else if (days < 14) {
    return "Last week";
  } else if (days < 60) {
    return `${Math.floor(days / 7)} weeks ago`;
  } else {
    return d.toLocaleDateString(undefined, {
      month: "long",
      year: "numeric",
    });
  }
}

/* ---------- Remembered machines: the dock and the Machines pane ---------- */
function renderMachines() {
  const list = machines();
  const busy = state === "connecting";
  const locked =
    unavailable ||
    ["connecting", "code", "pairing"].includes(state) ||
    enterTimer !== 0;

  const home = $("home-machines");
  home.textContent = "";
  for (const m of list) {
    const li = el("li");
    const b = el("button", "machine");
    b.type = "button";
    const seen = when(m.lastUsed);
    b.setAttribute(
      "aria-label",
      `Connect to ${nameOf(m)}, ${m.address}${seen ? ", " + seen.toLowerCase() : ""}`,
    );
    const current = isActive(m) && state !== "idle" && state !== "error";
    if (current) {
      b.setAttribute("aria-current", "true");
    }
    if (current && busy) {
      b.dataset.busy = "";
    }
    b.disabled = locked;
    b.appendChild(glyph("i-desktop"));
    const who = el("span", "who");
    who.appendChild(el("span", "name", nameOf(m)));
    who.appendChild(el("span", "addr", m.address));
    b.appendChild(who);
    b.appendChild(el("span", "when", seen));
    b.appendChild(el("span", "busy", "Connecting"));
    b.addEventListener("click", () => connect(m.address));
    li.appendChild(b);
    home.appendChild(li);
  }
  stage.classList.toggle("solo", list.length === 0);

  const box = $("settings-machines");
  box.textContent = "";
  if (!list.length) {
    box.appendChild(
      el("p", "empty", "No machines yet. Machines you connect to appear here."),
    );
  }
  for (const m of list) {
    const row = el("div", "row");
    row.appendChild(glyph("i-desktop"));
    const t = el("span", "text");
    t.appendChild(el("span", "label", nameOf(m)));
    const seen = when(m.lastUsed);
    t.appendChild(
      el("span", "addr", m.address + (seen ? ", " + seen.toLowerCase() : "")),
    );
    row.appendChild(t);
    const f = el("button", "btn quiet", "Forget");
    f.type = "button";
    f.setAttribute("aria-label", "Forget " + nameOf(m));
    f.addEventListener("click", () => forget(m));
    row.appendChild(f);
    box.appendChild(row);
  }
}

function forget(m) {
  const index = machines().findIndex((x) => x.id === m.id);
  const record = client.forget(m.id);
  renderMachines();
  toast("Forgot " + nameOf(m), () => {
    client.restore(record);
    renderMachines();
  });
  const rows = $$("#settings-machines button");
  const next = rows[Math.min(Math.max(index, 0), rows.length - 1)];
  (next || $("pane-title")).focus({ preventScroll: true });
}

/* ---------- The card: the address form, or the code step while pairing ---------- */
function moveNotice(form) {
  form.querySelector(".notice-slot").appendChild($("error"));
}
function showError(text) {
  $("error-text").textContent = text;
  $("error").hidden = false;
}
function clearError() {
  $("error").hidden = true;
  address.removeAttribute("aria-invalid");
  code.removeAttribute("aria-invalid");
}
function showStep(step) {
  const pairing = step === "pair";
  if (pairForm.hidden === !pairing) {
    return;
  }
  addForm.hidden = pairing;
  pairForm.hidden = !pairing;
  moveNotice(pairing ? pairForm : addForm);
  play(pairing ? pairForm : addForm, pairing ? "step-in" : "enter-back");
  if (pairing) {
    code.value = "";
    code.focus({ preventScroll: true });
  }
}
function setBusy(button, on) {
  if (on) {
    button.dataset.busy = "";
    button.setAttribute("aria-disabled", "true");
  } else {
    delete button.dataset.busy;
    button.removeAttribute("aria-disabled");
  }
}
function syncCard() {
  const connecting = state === "connecting";
  setBusy(connectBtn, connecting);
  $("connect-label").textContent = connecting ? "Connecting" : "Connect";
  connectBtn.disabled = unavailable;
  setBusy(pairBtn, state === "pairing");
}

function connect(addr) {
  if (
    unavailable ||
    state === "connecting" ||
    state === "pairing" ||
    enterTimer
  ) {
    return;
  }
  clearError();
  addr = addr.trim();
  if (!addr) {
    stage.dataset.state = "error";
    address.setAttribute("aria-invalid", "true");
    showError("Enter the address of your Tileception machine.");
    address.focus();
    return;
  }
  ready.then(
    () => client.connect(addr),
    () => {},
  );
}
addForm.addEventListener("submit", (e) => {
  e.preventDefault();
  connect(address.value);
});
address.addEventListener("input", () => {
  if (unavailable) {
    return;
  }
  address.removeAttribute("aria-invalid");
  if (stage.dataset.state === "error") {
    clearError();
    stage.dataset.state = "idle";
  }
});

pairForm.addEventListener("submit", (e) => {
  e.preventDefault();
  if (state !== "code") {
    return;
  }
  const digits = code.value.replace(/\D/g, "");
  if (digits.length !== 6) {
    code.setAttribute("aria-invalid", "true");
    showError(`Enter the 6-digit code shown on ${nameOf(active)}.`);
    code.focus();
    return;
  }
  clearError();
  client.enterCode(digits);
});
code.addEventListener("input", () => {
  const digits = code.value.replace(/\D/g, "").slice(0, 6);
  if (code.value !== digits) {
    code.value = digits;
  }
  code.removeAttribute("aria-invalid");
  $("error").hidden = true;
});
$("pair-cancel").addEventListener("click", () => client.disconnect());

/* ---------- Client state: which view, what the card says ---------- */
function onState({ state: next, machine, error }) {
  const prev = state;
  state = next;
  if (machine) {
    active = machine;
  }

  switch (next) {
    case "idle":
      cancelEnter();
      if (onDesk) {
        leaveDesk(true);
      }
      showStep("add");
      stage.dataset.state = "idle";
      active = null;
      break;
    case "connecting":
      clearError();
      showStep("add");
      stage.dataset.state = "connecting";
      say("Connecting to " + nameOf(active));
      break;
    case "code":
      clearError();
      $("pair-title").textContent = `Type the code shown on ${nameOf(active)}`;
      showStep("pair");
      stage.dataset.state = "code";
      say(`Type the code shown on ${nameOf(active)}`);
      break;
    case "pairing":
      stage.dataset.state = "connecting";
      break;
    case "connected":
    case "linked":
      if (prev !== "connected" && prev !== "linked") {
        windowCount = 0;
      }
      syncMode();
      if (!onDesk && !enterTimer) {
        stage.dataset.state = "connected";
        enterTimer = setTimeout(
          () => {
            enterTimer = 0;
            enterDesk();
          },
          reduced.matches ? 150 : 650,
        );
      }
      break;
    case "error":
      cancelEnter();
      if (onDesk) {
        leaveDesk(false);
      }
      showStep("add");
      stage.dataset.state = "error";
      showError(error || "Could not connect.");
      say(error || "Could not connect.");
      break;
  }
  syncCard();
  renderMachines();
  renderStatus();
  syncDeskEmpty();
}
function cancelEnter() {
  clearTimeout(enterTimer);
  enterTimer = 0;
}

/* ---------- Connected: the machine's windows fill the main area ---------- */
const deskView = $("desk-view"),
  home = $("home");
function enterDesk() {
  if (state !== "connected" && state !== "linked") {
    return;
  }
  onDesk = active || { name: "your machine" };
  home.hidden = true;
  deskView.hidden = false;
  deskView.setAttribute("aria-label", "Windows shared from " + nameOf(onDesk));
  body.classList.add("on-desk");
  syncScreen();
  play(deskView, "arrive");
  if (openAs === "sheet") {
    closeSheet(true);
  }
  if (openAs !== "tile") {
    pill.focus({ preventScroll: true });
  }
  syncPill();
  renderStatus();
  renderMachines();
  syncDeskEmpty();
  say("Connected to " + nameOf(onDesk));
}
function leaveDesk(announce) {
  const name = nameOf(onDesk);
  onDesk = null;
  if (document.fullscreenElement) {
    document.exitFullscreen().catch(() => {});
  }
  deskView.hidden = true;
  body.classList.remove("on-desk", "is-screen");
  home.hidden = false;
  play(home, "enter-back");
  syncPill();
  renderStatus();
  if (!openAs) {
    pill.focus({ preventScroll: true });
  }
  if (announce) {
    toast("Disconnected from " + name);
  }
}
/* As a screen of the machine, or with one of its windows, the page is all
   picture, with the keys a phone lacks in a row below it. */
function syncScreen() {
  body.classList.toggle(
    "is-screen",
    !!onDesk && !!client && (client.extra || client.viewing),
  );
}
function syncDeskEmpty() {
  syncScreen();
  const p = $("desk-empty");
  const name = nameOf(onDesk || active);
  if (client && client.locked) {
    p.textContent = `${name} is locked. Unlock it there to go on here.`;
    p.hidden = false;
    return;
  }
  if (state === "connected" && client && client.mirroring) {
    p.hidden = true;
  } else if (state === "connected" && client && client.stopped) {
    p.textContent = `${name} shares nothing with this device until it is allowed there. On ${name}, choose Allow in the notification, or Allow again in Settings > Sharing.`;
    p.hidden = false;
  } else if (state === "connected") {
    p.textContent = `On ${name}, drag this device's card to the side of the screen where this device is.`;
    p.hidden = false;
  } else if (state === "linked" && windowCount === 0) {
    p.textContent = `On ${name}, drag a window past the screen edge where you placed this device.`;
    p.hidden = false;
  } else {
    p.hidden = true;
  }
}

function syncPill() {
  pill.setAttribute(
    "aria-label",
    onDesk ? "Settings, connected to " + nameOf(onDesk) : "Settings",
  );
  $("pill-name").textContent = onDesk ? nameOf(onDesk) : "";
  root.style.setProperty("--pill-w", pill.offsetWidth + "px");
}
new ResizeObserver(() =>
  root.style.setProperty("--pill-w", pill.offsetWidth + "px"),
).observe(pill);

/* ---------- FLIP: blocks keep their identity while the layout changes ---------- */
function rects() {
  const m = new Map();
  for (const n of $$("[data-flip]")) {
    if (n.offsetParent !== null) {
      m.set(n, n.getBoundingClientRect());
    }
  }
  return m;
}
function flip(mutate) {
  if (reduced.matches) {
    mutate();
    return;
  }
  const first = rects();
  mutate();
  rects().forEach((b, n) => {
    const a = first.get(n);
    if (!a || !a.width || !b.width || !a.height || !b.height) {
      return;
    }
    const dx = a.left - b.left,
      dy = a.top - b.top,
      sx = a.width / b.width,
      sy = a.height / b.height;
    if (
      Math.abs(dx) < 1 &&
      Math.abs(dy) < 1 &&
      Math.abs(sx - 1) < 0.01 &&
      Math.abs(sy - 1) < 0.01
    ) {
      return;
    }
    n.animate(
      [
        {
          transformOrigin: "0 0",
          transform: `translate(${dx}px,${dy}px) scale(${sx},${sy})`,
        },
        { transformOrigin: "0 0", transform: "none" },
      ],
      { duration: DUR, easing: EASE },
    );
    /* Content would stretch with the block: let it fade back in once the block
       settles. The desk keeps its content: the client draws it. */
    if (!("flipKeep" in n.dataset)) {
      for (const c of n.children) {
        c.animate(
          [{ opacity: 0 }, { opacity: 0, offset: 0.5 }, { opacity: 1 }],
          { duration: DUR },
        );
      }
    }
  });
}

/* ---------- The panel: one set of contents, a tile or a sheet ---------- */
let openAs = null; // null, "tile" or "sheet"
let currentPane = "machines";

function renderStatus() {
  const on = !!onDesk;
  $("p-conn").hidden = !on;
  $("p-idle").hidden = on;
  if (on) {
    $("s-name").textContent = nameOf(onDesk);
  }
  showLatency(client ? client.latency : null);
  syncMode();
}
/* Extend or mirror: the machine keeps the choice for this browser. */
function syncMode() {
  const can = !!(onDesk && client && client.canMirror);
  $("q-mode").hidden = !can;
  $("h-mode").hidden = !can;
  if (can) {
    check("mode", client.mirroring ? "mirror" : "extend");
  }
}
for (const r of $$('input[name="mode"]')) {
  r.addEventListener("change", () => {
    if (!client || !client.setMirror(r.value === "mirror")) {
      syncMode();
    }
  });
}
function showLatency(ms) {
  const known = typeof ms === "number" && Number.isFinite(ms);
  $("s-ms-wrap").hidden = !known;
  if (known) {
    $("s-ms").textContent = String(Math.round(ms));
  }
}

function setLayout() {
  const split = openAs === "tile" && $("tile-body").clientWidth >= 520;
  const was = panel.dataset.layout;
  panel.dataset.layout = split ? "split" : "drill";
  if (split) {
    panel.dataset.depth = "detail";
  } else if (was === "split") {
    panel.dataset.depth = "list";
  }
  markCats();
}
new ResizeObserver(() => {
  if (openAs === "tile") {
    setLayout();
  }
}).observe($("tile-body"));

function markCats() {
  for (const c of $$(".cat")) {
    if (panel.dataset.layout === "split" && c.dataset.pane === currentPane) {
      c.setAttribute("aria-current", "page");
    } else {
      c.removeAttribute("aria-current");
    }
  }
}
function showPane(name) {
  currentPane = name;
  for (const p of $$(".pane")) {
    p.hidden = p.id !== "pane-" + name;
  }
  $("pane-title").textContent = $("pane-" + name).dataset.title;
  markCats();
}
for (const c of $$(".cat")) {
  c.addEventListener("click", () => {
    showPane(c.dataset.pane);
    if (panel.dataset.layout === "drill") {
      panel.dataset.depth = "detail";
      play($("panes"), "enter-forward");
      $("pane-back").focus({ preventScroll: true });
      panel.parentElement.scrollTop = 0;
    } else {
      play($("pane-" + c.dataset.pane), "enter-forward");
    }
  });
}
$("pane-back").addEventListener("click", () => {
  panel.dataset.depth = "list";
  play(panel.querySelector(".p-body"), "enter-back");
  const c = document.querySelector(`.cat[data-pane="${currentPane}"]`);
  if (c) {
    c.focus({ preventScroll: true });
  }
});

function setExpanded(on) {
  pill.setAttribute("aria-expanded", String(on));
  pill.setAttribute("aria-controls", openAs === "tile" ? "tile" : "sheet");
}

function openTile(animate) {
  openAs = "tile";
  $("tile-body").appendChild(panel);
  panel.dataset.depth = "list";
  renderStatus();
  const mutate = () => {
    tile.hidden = false;
    body.classList.add("split");
    setLayout();
    showPane(currentPane);
  };
  if (animate === false) {
    mutate();
  } else {
    flip(mutate);
  }
  if (animate !== false && !reduced.matches) {
    /* The tile slides in from the right edge on the same curve and in the
       same time as the workspace makes room, so both move as one. */
    tile.animate(
      [{ transform: "translateX(calc(100% + 16px))" }, { transform: "none" }],
      { duration: DUR, easing: EASE },
    );
  }
  setExpanded(true);
  $("tile-title").focus({ preventScroll: true });
}
function closeTile(animate, keepFocus) {
  openAs = null;
  setExpanded(false);
  if (animate === false || reduced.matches) {
    tile.hidden = true;
    body.classList.remove("split");
  } else {
    const r = tile.getBoundingClientRect();
    flip(() => {
      body.classList.remove("split");
      tile.classList.add("leaving");
      Object.assign(tile.style, {
        left: r.left + "px",
        top: r.top + "px",
        width: r.width + "px",
        height: r.height + "px",
      });
    });
    tile
      .animate(
        [{ transform: "none" }, { transform: "translateX(calc(100% + 16px))" }],
        { duration: DUR, easing: EASE },
      )
      .finished.then(() => {
        if (openAs === "tile") {
          return;
        }
        tile.hidden = true;
        tile.classList.remove("leaving");
        tile.removeAttribute("style");
      });
  }
  if (!keepFocus) {
    pill.focus({ preventScroll: true });
  }
}

function openSheet() {
  openAs = "sheet";
  $("sheet-body").appendChild(panel);
  panel.dataset.layout = "drill";
  panel.dataset.depth = "list";
  renderStatus();
  showPane(currentPane);
  sheet.style.transform = "";
  body.classList.add("sheet-open");
  setExpanded(true);
  panel.parentElement.scrollTop = 0;
  $("sheet-title").focus({ preventScroll: true });
}
function closeSheet(keepFocus) {
  openAs = null;
  body.classList.remove("sheet-open");
  sheet.style.transform = "";
  setExpanded(false);
  if (!keepFocus) {
    pill.focus({ preventScroll: true });
  }
}
function openPanel() {
  if (wantTile()) {
    openTile();
  } else {
    openSheet();
  }
}
function closePanel(keepFocus) {
  if (openAs === "tile") {
    closeTile(true, keepFocus);
  } else if (openAs === "sheet") {
    closeSheet(keepFocus);
  }
}
/* The window changed shape or posture: keep the panel open, in the form that fits now. */
function refit() {
  if (!openAs) {
    return;
  }
  const want = wantTile() ? "tile" : "sheet";
  if (want === openAs) {
    return;
  }
  if (openAs === "tile") {
    closeTile(false, true);
    openSheet();
  } else {
    closeSheet(true);
    openTile(false);
  }
}
addEventListener("resize", refit);
coarse.addEventListener("change", () => {
  setPosture();
  refit();
});

pill.addEventListener("click", () => {
  if (openAs) {
    closePanel();
  } else {
    openPanel();
  }
});
$("tile-close").addEventListener("click", () => closeTile());
$("sheet-close").addEventListener("click", () => closeSheet());
$("scrim").addEventListener("click", () => closeSheet());
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && openAs) {
    e.preventDefault();
    closePanel();
    return;
  }
  /* Keep focus inside the sheet while it is up. */
  if (e.key === "Tab" && openAs === "sheet") {
    const f = $$("button, input", sheet).filter(
      (n) => n.offsetParent && !n.disabled && n.tabIndex >= 0,
    );
    if (!f.length) {
      return;
    }
    const first = f[0],
      last = f[f.length - 1];
    if (
      e.shiftKey &&
      (document.activeElement === first ||
        !sheet.contains(document.activeElement))
    ) {
      e.preventDefault();
      last.focus();
    } else if (!e.shiftKey && document.activeElement === last) {
      e.preventDefault();
      first.focus();
    }
  }
});

/* Drag the sheet down by its handle to close it. */
{
  const grab = $("sheet-grab");
  let y0 = null,
    dy = 0;
  grab.addEventListener("pointerdown", (e) => {
    if (e.target.closest("button")) {
      return;
    }
    y0 = e.clientY;
    dy = 0;
    sheet.classList.add("dragging");
    grab.setPointerCapture(e.pointerId);
  });
  grab.addEventListener("pointermove", (e) => {
    if (y0 === null) {
      return;
    }
    dy = Math.max(0, e.clientY - y0);
    sheet.style.transform = `translateY(${dy}px)`;
  });
  const end = () => {
    if (y0 === null) {
      return;
    }
    y0 = null;
    sheet.classList.remove("dragging");
    if (dy > 90) {
      closeSheet();
    } else {
      sheet.style.transform = "";
    }
  };
  grab.addEventListener("pointerup", end);
  grab.addEventListener("pointercancel", end);
}

/* ---------- Quick actions ---------- */
$("q-fs").addEventListener("click", () => {
  if (document.fullscreenElement) {
    document.exitFullscreen().catch(() => {});
    return;
  }
  if (!document.fullscreenEnabled || !root.requestFullscreen) {
    toast("This browser does not support full screen");
    return;
  }
  root
    .requestFullscreen()
    .catch(() =>
      toast(
        "This browser blocked full screen. Check site settings and try again.",
      ),
    );
});
document.addEventListener("fullscreenchange", () => {
  $("q-fs-label").textContent = document.fullscreenElement
    ? "Exit full screen"
    : "Full screen";
});
$("q-paste").addEventListener("click", () => {
  const name = nameOf(onDesk);
  if (!navigator.clipboard || !navigator.clipboard.readText) {
    toast(
      "This browser cannot read the clipboard. Paste with your keyboard instead.",
    );
    return;
  }
  navigator.clipboard.readText().then(
    (text) => {
      if (!text) {
        toast("This device's clipboard is empty");
        return;
      }
      client.pasteText(text);
      toast(`Copied to ${name}'s clipboard. Paste there as usual.`);
    },
    () =>
      toast(
        `This browser blocked clipboard access. Allow clipboard access to send text to ${name}.`,
      ),
  );
});
$("q-kbd").addEventListener("click", () => {
  if (openAs === "sheet") {
    closeSheet(true);
  }
  if (client.showKeyboard()) {
    toast("Typing goes to " + nameOf(onDesk));
  }
});
/* The keyboard button next to the windows: shows or hides the on-screen
   keyboard without opening the panel. Pressing it must not take the focus
   from the keyboard's own field, or the keyboard would close first. */
const keysButton = $("keys-button");
keysButton.addEventListener("pointerdown", (e) => e.preventDefault());
keysButton.addEventListener("click", () => {
  keysButton.setAttribute("aria-pressed", String(client.showKeyboard()));
});
document.addEventListener("focusout", () => {
  requestAnimationFrame(() => {
    if (!document.activeElement || document.activeElement === document.body) {
      keysButton.setAttribute("aria-pressed", "false");
    }
  });
});
/* The key strip. Like the keyboard button, it leaves the focus alone. */
for (const b of $$("#strip button")) {
  b.addEventListener("mousedown", (e) => e.preventDefault());
  b.addEventListener("click", () => {
    if (b.dataset.strip === "right") {
      client.rightClick();
    } else {
      client.stripKey(b.dataset.strip);
    }
  });
}
function showStrip(keys) {
  for (const b of $$("#strip button[aria-pressed]")) {
    const held = keys[b.dataset.strip];
    b.setAttribute("aria-pressed", String(!!held));
    b.classList.toggle("locked", held === "held");
  }
}
/* A new GitHub issue with the report in it, read there before it is sent. A
   link holds only so much, so the oldest lines are left out first. */
const ISSUES = "https://github.com/robinvandernoord/tileception/issues/new";
const LONGEST_LINK = 7000;

// The link to a new issue with `report` (a list of lines) in it.
function issueLink(report) {
  const body = [
    "**What happened?**",
    "",
    "",
    "",
    "**Connection report** (excludes addresses, names and typed text). Review it before sending.",
    "",
    "```",
    ...report,
    "```",
  ].join("\n");
  const query = new URLSearchParams({
    title: "Web: ",
    labels: "feedback",
    body,
  });
  return `${ISSUES}?${query}`;
}

// The report with its `count` oldest journal lines left out. The facts at the
// top, up to the first empty line, always stay.
function shortenedReport(lines, count) {
  if (count === 0) {
    return lines;
  }
  const facts = lines.indexOf("") + 1;
  const older = lines.slice(0, facts);
  const newer = lines.slice(facts + count);
  return [...older, `(${count} older lines left out)`, ...newer];
}

function reportOnGitHub() {
  const report = client
    ? client.report()
    : "This browser cannot run the client.";
  const lines = report.split("\n");
  const journalLines = lines.length - (lines.indexOf("") + 1);

  let leftOut = 0;
  let link = issueLink(lines);
  while (link.length > LONGEST_LINK && leftOut < journalLines) {
    leftOut += 1;
    link = issueLink(shortenedReport(lines, leftOut));
  }
  window.open(link, "_blank", "noopener");
}

for (const button of $$("[data-report]")) {
  button.addEventListener("click", reportOnGitHub);
}
$("copy-report").addEventListener("click", async () => {
  const text = client ? client.report() : "This browser cannot run the client.";
  $("report-text").value = text;
  try {
    await navigator.clipboard.writeText(text);
    toast("Copied the connection report");
  } catch {
    /* Without clipboard access: shown, to select and copy by hand. */
    $("report-row").hidden = false;
    $("report-text").select();
    toast("This browser blocked copying. Copy the text below instead.");
  }
});
$("q-disc").addEventListener("click", () => {
  if (openAs) {
    closePanel(true);
  }
  client.disconnect();
});
/* A paste anywhere on the page while windows are shared goes to the machine.
   The client's own handlers win: they mark the event as handled. */
document.addEventListener("paste", (e) => {
  if (state !== "linked" || e.defaultPrevented) {
    return;
  }
  const text = e.clipboardData && e.clipboardData.getData("text/plain");
  if (!text) {
    return;
  }
  e.preventDefault();
  if (client.option("clipboardOut")) {
    client.pasteText(text);
  } else {
    toast(SENDING_OFF);
  }
});

/* ---------- Settings controls ---------- */
function check(name, value) {
  const r = document.querySelector(`input[name="${name}"][value="${value}"]`);
  if (r) {
    r.checked = true;
  }
}
check("decoder", prefs.decoder);
check("touch", prefs.touch);
check("scheme", prefs.scheme);
for (const name of ["decoder", "touch"]) {
  for (const r of $$(`input[name="${name}"]`)) {
    r.addEventListener("change", () => {
      prefs[name] = r.value;
      savePrefs();
      if (client) {
        client.setOption(name, r.value);
      }
    });
  }
}
for (const r of $$('input[name="scheme"]')) {
  r.addEventListener("change", () => {
    prefs.scheme = r.value;
    savePrefs();
    applyTheme();
  });
}
/* The switches the client takes; the others are only remembered here. */
const CLIENT_SWITCHES = ["clipboardOut", "clipboardIn"];
for (const s of $$(".switch[data-pref]")) {
  const saved = prefs.switches[s.dataset.pref];
  if (typeof saved === "boolean") {
    s.setAttribute("aria-checked", String(saved));
  }
  s.addEventListener("click", () => {
    const on = s.getAttribute("aria-checked") !== "true";
    s.setAttribute("aria-checked", String(on));
    prefs.switches[s.dataset.pref] = on;
    savePrefs();
    if (client && CLIENT_SWITCHES.includes(s.dataset.pref)) {
      client.setOption(s.dataset.pref, on);
    }
  });
}

/* ---------- Toast and announcements ---------- */
let toastTimer = 0,
  undoAction = null;
function toast(text, undo) {
  $("toast-text").textContent = text;
  undoAction = undo || null;
  $("toast-undo").hidden = !undo;
  $("toast").hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(
    () => {
      $("toast").hidden = true;
      undoAction = null;
    },
    undo ? 6000 : 3200,
  );
}
$("toast-undo").addEventListener("click", () => {
  const act = undoAction;
  undoAction = null;
  $("toast").hidden = true;
  if (act) {
    act();
  }
});
function say(text) {
  const a = $("announce");
  a.textContent = "";
  setTimeout(() => {
    a.textContent = text;
  }, 30);
}

/* ---------- Start ---------- */
moveNotice(addForm);
renderMachines();
renderStatus();
syncPill();
showPane(currentPane);
syncCard();

if (client) {
  client.addEventListener("state", (e) => onState(e.detail));
  client.addEventListener("latency", (e) => showLatency(e.detail.ms));
  client.addEventListener("windows", (e) => {
    windowCount = e.detail.count;
    syncDeskEmpty();
  });
  client.addEventListener("strip", (e) => showStrip(e.detail.keys));
  client.addEventListener("toast", (e) => toast(e.detail.text));
}
ready.then(
  () => {
    client.attach($("desk"));
    client.setOption("decoder", prefs.decoder);
    client.setOption("touch", prefs.touch);
    for (const name of CLIENT_SWITCHES) {
      client.setOption(
        name,
        document
          .querySelector(`.switch[data-pref="${name}"]`)
          .getAttribute("aria-checked") === "true",
      );
    }
    renderMachines();
  },
  (err) => {
    unavailable = true;
    showError((err && err.message) || String(err));
    stage.dataset.state = "error";
    syncCard();
    renderMachines();
  },
);

/* ---------- Installed as an app ---------- */
/* The service worker keeps the last copy of the page, so an installed page
   opens when web.tileception.space cannot be reached; it always tries the
   site first (sw.js). */
if ("serviceWorker" in navigator) {
  navigator.serviceWorker.register("sw.js").catch(() => {
    /* the page works without it */
  });
}
