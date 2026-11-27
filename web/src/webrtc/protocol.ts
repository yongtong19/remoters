// Binary DesktopInput encoder (exact crates/core/src/protocol.rs framing)
// + Cross-browser Keyboard VK mapping + Native display resolution + Fitted rect

export const PROTO_READY = 2;
export const PROTO_POINTER = 5;
export const PROTO_KEY = 6;
export const PROTO_SCROLL = 7;
export const PROTO_RELEASE = 8;
export const PROTO_DISCONNECT = 10;

export const BTN_LEFT = 0;
export const BTN_RIGHT = 1;
export const BTN_MIDDLE = 2;
export const MAX_COORD = 65535;
export const CENTER_COORD = 32767;

export type ResolutionPreset = 'native' | 'auto' | '1080p' | '1440p' | '4k';
export type CodecChoice = 'auto' | 'h264' | 'hevc';
export type InputMode = 'touch' | 'mouse';

export interface NativeDisplaySize {
  width: number;
  height: number;
}

export interface FittedVideoRect {
  offsetX: number;
  offsetY: number;
  width: number;
  height: number;
}

export function computeNativeLandscapeSize(): NativeDisplaySize {
  const dpr = Math.max(1, window.devicePixelRatio || 1);
  const sw = (window.screen && window.screen.width) || window.innerWidth || 1920;
  const sh = (window.screen && window.screen.height) || window.innerHeight || 1080;
  const rawW = Math.round(sw * dpr);
  const rawH = Math.round(sh * dpr);
  if (rawW <= 0 || rawH <= 0) return { width: 1920, height: 1080 };
  const longEdge = Math.max(rawW, rawH);
  const shortEdge = Math.min(rawW, rawH);
  const scale = Math.min(1.0, Math.min(3840 / longEdge, 2160 / shortEdge));
  const width = Math.max(2, Math.floor(longEdge * scale)) & ~1;
  const height = Math.max(2, Math.floor(shortEdge * scale)) & ~1;
  return { width, height };
}

export function resolveResolutionPreset(preset: ResolutionPreset): {
  width: number | null;
  height: number | null;
} {
  const native = computeNativeLandscapeSize();
  switch (preset) {
    case 'native':
      return { width: native.width, height: native.height };
    case '1080p':
      return { width: 1920, height: 1080 };
    case '1440p':
      return { width: 2560, height: 1440 };
    case '4k':
      return { width: 3840, height: 2160 };
    case 'auto':
    default:
      return { width: null, height: null };
  }
}

export function computeFittedVideoRect(
  viewW: number,
  viewH: number,
  videoW: number,
  videoH: number
): FittedVideoRect {
  const vw = Math.max(1, viewW);
  const vh = Math.max(1, viewH);
  const fw = videoW > 0 ? videoW : 1920;
  const fh = videoH > 0 ? videoH : 1080;
  const scale = Math.min(vw / fw, vh / fh);
  const width = Math.max(1, fw * scale);
  const height = Math.max(1, fh * scale);
  return {
    offsetX: (vw - width) / 2,
    offsetY: (vh - height) / 2,
    width,
    height,
  };
}

function clampU16(v: number): number {
  return Math.max(0, Math.min(MAX_COORD, Math.round(v)));
}

function clampI16(v: number): number {
  return Math.max(-32768, Math.min(32767, Math.round(v)));
}

export function encodeMove(x: number, y: number): ArrayBuffer {
  const buf = new ArrayBuffer(7);
  const dv = new DataView(buf);
  dv.setUint8(0, PROTO_POINTER);
  dv.setUint16(1, clampU16(x), false);
  dv.setUint16(3, clampU16(y), false);
  dv.setUint8(5, 0);
  dv.setUint8(6, BTN_LEFT);
  return buf;
}

export function encodeButton(
  x: number,
  y: number,
  button: number,
  down: boolean
): ArrayBuffer {
  const buf = new ArrayBuffer(7);
  const dv = new DataView(buf);
  dv.setUint8(0, PROTO_POINTER);
  dv.setUint16(1, clampU16(x), false);
  dv.setUint16(3, clampU16(y), false);
  dv.setUint8(5, down ? 1 : 2);
  dv.setUint8(6, button);
  return buf;
}

export function encodeKey(vk: number, down: boolean): ArrayBuffer {
  const buf = new ArrayBuffer(4);
  const dv = new DataView(buf);
  dv.setUint8(0, PROTO_KEY);
  dv.setUint16(1, vk & 0xffff, false);
  dv.setUint8(3, down ? 1 : 0);
  return buf;
}

