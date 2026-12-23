// Controls a Chromium page through the DevTools Protocol with touch emulation.
// Start Chromium with --remote-debugging-port=9222. Requires Node 22 or newer.
//
//   node drive.mjs '<JSON list of steps>'
//
// Steps:
//   ["nav", url]                     open url and wait 2 seconds
//   ["eval", expression]             run JavaScript in the page and print its value
//   ["shot", file]                   save a screenshot of the page as PNG
//   ["sleep", ms]                    wait
//   ["touch", from, to, moves, ms]   drag one or more fingers. Give one [x, y]
//                                    pair per finger in both from and to, in CSS
//                                    pixels. Fingers touch down one after
//                                    another, then move together in `moves`
//                                    steps (default 10). Touchdowns and moves
//                                    are `ms` apart (default 16).
import fs from "node:fs";

const targets = await (await fetch("http://127.0.0.1:9222/json")).json();
const page = targets.find((target) => target.type === "page");
const socket = new WebSocket(page.webSocketDebuggerUrl);
await new Promise((resolve) => (socket.onopen = resolve));

let lastId = 0;
const pending = new Map();
socket.onmessage = (message) => {
  const reply = JSON.parse(message.data);
  pending.get(reply.id)?.(reply);
  pending.delete(reply.id);
};
const send = (method, params = {}) =>
  new Promise((resolve) => {
    const id = ++lastId;
    pending.set(id, resolve);
    socket.send(JSON.stringify({ id, method, params }));
  });
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

await send("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 5 });

for (const [kind, a, b, c, d] of JSON.parse(process.argv[2])) {
  if (kind === "nav") {
    await send("Page.navigate", { url: a });
    await sleep(2000);
  } else if (kind === "eval") {
    const reply = await send("Runtime.evaluate", { expression: a, awaitPromise: true, returnByValue: true });
    console.log(JSON.stringify(reply.result?.result?.value ?? reply.result));
  } else if (kind === "shot") {
    const reply = await send("Page.captureScreenshot", { format: "png" });
    fs.writeFileSync(a, Buffer.from(reply.result.data, "base64"));
  } else if (kind === "sleep") {
    await sleep(a);
  } else if (kind === "touch") {
    const [from, to, moves = 10, ms = 16] = [a, b, c, d];
    const at = (t) =>
      from.map(([x, y], finger) => ({ id: finger, x: x + (to[finger][0] - x) * t, y: y + (to[finger][1] - y) * t }));
    for (let fingers = 1; fingers <= from.length; fingers++) {
      await send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: at(0).slice(0, fingers) });
      await sleep(ms);
    }
    for (let move = 1; move <= moves; move++) {
      await send("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: at(move / moves) });
      await sleep(ms);
    }
    await send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  } else {
    throw new Error(`unknown step ${kind}`);
  }
}
socket.close();
