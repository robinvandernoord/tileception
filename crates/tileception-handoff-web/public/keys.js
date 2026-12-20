// Keys as Linux input codes, which handoff sends: the machine's keyboard
// layout decides what they type, as it does for its own keyboard.

const CODES = {
  Escape: 1,
  Digit1: 2,
  Digit2: 3,
  Digit3: 4,
  Digit4: 5,
  Digit5: 6,
  Digit6: 7,
  Digit7: 8,
  Digit8: 9,
  Digit9: 10,
  Digit0: 11,
  Minus: 12,
  Equal: 13,
  Backspace: 14,
  Tab: 15,
  KeyQ: 16,
  KeyW: 17,
  KeyE: 18,
  KeyR: 19,
  KeyT: 20,
  KeyY: 21,
  KeyU: 22,
  KeyI: 23,
  KeyO: 24,
  KeyP: 25,
  BracketLeft: 26,
  BracketRight: 27,
  Enter: 28,
  ControlLeft: 29,
  KeyA: 30,
  KeyS: 31,
  KeyD: 32,
  KeyF: 33,
  KeyG: 34,
  KeyH: 35,
  KeyJ: 36,
  KeyK: 37,
  KeyL: 38,
  Semicolon: 39,
  Quote: 40,
  Backquote: 41,
  ShiftLeft: 42,
  Backslash: 43,
  KeyZ: 44,
  KeyX: 45,
  KeyC: 46,
  KeyV: 47,
  KeyB: 48,
  KeyN: 49,
  KeyM: 50,
  Comma: 51,
  Period: 52,
  Slash: 53,
  ShiftRight: 54,
  NumpadMultiply: 55,
  AltLeft: 56,
  Space: 57,
  CapsLock: 58,
  F1: 59,
  F2: 60,
  F3: 61,
  F4: 62,
  F5: 63,
  F6: 64,
  F7: 65,
  F8: 66,
  F9: 67,
  F10: 68,
  NumLock: 69,
  ScrollLock: 70,
  Numpad7: 71,
  Numpad8: 72,
  Numpad9: 73,
  NumpadSubtract: 74,
  Numpad4: 75,
  Numpad5: 76,
  Numpad6: 77,
  NumpadAdd: 78,
  Numpad1: 79,
  Numpad2: 80,
  Numpad3: 81,
  Numpad0: 82,
  NumpadDecimal: 83,
  IntlBackslash: 86,
  F11: 87,
  F12: 88,
  IntlRo: 89,
  NumpadEnter: 96,
  ControlRight: 97,
  NumpadDivide: 98,
  PrintScreen: 99,
  AltRight: 100,
  Home: 102,
  ArrowUp: 103,
  PageUp: 104,
  ArrowLeft: 105,
  ArrowRight: 106,
  End: 107,
  ArrowDown: 108,
  PageDown: 109,
  Insert: 110,
  Delete: 111,
  NumpadEqual: 117,
  Pause: 119,
  IntlYen: 124,
  MetaLeft: 125,
  MetaRight: 126,
  ContextMenu: 127,
};

export function codeOf(code) {
  return CODES[code] ?? null;
}

const SHIFT = CODES.ShiftLeft;

// Characters on a US keyboard: the key, and whether Shift is held.
const CHARACTERS = new Map();
// Adds the characters Shift gives on a row of keys.
function shiftedRow(keys, shifted) {
  keys.forEach((key, index) => {
    CHARACTERS.set(shifted[index], [key, true]);
  });
}
"abcdefghijklmnopqrstuvwxyz".split("").forEach((letter) => {
  CHARACTERS.set(letter, [CODES[`Key${letter.toUpperCase()}`], false]);
  CHARACTERS.set(letter.toUpperCase(), [
    CODES[`Key${letter.toUpperCase()}`],
    true,
  ]);
});
"1234567890"
  .split("")
  .forEach((digit) => CHARACTERS.set(digit, [CODES[`Digit${digit}`], false]));
shiftedRow([2, 3, 4, 5, 6, 7, 8, 9, 10, 11], "!@#$%^&*()");
for (const [letter, key, shifted] of [
  ["-", "Minus", "_"],
  ["=", "Equal", "+"],
  ["[", "BracketLeft", "{"],
  ["]", "BracketRight", "}"],
  [";", "Semicolon", ":"],
  ["'", "Quote", '"'],
  ["`", "Backquote", "~"],
  ["\\", "Backslash", "|"],
  [",", "Comma", "<"],
  [".", "Period", ">"],
  ["/", "Slash", "?"],
]) {
  CHARACTERS.set(letter, [CODES[key], false]);
  CHARACTERS.set(shifted, [CODES[key], true]);
}
CHARACTERS.set(" ", [CODES.Space, false]);
CHARACTERS.set("\n", [CODES.Enter, false]);
CHARACTERS.set("\t", [CODES.Tab, false]);

// Only the characters of a text that there are keys for.
export function typable(text) {
  return Array.from(text)
    .filter((letter) => CHARACTERS.has(letter))
    .join("");
}

// The presses and releases that type a character, or none when a US
// keyboard has no key for it.
export function typed(letter) {
  const found = CHARACTERS.get(letter);
  if (!found) {
    return [];
  }
  const [key, shift] = found;
  const presses = [
    [key, true],
    [key, false],
  ];
  return shift ? [[SHIFT, true], ...presses, [SHIFT, false]] : presses;
}