export function encodeScroll(
  x: number,
  y: number,
  vertical: number,
  horizontal: number
): ArrayBuffer {
  const buf = new ArrayBuffer(9);
  const dv = new DataView(buf);
  dv.setUint8(0, PROTO_SCROLL);
  dv.setUint16(1, clampU16(x), false);
  dv.setUint16(3, clampU16(y), false);
  dv.setInt16(5, clampI16(vertical), false);
  dv.setInt16(7, clampI16(horizontal), false);
  return buf;
}

export function encodeRelease(): ArrayBuffer {
  return new Uint8Array([PROTO_RELEASE]).buffer;
}

export function encodeDisconnect(): ArrayBuffer {
  return new Uint8Array([PROTO_DISCONNECT]).buffer;
}

export const CODE_TO_VK: Record<string, number> = {
  Backspace: 0x08,
  Tab: 0x09,
  Enter: 0x0d,
  NumpadEnter: 0x0d,
  ShiftLeft: 0xa0,
  ShiftRight: 0xa1,
  ControlLeft: 0xa2,
  ControlRight: 0xa3,
  AltLeft: 0xa4,
  AltRight: 0xa5,
  Pause: 0x13,
  CapsLock: 0x14,
  Escape: 0x1b,
  Space: 0x20,
  PageUp: 0x21,
  PageDown: 0x22,
  End: 0x23,
  Home: 0x24,
  ArrowLeft: 0x25,
  ArrowUp: 0x26,
  ArrowRight: 0x27,
  ArrowDown: 0x28,
  PrintScreen: 0x2c,
  Insert: 0x2d,
  Delete: 0x2e,
  MetaLeft: 0x5b,
  OSLeft: 0x5b, // Firefox legacy
  MetaRight: 0x5c,
  OSRight: 0x5c, // Firefox legacy
  ContextMenu: 0x5d,
  NumLock: 0x90,
  ScrollLock: 0x91,
  Semicolon: 0xba,
  Equal: 0xbb,
  Comma: 0xbc,
  Minus: 0xbd,
  Period: 0xbe,
  Slash: 0xbf,
  Backquote: 0xc0,
  BracketLeft: 0xdb,
  Backslash: 0xdc,
  BracketRight: 0xdd,
  Quote: 0xde,
  NumpadMultiply: 0x6a,
  NumpadAdd: 0x6b,
  NumpadSubtract: 0x6d,
  NumpadDecimal: 0x6e,
  NumpadDivide: 0x6f,
};

for (let i = 0; i < 26; i++) {
  CODE_TO_VK['Key' + String.fromCharCode(65 + i)] = 0x41 + i;
}
for (let i = 0; i < 10; i++) {
  CODE_TO_VK['Digit' + i] = 0x30 + i;
  CODE_TO_VK['Numpad' + i] = 0x60 + i;
}
for (let i = 1; i <= 12; i++) {
  CODE_TO_VK['F' + i] = 0x70 + (i - 1);
}

const SHIFT_CHAR_MAP: Record<string, number> = {
  ':': 0xba,
  '+': 0xbb,
  '<': 0xbc,
  _: 0xbd,
  '>': 0xbe,
  '?': 0xbf,
  '~': 0xc0,
  '{': 0xdb,
  '|': 0xdc,
  '}': 0xdd,
  '"': 0xde,
  '!': 0x31,
  '@': 0x32,
  '#': 0x33,
  $: 0x34,
  '%': 0x35,
  '^': 0x36,
  '&': 0x37,
  '*': 0x38,
  '(': 0x39,
  ')': 0x30,
};

const PLAIN_CHAR_MAP: Record<string, number> = {
  ' ': 0x20,
  '\t': 0x09,
  ';': 0xba,
  '=': 0xbb,
  ',': 0xbc,
  '-': 0xbd,
  '.': 0xbe,
  '/': 0xbf,
  '`': 0xc0,
  '[': 0xdb,
  '\\': 0xdc,
  ']': 0xdd,
  "'": 0xde,
};

export function charToVk(ch: string): { vk: number; shift: boolean } | null {
  if (!ch) return null;
  if (ch === '\n' || ch === '\r') return { vk: 0x0d, shift: false };
  const code = ch.charCodeAt(0);
  if (code >= 97 && code <= 122) return { vk: 0x41 + (code - 97), shift: false };
  if (code >= 65 && code <= 90) return { vk: 0x41 + (code - 65), shift: true };
  if (code >= 48 && code <= 57) return { vk: 0x30 + (code - 48), shift: false };
  if (PLAIN_CHAR_MAP[ch] != null) return { vk: PLAIN_CHAR_MAP[ch], shift: false };
  if (SHIFT_CHAR_MAP[ch] != null) return { vk: SHIFT_CHAR_MAP[ch], shift: true };
  return null;
}
