import React, { useCallback, useEffect, useRef, useState } from 'react';
import { StringKey } from '../i18n';
import {
  BTN_LEFT,
  BTN_MIDDLE,
  BTN_RIGHT,
  CENTER_COORD,
  CODE_TO_VK,
  InputMode,
  MAX_COORD,
  ResolutionPreset,
  charToVk,
  computeFittedVideoRect,
  computeNativeLandscapeSize,
} from '../webrtc/protocol';
import { WebRtcSession } from '../webrtc/session';
import { formatResolutionLabel } from './HomeWorkspace';

const TOUCH_SLOP_PX = 10;
const DOUBLE_TAP_MS = 280;
const MOUSE_SENSITIVITY = 1.35;
const ACCEL_DIVISOR_PX = 48;
const MAX_ACCEL_BONUS = 0.75;
const PILL_DIM_DELAY_MS = 2500;
const LONG_PRESS_MS = 420;

type ModifierId = 'ctrl' | 'alt' | 'shift' | 'win';
type ModifierState = 'off' | 'latched' | 'locked';
type StickyModsMap = Record<ModifierId, ModifierState>;

const MODIFIER_META: { id: ModifierId; label: string; vk: number }[] = [
  { id: 'ctrl', label: 'Ctrl', vk: 0xa2 },
  { id: 'alt', label: 'Alt', vk: 0xa4 },
  { id: 'shift', label: 'Shift', vk: 0xa0 },
  { id: 'win', label: 'Win/⌘', vk: 0x5b },
];

const INITIAL_STICKY_MODS: StickyModsMap = {
  ctrl: 'off',
  alt: 'off',
  shift: 'off',
  win: 'off',
};

const QUICK_COMBOS: { label: string; mods: ModifierId[]; keyVk: number }[] = [
  { label: 'Ctrl+C', mods: ['ctrl'], keyVk: 0x43 },
  { label: 'Ctrl+V', mods: ['ctrl'], keyVk: 0x56 },
  { label: 'Alt+Tab', mods: ['alt'], keyVk: 0x09 },
  { label: 'Win+D', mods: ['win'], keyVk: 0x44 },
  { label: 'Ctrl+Z', mods: ['ctrl'], keyVk: 0x5a },
  { label: 'Ctrl+A', mods: ['ctrl'], keyVk: 0x41 },
];

function formatTransferSpeed(bytesPerSec: number): string {
  if (!Number.isFinite(bytesPerSec) || bytesPerSec <= 0) return '';
  if (bytesPerSec >= 1024 * 1024) {
    return `${(bytesPerSec / (1024 * 1024)).toFixed(1)} MB/s`;
  }
  if (bytesPerSec >= 1024) {
    return `${Math.round(bytesPerSec / 1024)} KB/s`;
  }
  return `${Math.round(bytesPerSec)} B/s`;
}

function formatTransferError(error: string | undefined, t: (key: StringKey) => string): string {
  if (error === 'too_large') return t('fileTransferTooLarge');
  if (error === 'view_only') return t('fileTransferViewOnly');
  if (error === 'channel_closed') return t('fileTransferChannelClosed');
  return error || t('fileTransferFailed');
}

const PC_SPECIAL_KEYS: { label: string; vk: number }[] = [
  { label: 'Esc', vk: 0x1b },
  { label: 'Tab', vk: 0x09 },
  { label: 'Del', vk: 0x2e },
  { label: 'Home', vk: 0x24 },
  { label: 'End', vk: 0x23 },
  { label: 'PgUp', vk: 0x21 },
  { label: 'PgDn', vk: 0x22 },
];

const ARROW_KEYS: { label: string; vk: number; titleKey: StringKey }[] = [
  { label: '←', vk: 0x25, titleKey: 'keyLeft' },
  { label: '↑', vk: 0x26, titleKey: 'keyUp' },
  { label: '↓', vk: 0x28, titleKey: 'keyDown' },
  { label: '→', vk: 0x27, titleKey: 'keyRight' },
];

const VK_BACKSPACE = 0x08;
const VK_RETURN = 0x0d;
const VK_SPACE = 0x20;

const IS_MAC_PLATFORM =
  typeof navigator !== 'undefined' &&
  /mac|iphone|ipad|ipod/i.test(navigator.platform || navigator.userAgent);
const HIDE_BAR_SHORTCUT = IS_MAC_PLATFORM ? '⌃⌥H' : 'Ctrl+Alt+H';

const F_KEYS: { label: string; vk: number }[] = Array.from({ length: 12 }, (_, idx) => ({
  label: `F${idx + 1}`,
  vk: 0x70 + idx,
}));

const MODIFIER_VKS = new Set([0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0x5b, 0x5c]);

interface SessionViewProps {
  session: WebRtcSession;
  version: number;
  t: (key: StringKey) => string;
  inputMode: InputMode;
  onChangeInputMode: (mode: InputMode) => void;
  onSaveQualityPref: (patch: {
    resolutionPreset?: ResolutionPreset;
    maxFps?: number | null;
    bitrateMbps?: number | null;
  }) => void;
  onSelectHome: () => void;
  onCloseTab: () => void;
}

type FullscreenEl = HTMLElement & {
  webkitRequestFullscreen?: () => Promise<void> | void;
};
type FullscreenDoc = Document & {
  webkitFullscreenElement?: Element | null;
  webkitExitFullscreen?: () => Promise<void> | void;
};

export const SessionView: React.FC<SessionViewProps> = ({
  session,
  version: _version,
  t,
  inputMode,
  onChangeInputMode,
  onSaveQualityPref,
  onSelectHome,
  onCloseTab,
}) => {
  const stageRef = useRef<HTMLElement>(null);
  const videoRef = useRef<HTMLVideoElement>(null);
  const inputLayerRef = useRef<HTMLDivElement>(null);
  const cursorRef = useRef<SVGSVGElement>(null);
  const kbdProxyRef = useRef<HTMLInputElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const dragDepthRef = useRef(0);

  const [fileDragOver, setFileDragOver] = useState(false);
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [debugOpen, setDebugOpen] = useState(false);
  const [mouseBarMin, setMouseBarMin] = useState(false);
  const [dragLocked, setDragLocked] = useState(false);
  const [copiedLog, setCopiedLog] = useState(false);
  const [isFullscreen, setIsFullscreen] = useState(false);
  const [fsBarRevealed, setFsBarRevealed] = useState(false);
  const fsRevealTimerRef = useRef<number | null>(null);

  // Minimal auto-dimming & hideable control center
  const [controlBarHidden, setControlBarHidden] = useState(false);
  const [pillDimmed, setPillDimmed] = useState(false);
  const [pillHovered, setPillHovered] = useState(false);
  const [pillFocused, setPillFocused] = useState(false);
  const dimTimerRef = useRef<number | null>(null);

  // Mobile PC Virtual Keyboard & Sticky Modifiers
  const [pcKbdOpen, setPcKbdOpen] = useState(false);
  const [fnRowOpen, setFnRowOpen] = useState(false);
  const [combosOpen, setCombosOpen] = useState(true);
  const [softKbdFocused, setSoftKbdFocused] = useState(false);
  const [kbdViewportInset, setKbdViewportInset] = useState(0);
  const [stickyMods, setStickyMods] = useState<StickyModsMap>(INITIAL_STICKY_MODS);
  const stickyModsRef = useRef<StickyModsMap>(stickyMods);
  stickyModsRef.current = stickyMods;
  const composingRef = useRef(false);
  const longPressTimerRef = useRef<number | null>(null);
  const longPressFiredRef = useRef<ModifierId | null>(null);
  const suppressKeyHUpRef = useRef(false);

  const cursorRefState = useRef({
    x: CENTER_COORD,
    y: CENTER_COORD,
    xf: CENTER_COORD,
    yf: CENTER_COORD,
  });

  const gestureRef = useRef({
    mode: 'NONE' as string,
    downX: 0,
    downY: 0,
    lastX: 0,
    lastY: 0,
    lastTwoX: 0,
    lastTwoY: 0,
    scrollAnchorX: CENTER_COORD,
    scrollAnchorY: CENTER_COORD,
    lastTapMs: 0,
    lastTapX: 0,
    lastTapY: 0,
    lastTouchEndMs: 0,
  });

  const dragLockedRef = useRef(dragLocked);
  dragLockedRef.current = dragLocked;
  const inputModeRef = useRef(inputMode);
  inputModeRef.current = inputMode;

  const getFittedRect = useCallback(() => {
    const layer = inputLayerRef.current;
    const video = videoRef.current;
    const bounds = layer?.getBoundingClientRect() || {
      left: 0,
      top: 0,
      width: window.innerWidth,
      height: window.innerHeight,
    };
    const fw = video?.videoWidth || session.stats.width || 1920;
    const fh = video?.videoHeight || session.stats.height || 1080;
    return {
      bounds,
      fitted: computeFittedVideoRect(bounds.width, bounds.height, fw, fh),
    };
  }, [session]);

  const mapClientToHost = useCallback(
    (clientX: number, clientY: number) => {
      const { bounds, fitted } = getFittedRect();
      const lx = clientX - bounds.left;
      const ly = clientY - bounds.top;
      const nx = Math.max(0, Math.min(1, (lx - fitted.offsetX) / fitted.width));
      const ny = Math.max(0, Math.min(1, (ly - fitted.offsetY) / fitted.height));
      return {
        x: Math.round(nx * MAX_COORD),
        y: Math.round(ny * MAX_COORD),
      };
    },
    [getFittedRect]
  );

  const updateCursorDom = useCallback(() => {
    const el = cursorRef.current;
    if (!el) return;
    const { fitted } = getFittedRect();
    const c = cursorRefState.current;
    const px = fitted.offsetX + (c.x / MAX_COORD) * fitted.width;
    const py = fitted.offsetY + (c.y / MAX_COORD) * fitted.height;
    el.style.transform = `translate3d(${px.toFixed(1)}px, ${py.toFixed(1)}px, 0)`;
  }, [getFittedRect]);

  const applyDragLock = useCallback(
    (locked: boolean) => {
      if (dragLockedRef.current === locked) return;
      dragLockedRef.current = locked;
      setDragLocked(locked);
      const c = cursorRefState.current;
      session.sendMove(c.x, c.y);
      session.sendButton(c.x, c.y, BTN_LEFT, locked);
    },
    [session]
  );

  const clickMouseBtn = useCallback(
    (btn: number) => {
      if (btn === BTN_LEFT && dragLockedRef.current) {
        applyDragLock(false);
        return;
      }
      const c = cursorRefState.current;
      session.sendMove(c.x, c.y);
      session.sendButton(c.x, c.y, btn, true);
      session.sendButton(c.x, c.y, btn, false);
    },
    [applyDragLock, session]
  );

  // Attach MediaStream to <video> whenever session or stream changes
  useEffect(() => {
    const video = videoRef.current;
    if (!video) return;
    if (video.srcObject !== session.stream) {
      video.srcObject = session.stream;
    }
    if (session.stream) {
      video.play().catch(() => {});
    }
    updateCursorDom();
  }, [session, session.stream, updateCursorDom]);

  const clearDimTimer = useCallback(() => {
    if (dimTimerRef.current !== null) {
      window.clearTimeout(dimTimerRef.current);
      dimTimerRef.current = null;
    }
  }, []);

  const bumpPillActivity = useCallback(() => {
    setPillDimmed(false);
    clearDimTimer();
  }, [clearDimTimer]);

  const releaseAllStickyModifiers = useCallback(() => {
    const cur = stickyModsRef.current;
    let changed = false;
    const next: StickyModsMap = { ...cur };
    for (const m of MODIFIER_META) {
      if (cur[m.id] !== 'off') {
        session.sendKey(m.vk, false);
        next[m.id] = 'off';
        changed = true;
      }
    }
    if (changed) {
      stickyModsRef.current = next;
      setStickyMods(next);
    }
  }, [session]);

  const consumeLatchedModifiers = useCallback(() => {
    const cur = stickyModsRef.current;
    let changed = false;
    const next: StickyModsMap = { ...cur };
    for (const m of MODIFIER_META) {
      if (cur[m.id] === 'latched') {
        session.sendKey(m.vk, false);
        next[m.id] = 'off';
        changed = true;
      }
    }
    if (changed) {
      stickyModsRef.current = next;
      setStickyMods(next);
    }
  }, [session]);

  const setModifierState = useCallback(
    (id: ModifierId, nextState: ModifierState) => {
      const meta = MODIFIER_META.find((m) => m.id === id);
      if (!meta) return;
      const cur = stickyModsRef.current;
      const prevState = cur[id];
      if (prevState === nextState) return;
      if (prevState === 'off' && nextState !== 'off') {
        session.sendKey(meta.vk, true);
      } else if (prevState !== 'off' && nextState === 'off') {
        session.sendKey(meta.vk, false);
      }
      const next = { ...cur, [id]: nextState };
      stickyModsRef.current = next;
      setStickyMods(next);
    },
    [session]
  );

  const cycleModifier = useCallback(
    (id: ModifierId) => {
      const cur = stickyModsRef.current[id];
      const next: ModifierState = cur === 'off' ? 'latched' : cur === 'latched' ? 'locked' : 'off';
      setModifierState(id, next);
    },
    [setModifierState]
  );

  const sendVirtualKey = useCallback(
    (vk: number) => {
      if (session.status !== 'live') return;
      session.sendKey(vk, true);
      session.sendKey(vk, false);
      consumeLatchedModifiers();
    },
    [consumeLatchedModifiers, session]
  );

  const sendQuickCombo = useCallback(
    (mods: ModifierId[], keyVk: number) => {
      if (session.status !== 'live') return;
      const cur = stickyModsRef.current;
      const pressedExtra: number[] = [];
      for (const modId of mods) {
        if (cur[modId] === 'off') {
          const meta = MODIFIER_META.find((m) => m.id === modId);
          if (meta) {
            session.sendKey(meta.vk, true);
            pressedExtra.push(meta.vk);
          }
        }
      }
      session.sendKey(keyVk, true);
      session.sendKey(keyVk, false);
      for (let i = pressedExtra.length - 1; i >= 0; i--) {
        session.sendKey(pressedExtra[i], false);
      }
      consumeLatchedModifiers();
    },
    [consumeLatchedModifiers, session]
  );

  const resetKbdProxySentinel = useCallback(() => {
    const el = kbdProxyRef.current;
    if (!el) return;
    el.value = ' ';
    try {
      el.setSelectionRange(1, 1);
    } catch {
      // ignore on unsupported input states
    }
  }, []);

  const toggleSoftKbdFocus = useCallback(() => {
    const el = kbdProxyRef.current;
    if (!el) return;
    if (document.activeElement === el) {
      el.blur();
      setSoftKbdFocused(false);
    } else {
      resetKbdProxySentinel();
      el.focus();
      resetKbdProxySentinel();
      setSoftKbdFocused(true);
    }
  }, [resetKbdProxySentinel]);

  // Auto-dimming floating control pill after 2.5s of inactivity
  useEffect(() => {
    clearDimTimer();
    if (controlBarHidden || drawerOpen || pillHovered || pillFocused) {
      setPillDimmed(false);
      return;
    }
    dimTimerRef.current = window.setTimeout(() => {
      setPillDimmed(true);
    }, PILL_DIM_DELAY_MS);
    return clearDimTimer;
  }, [clearDimTimer, controlBarHidden, drawerOpen, pillFocused, pillHovered, session.id, session.status]);

  // Track visualViewport height when PC Virtual Keyboard is open (iOS Safari / Android Chrome)
  useEffect(() => {
    if (!pcKbdOpen) {
      setKbdViewportInset(0);
      return;
    }
    const vv = window.visualViewport;
    if (!vv) return;
    const updateInset = () => {
      const inset = Math.max(0, Math.round(window.innerHeight - (vv.height + vv.offsetTop)));
      setKbdViewportInset(inset > 40 ? inset : 0);
    };
    updateInset();
    vv.addEventListener('resize', updateInset);
    vv.addEventListener('scroll', updateInset);
    return () => {
      vv.removeEventListener('resize', updateInset);
      vv.removeEventListener('scroll', updateInset);
    };
  }, [pcKbdOpen]);

  // Reset transient drag/drawer/keyboard state when switching sessions or disconnecting
  useEffect(() => {
    setDrawerOpen(false);
    setDragLocked(false);
    dragLockedRef.current = false;
    dragDepthRef.current = 0;
    setFileDragOver(false);
    setControlBarHidden(false);
    setPillDimmed(false);
    releaseAllStickyModifiers();
  }, [releaseAllStickyModifiers, session.id]);

  useEffect(() => {
    if (session.status !== 'live' || !session.canControl) {
      releaseAllStickyModifiers();
      if (!session.canControl) {
        setPcKbdOpen(false);
        if (dragLockedRef.current) {
          applyDragLock(false);
        }
        if (document.activeElement === kbdProxyRef.current) {
          kbdProxyRef.current?.blur();
        }
      }
    }
  }, [applyDragLock, releaseAllStickyModifiers, session.canControl, session.status]);

  useEffect(() => {
    return () => {
      if (longPressTimerRef.current !== null) {
        window.clearTimeout(longPressTimerRef.current);
      }
      if (fsRevealTimerRef.current !== null) {
        window.clearTimeout(fsRevealTimerRef.current);
      }
    };
  }, []);

  const revealFsBarTemporarily = useCallback(() => {
    setFsBarRevealed(true);
    if (fsRevealTimerRef.current !== null) {
      window.clearTimeout(fsRevealTimerRef.current);
    }
    fsRevealTimerRef.current = window.setTimeout(() => {
      setFsBarRevealed(false);
      fsRevealTimerRef.current = null;
    }, 4000);
  }, []);

  // Reposition virtual cursor on window resize or inputMode switch
  useEffect(() => {
    updateCursorDom();
    const onResize = () => updateCursorDom();
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, [inputMode, updateCursorDom]);

  // Track fullscreen changes (standard + webkit)
  useEffect(() => {
    const onFs = () => {
      const doc = document as FullscreenDoc;
      setIsFullscreen(!!(doc.fullscreenElement || doc.webkitFullscreenElement));
    };
    document.addEventListener('fullscreenchange', onFs);
    document.addEventListener('webkitfullscreenchange', onFs);
    return () => {
      document.removeEventListener('fullscreenchange', onFs);
      document.removeEventListener('webkitfullscreenchange', onFs);
    };
  }, []);

  // Touch + Desktop Mouse + Wheel listeners (non-passive so preventDefault works on Safari/Chrome/Firefox)
  useEffect(() => {
    const layer = inputLayerRef.current;
    if (!layer) return;

    const applyRelativeMove = (dxPx: number, dyPx: number) => {
      if (dxPx === 0 && dyPx === 0) return;
      const { fitted } = getFittedRect();
      const dist = Math.hypot(dxPx, dyPx);
      const accel = 1.0 + Math.min(dist / ACCEL_DIVISOR_PX, MAX_ACCEL_BONUS);
      const scale = MOUSE_SENSITIVITY * accel;
      const c = cursorRefState.current;
      c.xf = Math.max(0, Math.min(MAX_COORD, c.xf + (dxPx / fitted.width) * scale * MAX_COORD));
      c.yf = Math.max(0, Math.min(MAX_COORD, c.yf + (dyPx / fitted.height) * scale * MAX_COORD));
      c.x = Math.round(c.xf);
      c.y = Math.round(c.yf);
      session.sendMove(c.x, c.y);
      updateCursorDom();
    };

    const sendScrollDelta = (dxPx: number, dyPx: number, anchorX: number, anchorY: number) => {
      const vertical = Math.max(-1200, Math.min(1200, Math.round(dyPx * 2.5)));
      const horizontal = Math.max(-1200, Math.min(1200, Math.round(-dxPx * 2.5)));
      if (vertical !== 0 || horizontal !== 0) {
        session.sendScroll(anchorX, anchorY, vertical, horizontal);
      }
    };

    const cancelGesture = () => {
      const g = gestureRef.current;
      if (g.mode === 'SINGLE_DRAG') {
        const pt = mapClientToHost(g.lastX, g.lastY);
        session.sendButton(pt.x, pt.y, BTN_LEFT, false);
      } else if (g.mode === 'MOUSE_DOUBLE_TAP_DRAG' && !dragLockedRef.current) {
        const c = cursorRefState.current;
        session.sendButton(c.x, c.y, BTN_LEFT, false);
      }
      g.mode = 'NONE';
    };

    const onTouchStart = (e: TouchEvent) => {
      if (session.status !== 'live') return;
      void session.audio.unlock();
      setDrawerOpen(false);
      setFsBarRevealed(false);
      if (!session.canControl) return;
      e.preventDefault();

      const g = gestureRef.current;
      const touches = e.touches;
      const now = performance.now();

      if (touches.length === 1) {
        const t0 = touches[0];
        g.downX = t0.clientX;
        g.downY = t0.clientY;
        g.lastX = t0.clientX;
        g.lastY = t0.clientY;

        if (inputModeRef.current === 'touch') {
          g.mode = 'SINGLE_PENDING';
          const pt = mapClientToHost(t0.clientX, t0.clientY);
          session.sendMove(pt.x, pt.y);
        } else {
          const dt = now - g.lastTapMs;
          const dist = Math.hypot(t0.clientX - g.lastTapX, t0.clientY - g.lastTapY);
          g.mode =
            g.lastTapMs > 0 && dt >= 0 && dt <= DOUBLE_TAP_MS && dist <= TOUCH_SLOP_PX * 4
              ? 'MOUSE_DOUBLE_TAP_PENDING'
              : 'MOUSE_SINGLE_PENDING';
        }
      } else if (touches.length === 2) {
        const midX = (touches[0].clientX + touches[1].clientX) / 2;
        const midY = (touches[0].clientY + touches[1].clientY) / 2;
        if (g.mode === 'SINGLE_PENDING') {
          g.lastTwoX = midX;
          g.lastTwoY = midY;
          const pt = mapClientToHost(midX, midY);
          g.scrollAnchorX = pt.x;
          g.scrollAnchorY = pt.y;
          g.mode = 'TWO_FINGER_PENDING';
        } else if (g.mode === 'MOUSE_SINGLE_PENDING' || g.mode === 'MOUSE_DOUBLE_TAP_PENDING') {
          g.lastTwoX = midX;
          g.lastTwoY = midY;
          g.scrollAnchorX = cursorRefState.current.x;
          g.scrollAnchorY = cursorRefState.current.y;
          g.mode = 'TWO_FINGER_PENDING';
        }
      }
    };

    const onTouchMove = (e: TouchEvent) => {
      if (session.status !== 'live' || !session.canControl) return;
      e.preventDefault();
      const touches = e.touches;
      if (touches.length === 0) return;

      const g = gestureRef.current;
      const x0 = touches[0].clientX;
      const y0 = touches[0].clientY;

      if (inputModeRef.current === 'touch') {
        g.lastX = x0;
        g.lastY = y0;
        if (g.mode === 'SINGLE_PENDING') {
          const dx = x0 - g.downX;
          const dy = y0 - g.downY;
          if (dx * dx + dy * dy > TOUCH_SLOP_PX * TOUCH_SLOP_PX) {
            const start = mapClientToHost(g.downX, g.downY);
            const cur = mapClientToHost(x0, y0);
            session.sendButton(start.x, start.y, BTN_LEFT, true);
            session.sendMove(cur.x, cur.y);
            g.mode = 'SINGLE_DRAG';
          }
        } else if (g.mode === 'SINGLE_DRAG') {
          const cur = mapClientToHost(x0, y0);
          session.sendMove(cur.x, cur.y);
        } else if (
          (g.mode === 'TWO_FINGER_PENDING' || g.mode === 'TWO_FINGER_SCROLL') &&
          touches.length >= 2
        ) {
          const midX = (x0 + touches[1].clientX) / 2;
          const midY = (y0 + touches[1].clientY) / 2;
          const dx = midX - g.lastTwoX;
          const dy = midY - g.lastTwoY;
          if (g.mode === 'TWO_FINGER_PENDING') {
            if (dx * dx + dy * dy > TOUCH_SLOP_PX * TOUCH_SLOP_PX) {
              g.mode = 'TWO_FINGER_SCROLL';
              sendScrollDelta(dx, dy, g.scrollAnchorX, g.scrollAnchorY);
              g.lastTwoX = midX;
              g.lastTwoY = midY;
            }
          } else {
            sendScrollDelta(dx, dy, g.scrollAnchorX, g.scrollAnchorY);
            g.lastTwoX = midX;
            g.lastTwoY = midY;
          }
        }
        return;
      }

      // Mouse / Trackpad mode
      if (g.mode === 'MOUSE_SINGLE_PENDING') {
        const totalDx = x0 - g.downX;
        const totalDy = y0 - g.downY;
        if (totalDx * totalDx + totalDy * totalDy > TOUCH_SLOP_PX * TOUCH_SLOP_PX) {
          g.mode = 'MOUSE_MOVE';
          applyRelativeMove(totalDx, totalDy);
          g.lastX = x0;
          g.lastY = y0;
        }
      } else if (g.mode === 'MOUSE_MOVE') {
        applyRelativeMove(x0 - g.lastX, y0 - g.lastY);
        g.lastX = x0;
        g.lastY = y0;
      } else if (g.mode === 'MOUSE_DOUBLE_TAP_PENDING') {
        const totalDx = x0 - g.downX;
        const totalDy = y0 - g.downY;
        if (totalDx * totalDx + totalDy * totalDy > TOUCH_SLOP_PX * TOUCH_SLOP_PX) {
          g.mode = 'MOUSE_DOUBLE_TAP_DRAG';
          if (!dragLockedRef.current) {
            const c = cursorRefState.current;
            session.sendMove(c.x, c.y);
            session.sendButton(c.x, c.y, BTN_LEFT, true);
          }
          applyRelativeMove(totalDx, totalDy);
          g.lastX = x0;
          g.lastY = y0;
        }
      } else if (g.mode === 'MOUSE_DOUBLE_TAP_DRAG') {
        applyRelativeMove(x0 - g.lastX, y0 - g.lastY);
        g.lastX = x0;
        g.lastY = y0;
      } else if (
        (g.mode === 'TWO_FINGER_PENDING' || g.mode === 'TWO_FINGER_SCROLL') &&
        touches.length >= 2
      ) {
        const midX = (x0 + touches[1].clientX) / 2;
        const midY = (y0 + touches[1].clientY) / 2;
        const dx = midX - g.lastTwoX;
        const dy = midY - g.lastTwoY;
        const c = cursorRefState.current;
        if (g.mode === 'TWO_FINGER_PENDING') {
          if (dx * dx + dy * dy > TOUCH_SLOP_PX * TOUCH_SLOP_PX) {
            g.mode = 'TWO_FINGER_SCROLL';
            sendScrollDelta(dx, dy, c.x, c.y);
            g.lastTwoX = midX;
            g.lastTwoY = midY;
          }
        } else {
          sendScrollDelta(dx, dy, c.x, c.y);
          g.lastTwoX = midX;
          g.lastTwoY = midY;
        }
      }
    };

    const onTouchEnd = (e: TouchEvent) => {
      const g = gestureRef.current;
      if (session.status !== 'live' || !session.canControl) {
        g.mode = 'NONE';
        return;
      }
      e.preventDefault();
      const now = performance.now();
      g.lastTouchEndMs = now;
      const remaining = e.touches.length;
      const changed = e.changedTouches[0];
      const cx = changed ? changed.clientX : g.lastX;
      const cy = changed ? changed.clientY : g.lastY;

      if (g.mode === 'TWO_FINGER_PENDING') {
        const ax =
          inputModeRef.current === 'mouse' ? cursorRefState.current.x : g.scrollAnchorX;
        const ay =
          inputModeRef.current === 'mouse' ? cursorRefState.current.y : g.scrollAnchorY;
        session.sendMove(ax, ay);
        session.sendButton(ax, ay, BTN_RIGHT, true);
        session.sendButton(ax, ay, BTN_RIGHT, false);
        g.lastTapMs = 0;
        g.mode = remaining > 0 ? 'CONSUMED' : 'NONE';
        return;
      }

      if (g.mode === 'TWO_FINGER_SCROLL') {
        g.lastTapMs = 0;
        g.mode = remaining > 0 ? 'CONSUMED' : 'NONE';
        return;
      }

      if (remaining > 0) return;

      if (g.mode === 'SINGLE_PENDING') {
        const pt = mapClientToHost(cx, cy);
        session.sendButton(pt.x, pt.y, BTN_LEFT, true);
        session.sendButton(pt.x, pt.y, BTN_LEFT, false);
      } else if (g.mode === 'SINGLE_DRAG') {
        const pt = mapClientToHost(cx, cy);
        session.sendButton(pt.x, pt.y, BTN_LEFT, false);
      } else if (g.mode === 'MOUSE_SINGLE_PENDING' || g.mode === 'MOUSE_DOUBLE_TAP_PENDING') {
        if (dragLockedRef.current) {
          applyDragLock(false);
        } else {
          const c = cursorRefState.current;
          session.sendMove(c.x, c.y);
          session.sendButton(c.x, c.y, BTN_LEFT, true);
          session.sendButton(c.x, c.y, BTN_LEFT, false);
        }
        g.lastTapMs = now;
        g.lastTapX = cx;
        g.lastTapY = cy;
      } else if (g.mode === 'MOUSE_DOUBLE_TAP_DRAG') {
        if (!dragLockedRef.current) {
          const c = cursorRefState.current;
          session.sendButton(c.x, c.y, BTN_LEFT, false);
        }
        g.lastTapMs = 0;
      } else if (g.mode === 'MOUSE_MOVE') {
        g.lastTapMs = 0;
      }
      g.mode = 'NONE';
    };

    const onTouchCancel = (e: TouchEvent) => {
      e.preventDefault();
      cancelGesture();
    };

    const isRecentTouch = () => performance.now() - gestureRef.current.lastTouchEndMs < 550;
    const mapBtn = (b: number) => (b === 2 ? BTN_RIGHT : b === 1 ? BTN_MIDDLE : BTN_LEFT);

    const onMouseMove = (e: MouseEvent) => {
      if (isRecentTouch() || session.status !== 'live' || !session.canControl) return;
      const pt = mapClientToHost(e.clientX, e.clientY);
      const c = cursorRefState.current;
      c.x = c.xf = pt.x;
      c.y = c.yf = pt.y;
      session.sendMove(pt.x, pt.y);
      if (inputModeRef.current === 'mouse') updateCursorDom();
    };

    const onMouseDown = (e: MouseEvent) => {
      if (isRecentTouch() || session.status !== 'live') return;
      void session.audio.unlock();
      setDrawerOpen(false);
      setFsBarRevealed(false);
      if (!session.canControl) return;
      e.preventDefault();
      const pt = mapClientToHost(e.clientX, e.clientY);
      const c = cursorRefState.current;
      c.x = c.xf = pt.x;
      c.y = c.yf = pt.y;
      session.sendButton(pt.x, pt.y, mapBtn(e.button), true);
    };

    const onMouseUp = (e: MouseEvent) => {
      if (isRecentTouch() || session.status !== 'live' || !session.canControl) return;
      e.preventDefault();
      const pt = mapClientToHost(e.clientX, e.clientY);
      session.sendButton(pt.x, pt.y, mapBtn(e.button), false);
    };

    const onWheel = (e: WheelEvent) => {
      if (session.status !== 'live' || !session.canControl) return;
      e.preventDefault();
      const pt = mapClientToHost(e.clientX, e.clientY);
      const mult = e.deltaMode === 1 ? 40 : e.deltaMode === 2 ? 240 : 1.5;
      const vertical = Math.max(-1200, Math.min(1200, Math.round(-e.deltaY * mult)));
      const horizontal = Math.max(-1200, Math.min(1200, Math.round(e.deltaX * mult)));
      if (vertical !== 0 || horizontal !== 0) {
        session.sendScroll(pt.x, pt.y, vertical, horizontal);
      }
    };

    const onContextMenu = (e: MouseEvent) => {
      e.preventDefault();
    };

    layer.addEventListener('touchstart', onTouchStart, { passive: false });
    layer.addEventListener('touchmove', onTouchMove, { passive: false });
    layer.addEventListener('touchend', onTouchEnd, { passive: false });
    layer.addEventListener('touchcancel', onTouchCancel, { passive: false });
    layer.addEventListener('mousemove', onMouseMove);
    layer.addEventListener('mousedown', onMouseDown);
    layer.addEventListener('mouseup', onMouseUp);
    layer.addEventListener('wheel', onWheel, { passive: false });
    layer.addEventListener('contextmenu', onContextMenu);

    return () => {
      layer.removeEventListener('touchstart', onTouchStart);
      layer.removeEventListener('touchmove', onTouchMove);
      layer.removeEventListener('touchend', onTouchEnd);
      layer.removeEventListener('touchcancel', onTouchCancel);
      layer.removeEventListener('mousemove', onMouseMove);
      layer.removeEventListener('mousedown', onMouseDown);
      layer.removeEventListener('mouseup', onMouseUp);
      layer.removeEventListener('wheel', onWheel);
      layer.removeEventListener('contextmenu', onContextMenu);
    };
  }, [applyDragLock, getFittedRect, mapClientToHost, session, updateCursorDom]);

  // Physical Keyboard, Ctrl+Alt+H Control Bar Toggle & Window Blur Release
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (
        e.ctrlKey &&
        e.altKey &&
        !e.metaKey &&
        (e.code === 'KeyH' || e.key.toLowerCase() === 'h')
      ) {
        e.preventDefault();
        suppressKeyHUpRef.current = true;
        setControlBarHidden((prev) => {
          const next = !prev;
          if (next) setDrawerOpen(false);
          else bumpPillActivity();
          return next;
        });
        return;
      }

      if (session.status !== 'live' || !session.canControl) return;
      const active = document.activeElement;
      if (active === kbdProxyRef.current) {
        if (e.key === 'Backspace') {
          e.preventDefault();
          session.sendKey(0x08, true);
          session.sendKey(0x08, false);
          consumeLatchedModifiers();
          resetKbdProxySentinel();
          return;
        }
        if (e.key === 'Enter') {
          e.preventDefault();
          session.sendKey(0x0d, true);
          session.sendKey(0x0d, false);
          consumeLatchedModifiers();
          resetKbdProxySentinel();
          return;
        }
        if (!e.ctrlKey && !e.metaKey && !e.altKey && e.key.length === 1) return;
      } else if (active && ['INPUT', 'TEXTAREA', 'SELECT'].includes(active.tagName)) {
        return;
      }
      const vk = CODE_TO_VK[e.code];
      if (vk != null) {
        e.preventDefault();
        session.sendKey(vk, true);
        if (!MODIFIER_VKS.has(vk)) {
          consumeLatchedModifiers();
        }
      }
    };

    const onKeyUp = (e: KeyboardEvent) => {
      if (suppressKeyHUpRef.current && (e.code === 'KeyH' || e.key.toLowerCase() === 'h')) {
        e.preventDefault();
        suppressKeyHUpRef.current = false;
        return;
      }
      if (session.status !== 'live' || !session.canControl) return;
      const active = document.activeElement;
      if (active === kbdProxyRef.current) {
        if (e.key === 'Backspace' || e.key === 'Enter') return;
        if (!e.ctrlKey && !e.metaKey && !e.altKey && e.key.length === 1) return;
      } else if (active && ['INPUT', 'TEXTAREA', 'SELECT'].includes(active.tagName)) {
        return;
      }
      const vk = CODE_TO_VK[e.code];
      if (vk != null) {
        e.preventDefault();
        session.sendKey(vk, false);
      }
    };

    const onBlur = () => {
      releaseAllStickyModifiers();
      session.sendRelease();
    };

    window.addEventListener('keydown', onKeyDown);
    window.addEventListener('keyup', onKeyUp);
    window.addEventListener('blur', onBlur);
    return () => {
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('keyup', onKeyUp);
      window.removeEventListener('blur', onBlur);
    };
  }, [bumpPillActivity, consumeLatchedModifiers, releaseAllStickyModifiers, resetKbdProxySentinel, session]);

  const processSoftKbdCommitted = (rawVal: string, inputType?: string) => {
    if (session.status !== 'live') {
      resetKbdProxySentinel();
      return;
    }
    if (inputType === 'deleteContentBackward' || rawVal === '') {
      session.sendKey(0x08, true);
      session.sendKey(0x08, false);
      consumeLatchedModifiers();
      resetKbdProxySentinel();
      return;
    }
    let text = rawVal;
    if (text.startsWith(' ')) {
      text = text.slice(1);
    } else if (text.length > 1 && text.endsWith(' ')) {
      text = text.slice(0, -1);
    }
    for (const ch of text) {
      const mapped = charToVk(ch);
      if (!mapped) continue;
      const needShift = mapped.shift && stickyModsRef.current.shift === 'off';
      if (needShift) session.sendKey(0xa0, true);
      session.sendKey(mapped.vk, true);
      session.sendKey(mapped.vk, false);
      if (needShift) session.sendKey(0xa0, false);
      consumeLatchedModifiers();
    }
    resetKbdProxySentinel();
  };

  const handleSoftKbdInput = (e: React.FormEvent<HTMLInputElement>) => {
    const native = e.nativeEvent as InputEvent;
    if (composingRef.current || native.isComposing) return;
    processSoftKbdCommitted(e.currentTarget.value, native.inputType);
  };

  const handleSoftKbdCompositionEnd = (e: React.CompositionEvent<HTMLInputElement>) => {
    composingRef.current = false;
    processSoftKbdCommitted(e.currentTarget.value);
  };

  const toggleFullscreen = () => {
    const doc = document as FullscreenDoc;
    const stage = stageRef.current as FullscreenEl | null;
    if (doc.fullscreenElement || doc.webkitFullscreenElement) {
      if (doc.exitFullscreen) void doc.exitFullscreen().catch(() => {});
      else if (doc.webkitExitFullscreen) void doc.webkitExitFullscreen();
    } else if (stage) {
      if (stage.requestFullscreen) void stage.requestFullscreen().catch(() => {});
      else if (stage.webkitRequestFullscreen) void stage.webkitRequestFullscreen();
    }
  };

  const handleCopyLog = () => {
    const vw = videoRef.current?.videoWidth || session.stats.width;
    const vh = videoRef.current?.videoHeight || session.stats.height;
    const dump = [
      `ICE=${session.stats.iceState} Conn=${session.stats.connState} Ctrl=${session.stats.ctrlState} Aud=${session.stats.audioState}`,
      `Video=${session.stats.codec} ${vw}x${vh} FPS=${session.stats.fps.toFixed(1)} RTT=${session.stats.rttMs}ms Jitter=${session.stats.jitterMs}ms`,
      ...session.logs.map((l) => `${l.ts} ${l.msg}`),
    ].join('\n');
    navigator.clipboard
      ?.writeText(dump)
      .then(() => {
        setCopiedLog(true);
        window.setTimeout(() => setCopiedLog(false), 1500);
      })
      .catch(() => {});
  };

  const handleSetInputMode = (next: InputMode) => {
    if (next === 'touch' && dragLockedRef.current) {
      applyDragLock(false);
    }
    onChangeInputMode(next);
    if (next === 'mouse') {
      const c = cursorRefState.current;
      session.sendMove(c.x, c.y);
      updateCursorDom();
    }
  };

  const canControl = session.canControl;
  const isViewOnly = session.status === 'live' && !canControl;
  const isMouse = inputMode === 'mouse';
  const isMuted = session.audio.muted;
  const dotCls =
    session.status === 'live'
      ? canControl
        ? 'live'
        : 'view-only'
      : session.status === 'closed'
        ? 'closed'
        : 'connecting';
  const hasStickyMods = MODIFIER_META.some((m) => stickyMods[m.id] !== 'off');
  const vw = videoRef.current?.videoWidth || session.stats.width;
  const vh = videoRef.current?.videoHeight || session.stats.height;
  const showMouseUi = isMouse && session.status === 'live' && canControl;
  const imeCompact = kbdViewportInset > 0;
  const needsAudioUnlock =
    session.status === 'live' &&
    session.audio.receivedAudio &&
    !session.audio.muted &&
    session.audio.isSuspended();
  const canFullscreen =
    typeof document !== 'undefined' &&
    (document.fullscreenEnabled ||
      typeof (stageRef.current as FullscreenEl | null)?.webkitRequestFullscreen === 'function');

  const native = computeNativeLandscapeSize();
  const resChoices: { v: ResolutionPreset; l: string }[] = [
    { v: 'native', l: `${t('resolutionNative')} ${native.width}×${native.height}` },
    { v: 'auto', l: t('optAuto') },
    { v: '1080p', l: '1920×1080' },
    { v: '1440p', l: '2560×1440' },
    { v: '4k', l: '3840×2160' },
  ];
  const fpsChoices: { v: number | null; l: string }[] = [
    { v: null, l: t('optAuto') },
    { v: 60, l: '60' },
    { v: 90, l: '90' },
    { v: 120, l: '120 Hz' },
  ];
  const brChoices: { v: number | null; l: string }[] = [
    { v: null, l: t('optAuto') },
    { v: 25, l: '25' },
    { v: 50, l: '50' },
    { v: 80, l: '80' },
    { v: 100, l: '100M' },
  ];

  const hasFilePayload = (dt: DataTransfer | null): boolean =>
    Boolean(dt && Array.from(dt.types || []).includes('Files'));

  const handleStageDragEnter = (e: React.DragEvent<HTMLElement>) => {
    if (!canControl || session.status !== 'live' || !hasFilePayload(e.dataTransfer)) return;
    e.preventDefault();
    dragDepthRef.current += 1;
    setFileDragOver(true);
  };

  const handleStageDragOver = (e: React.DragEvent<HTMLElement>) => {
    if (!canControl || session.status !== 'live' || !hasFilePayload(e.dataTransfer)) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = 'copy';
  };

  const handleStageDragLeave = (e: React.DragEvent<HTMLElement>) => {
    if (dragDepthRef.current <= 0) return;
    e.preventDefault();
    dragDepthRef.current = Math.max(0, dragDepthRef.current - 1);
    if (dragDepthRef.current === 0) {
      setFileDragOver(false);
    }
  };

  const handleStageDrop = (e: React.DragEvent<HTMLElement>) => {
    dragDepthRef.current = 0;
    setFileDragOver(false);
    if (!canControl || session.status !== 'live') return;
    if (e.dataTransfer?.files && e.dataTransfer.files.length > 0) {
      e.preventDefault();
      session.sendFiles(e.dataTransfer.files);
    }
  };

  const activeTransfer = session.fileTransfer;
  const transferPct =
    activeTransfer && activeTransfer.totalBytes > 0
      ? Math.min(100, Math.round((activeTransfer.sentBytes / activeTransfer.totalBytes) * 100))
      : activeTransfer?.status === 'done'
        ? 100
        : 0;
  const transferSpeed =
    activeTransfer && activeTransfer.status === 'sending'
      ? formatTransferSpeed(activeTransfer.bytesPerSec)
      : '';

  return (
    <section
      className={`session-stage ${fileDragOver ? 'drag-over' : ''}`}
      ref={stageRef}
      onDragEnter={handleStageDragEnter}
      onDragOver={handleStageDragOver}
      onDragLeave={handleStageDragLeave}
      onDrop={handleStageDrop}
    >
      <input
        ref={fileInputRef}
        type="file"
        multiple
        className="hidden"
        onChange={(e) => {
          const files = e.currentTarget.files;
          if (files && files.length > 0) {
            session.sendFiles(files);
          }
          e.currentTarget.value = '';
        }}
      />
      <video
        ref={videoRef}
        className="session-video"
        playsInline
        autoPlay
        muted
        onLoadedMetadata={() => {
          if (videoRef.current) {
            session.stats.width = videoRef.current.videoWidth;
            session.stats.height = videoRef.current.videoHeight;
            updateCursorDom();
          }
        }}
        onResize={() => {
          if (videoRef.current) {
            session.stats.width = videoRef.current.videoWidth;
            session.stats.height = videoRef.current.videoHeight;
            updateCursorDom();
          }
        }}
      />

      <div ref={inputLayerRef} className="session-input-layer" />

      {/* Drag-and-Drop File Upload Overlay */}
      {fileDragOver && canControl && session.status === 'live' && (
        <div className="session-drop-overlay" aria-hidden="true">
          <div className="session-drop-badge">
            <svg
              width="18"
              height="18"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
            >
              <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" />
              <polyline points="17 8 12 3 7 8" />
              <line x1="12" y1="3" x2="12" y2="15" />
            </svg>
            <span>{t('dropFilesHint')}</span>
          </div>
        </div>
      )}

      {/* Floating File Transfer Progress Pill */}
      {activeTransfer && (
        <div
          className={`file-transfer-pill ${activeTransfer.status}`}
          role="status"
          aria-live="polite"
        >
          <div className="file-transfer-row">
            <span className={`file-transfer-dot ${activeTransfer.status}`} aria-hidden="true" />
            <span className="file-transfer-name" title={activeTransfer.name}>
              {activeTransfer.name}
            </span>
            <span className="file-transfer-meta">
              {activeTransfer.status === 'sending'
                ? `${transferPct}%${transferSpeed ? ` · ${transferSpeed}` : ''}`
                : activeTransfer.status === 'done'
                  ? t('fileTransferSent')
                  : activeTransfer.status === 'cancelled'
                    ? t('fileTransferCancelled')
                    : formatTransferError(activeTransfer.error, t)}
            </span>
            <button
              type="button"
              className="file-transfer-cancel"
              title={activeTransfer.status === 'sending' ? t('cancel') : t('close')}
              aria-label={activeTransfer.status === 'sending' ? t('cancel') : t('close')}
              onClick={() => {
                if (activeTransfer.status === 'sending') {
                  session.cancelFileTransfer();
                } else {
                  session.dismissFileTransfer();
                }
              }}
            >
              ×
            </button>
          </div>
          {activeTransfer.status === 'sending' && (
            <div className="file-transfer-track">
              <div className="file-transfer-fill" style={{ width: `${transferPct}%` }} />
            </div>
          )}
        </div>
      )}

      {/* Virtual Mouse Cursor (for Touch/Mobile Mouse Mode) */}
      <svg
        ref={cursorRef}
        className={`virtual-cursor ${showMouseUi ? '' : 'hidden'}`}
        viewBox="0 0 24 24"
        aria-hidden="true"
      >
        <path
          d="M4 2.5 L4 20.5 L9.2 15.8 L12.8 22 L15.4 20.6 L11.9 14.5 L18.5 14.5 Z"
          fill="#FFFFFF"
          stroke="#141922"
          strokeWidth="1.6"
          strokeLinejoin="round"
        />
      </svg>

      {/* Fullscreen Top-Edge Hover / Tap HUD Bar */}
      {isFullscreen && (
        <div
          className={`fullscreen-hover-zone ${fsBarRevealed ? 'revealed' : ''}`}
          onClick={(e) => {
            if (e.target === e.currentTarget) {
              revealFsBarTemporarily();
            }
          }}
        >
          <button
            type="button"
            className="fullscreen-tap-handle"
            aria-label={t('showControlBar')}
            onClick={(e) => {
              e.stopPropagation();
              revealFsBarTemporarily();
            }}
          />
          <div className="fullscreen-hover-bar">
            <div className="fullscreen-bar-left">
              <span className={`tab-dot ${dotCls}`} />
              <span className="fullscreen-bar-title">{session.title}</span>
              {isViewOnly && <span className="pill-view-only-badge">{t('viewOnly')}</span>}
              <span className="fullscreen-bar-meta">
                {vw > 0 ? `${session.stats.codec} / ${vw}×${vh}` : session.stats.codec}
              </span>
            </div>
            <div className="fullscreen-bar-right">
              <button
                type="button"
                className="dark-chip"
                onClick={() => {
                  bumpPillActivity();
                  setControlBarHidden(false);
                  setFsBarRevealed(false);
                  setDrawerOpen((v) => !v);
                }}
              >
                {t('controlCenter')}
              </button>
              <button type="button" className="dark-chip" onClick={toggleFullscreen}>
                {t('exitFullscreen')}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Soft Keyboard Proxy */}
      <input
        ref={kbdProxyRef}
        className="kbd-proxy"
        type="text"
        defaultValue=" "
        autoComplete="off"
        autoCorrect="off"
        autoCapitalize="off"
        spellCheck={false}
        aria-hidden="true"
        onFocus={() => {
          setSoftKbdFocused(true);
          resetKbdProxySentinel();
        }}
        onBlur={() => setSoftKbdFocused(false)}
        onCompositionStart={() => {
          composingRef.current = true;
        }}
        onCompositionEnd={handleSoftKbdCompositionEnd}
        onInput={handleSoftKbdInput}
      />

      {/* Connecting / Re-offering / Closed Center Notice */}
      {session.status === 'closed' ? (
        <div className="session-center-notice">
          <div className="session-center-title">{session.title}</div>
          <div className="session-center-sub error">
            {session.closedError || t('sessionDisconnected')}
          </div>
          <div style={{ display: 'flex', gap: 8, marginTop: 6 }}>
            <button
              type="button"
              className="btn btn-primary btn-sm"
              onClick={() => {
                void session.audio.unlock();
                void session.connect();
              }}
            >
              {t('reconnect')}
            </button>
            <button type="button" className="btn btn-secondary btn-sm" onClick={onCloseTab}>
              {t('closeTab')}
            </button>
          </div>
        </div>
      ) : !session.stream || session.reoffering ? (
        <div className="session-center-notice passthrough">
          <div className="session-center-title">
            {session.reoffering ? t('noticeReoffering') : t('waitingForDisplay')}
          </div>
          <div className="session-center-sub">{session.title}</div>
        </div>
      ) : null}

      {/* Minimal Auto-Dimming Floating Control Toggle Pill OR Edge Restore Tab */}
      {controlBarHidden ? (
        <button
          type="button"
          className="control-restore-tab"
          title={`${t('showControlBar')} (${HIDE_BAR_SHORTCUT})`}
          aria-label={t('showControlBar')}
          onClick={() => {
            setControlBarHidden(false);
            bumpPillActivity();
          }}
        >
          <svg
            width="13"
            height="13"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="2.2"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
          >
            <path d="m15 18-6-6 6-6" />
          </svg>
          <span className={`tab-dot ${dotCls}`} />
        </button>
      ) : (
        <div className="session-pill-anchor">
          <button
            type="button"
            className={`session-control-pill ${pillDimmed ? 'dimmed' : ''} ${drawerOpen ? 'open' : ''}`}
            title={t('controlCenter')}
            aria-label={t('controlCenter')}
            aria-expanded={drawerOpen}
            onPointerEnter={(e) => {
              if (e.pointerType === 'mouse') {
                setPillHovered(true);
                setPillDimmed(false);
              }
            }}
            onPointerLeave={(e) => {
              if (e.pointerType === 'mouse') {
                setPillHovered(false);
              }
            }}
            onFocus={() => {
              setPillFocused(true);
              setPillDimmed(false);
            }}
            onBlur={() => setPillFocused(false)}
            onClick={() => {
              bumpPillActivity();
              setDrawerOpen((v) => !v);
            }}
          >
            <svg
              className="control-pill-icon"
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden="true"
            >
              <line x1="4" y1="21" x2="4" y2="14" />
              <line x1="4" y1="10" x2="4" y2="3" />
              <line x1="12" y1="21" x2="12" y2="12" />
              <line x1="12" y1="8" x2="12" y2="3" />
              <line x1="20" y1="21" x2="20" y2="16" />
              <line x1="20" y1="12" x2="20" y2="3" />
              <line x1="1" y1="14" x2="7" y2="14" />
              <line x1="9" y1="8" x2="15" y2="8" />
              <line x1="17" y1="16" x2="23" y2="16" />
            </svg>
            <span className={`tab-dot ${dotCls}`} />
            {isViewOnly && <span className="pill-view-only-badge">{t('viewOnly')}</span>}
            <svg
              className={`control-pill-chevron ${drawerOpen ? 'open' : ''}`}
              viewBox="0 0 24 24"
              fill="none"
              stroke="currentColor"
              strokeWidth="2.2"
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden="true"
            >
              <path d="m6 9 6 6 6-6" />
            </svg>
          </button>
        </div>
      )}

      {/* Control Center & Settings Drawer */}
      {!controlBarHidden && drawerOpen && (
        <div className="session-drawer">
          <div className="drawer-head">
            <span className="drawer-title-group">
              <span className="drawer-title">{t('controlCenter')}</span>
              {isViewOnly && <span className="pill-view-only-badge">{t('viewOnly')}</span>}
            </span>
            <span className="drawer-stream-meta">
              {vw > 0 ? `${session.stats.codec} / ${vw}×${vh}` : session.stats.codec}
            </span>
          </div>

          <div className="drawer-quick-grid">
            {canControl && (
              <button
                type="button"
                className={`dark-chip ${pcKbdOpen ? 'active' : ''}`}
                onClick={() => {
                  setPcKbdOpen((prev) => {
                    const next = !prev;
                    if (!next) {
                      releaseAllStickyModifiers();
                      if (document.activeElement === kbdProxyRef.current) {
                        kbdProxyRef.current?.blur();
                      }
                    }
                    return next;
                  });
                  setDrawerOpen(false);
                }}
              >
                {t('pcKeyboard')}
              </button>
            )}

            {canControl && (
              <button
                type="button"
                className="dark-chip"
                disabled={session.status !== 'live'}
                onClick={() => {
                  setDrawerOpen(false);
                  fileInputRef.current?.click();
                }}
              >
                {t('sendFile')}
              </button>
            )}

            <button
              type="button"
              className={`dark-chip ${isMuted ? 'danger' : ''}`}
              onClick={() => {
                void session.audio.unlock();
                session.audio.setMuted(!session.audio.muted);
              }}
            >
              {isMuted ? t('unmuteAudio') : t('muteAudio')}
            </button>

            <button
              type="button"
              className={`dark-chip ${debugOpen ? 'active' : ''}`}
              onClick={() => {
                setDebugOpen((prev) => {
                  const next = !prev;
                  if (next && typeof window !== 'undefined' && window.innerWidth <= 767) {
                    setDrawerOpen(false);
                  }
                  return next;
                });
              }}
            >
              {t('debug')}
            </button>

            <button
              type="button"
              className="dark-chip"
              onClick={() => {
                session.requestKeyframe();
                session.log('Keyframe requested');
              }}
            >
              {t('keyframe')}
            </button>
          </div>

          {canControl && (
            <div className="drawer-group">
              <div className="drawer-group-head">
                <span className="drawer-label">{t('inputMode')}</span>
                <span className="drawer-val">{isMouse ? t('modeMouse') : t('modeTouch')}</span>
              </div>
              <div className="dark-chips two-col">
                <button
                  type="button"
                  className={`dark-chip ${!isMouse ? 'active' : ''}`}
                  onClick={() => handleSetInputMode('touch')}
                >
                  {t('modeTouch')}
                </button>
                <button
                  type="button"
                  className={`dark-chip ${isMouse ? 'active' : ''}`}
                  onClick={() => handleSetInputMode('mouse')}
                >
                  {t('modeMouse')}
                </button>
              </div>
            </div>
          )}

          <div className="drawer-group">
            <div className="drawer-group-head">
              <span className="drawer-label">{t('resolution')}</span>
              <span className="drawer-val">
                {formatResolutionLabel(session.resolutionPreset, t)}
              </span>
            </div>
            <div className="dark-chips two-col">
              {resChoices.map((c) => (
                <button
                  key={c.v}
                  type="button"
                  className={`dark-chip ${session.resolutionPreset === c.v ? 'active' : ''}`}
                  onClick={() => {
                    if (session.resolutionPreset !== c.v) {
                      session.resolutionPreset = c.v;
                      onSaveQualityPref({ resolutionPreset: c.v });
                      void session.reoffer();
                    }
                  }}
                >
                  {c.l}
                </button>
              ))}
            </div>
          </div>

          <div className="drawer-group">
            <div className="drawer-group-head">
              <span className="drawer-label">{t('maxFps')}</span>
              <span className="drawer-val">
                {session.maxFps == null ? t('optAuto') : `${session.maxFps} Hz`}
              </span>
            </div>
            <div className="dark-chips">
              {fpsChoices.map((c) => (
                <button
                  key={String(c.v)}
                  type="button"
                  className={`dark-chip ${session.maxFps === c.v ? 'active' : ''}`}
                  onClick={() => {
                    if (session.maxFps !== c.v) {
                      session.maxFps = c.v;
                      onSaveQualityPref({ maxFps: c.v });
                      void session.reoffer();
                    }
                  }}
                >
                  {c.l}
                </button>
              ))}
            </div>
          </div>

          <div className="drawer-group">
            <div className="drawer-group-head">
              <span className="drawer-label">{t('bitrate')}</span>
              <span className="drawer-val">
                {session.bitrateMbps == null ? t('optAuto') : `${session.bitrateMbps} Mbps`}
              </span>
            </div>
            <div className="dark-chips">
              {brChoices.map((c) => (
                <button
                  key={String(c.v)}
                  type="button"
                  className={`dark-chip ${session.bitrateMbps === c.v ? 'active' : ''}`}
                  onClick={() => {
                    session.setBitrate(c.v);
                    onSaveQualityPref({ bitrateMbps: c.v });
                  }}
                >
                  {c.l}
                </button>
              ))}
            </div>
          </div>

          <div className="drawer-actions-col">
            <div className="drawer-actions">
              <button
                type="button"
                className="dark-chip"
                onClick={() => {
                  releaseAllStickyModifiers();
                  setDrawerOpen(false);
                  onSelectHome();
                }}
              >
                {t('homeTab')}
              </button>
              {canFullscreen && (
                <button type="button" className="dark-chip" onClick={toggleFullscreen}>
                  {isFullscreen ? t('exitFullscreen') : t('fullscreen')}
                </button>
              )}
            </div>
            <button
              type="button"
              className="dark-chip drawer-hide-btn"
              onClick={() => {
                setControlBarHidden(true);
                setDrawerOpen(false);
              }}
            >
              <span>{t('hideControlBar')}</span>
              <kbd className="drawer-kbd">{HIDE_BAR_SHORTCUT}</kbd>
            </button>
            <button
              type="button"
              className="dark-chip danger"
              onClick={() => {
                releaseAllStickyModifiers();
                onCloseTab();
              }}
            >
              {t('disconnect')}
            </button>
          </div>
        </div>
      )}

      {/* WebRTC Debug Panel */}
      {debugOpen && (
        <div className="debug-panel">
          <div className="debug-head">
            <span className="debug-title">{t('debugTitle')}</span>
            <div className="debug-head-actions">
              <button type="button" className="debug-copy-btn" onClick={handleCopyLog}>
                {copiedLog ? t('debugCopied') : t('debugCopyLog')}
              </button>
              <button
                type="button"
                className="debug-close-btn"
                aria-label={t('close')}
                title={t('close')}
                onClick={() => setDebugOpen(false)}
              >
                ×
              </button>
            </div>
          </div>
          <div className="debug-row">
            <span className="debug-key">{t('debugIce')}</span>
            <span className="debug-val">{session.stats.iceState}</span>
          </div>
          <div className="debug-row">
            <span className="debug-key">{t('debugConn')}</span>
            <span className="debug-val">{session.stats.connState}</span>
          </div>
          <div className="debug-row">
            <span className="debug-key">{t('debugChannels')}</span>
            <span className="debug-val">
              ctrl:{session.stats.ctrlState} / aud:{session.stats.audioState} ({session.audio.mode})
            </span>
          </div>
          <div className="debug-row">
            <span className="debug-key">{t('debugVideo')}</span>
            <span className="debug-val">
              {session.stats.codec} / {vw}×{vh}
            </span>
          </div>
          <div className="debug-row">
            <span className="debug-key">{t('debugFps')}</span>
            <span className="debug-val">
              {session.stats.fps > 0 ? `${session.stats.fps.toFixed(1)} fps` : '—'}
            </span>
          </div>
          <div className="debug-row">
            <span className="debug-key">{t('debugBitrate')}</span>
            <span className="debug-val">
              {session.stats.bitrateMbps > 0 ? `${session.stats.bitrateMbps.toFixed(1)} Mbps` : '—'}
            </span>
          </div>
          <div className="debug-row">
            <span className="debug-key">{t('debugRttJitter')}</span>
            <span className="debug-val">
              {session.stats.rttMs != null ? `${session.stats.rttMs} ms` : '—'} /{' '}
              {session.stats.jitterMs != null ? `${session.stats.jitterMs} ms` : '—'}
            </span>
          </div>
          <div className="debug-log">
            {session.logs.map((l, idx) => (
              <div key={idx} className={`debug-log-line ${l.isErr ? 'err' : ''}`}>
                {l.ts} {l.msg}
              </div>
            ))}
          </div>
        </div>
      )}

      {/* Mobile PC Virtual Keyboard & Sticky Modifier Bar */}
      {pcKbdOpen && canControl && (
        <div
          className={`pc-kbd-dock ${imeCompact ? 'ime-compact' : ''}`}
          style={
            kbdViewportInset > 0
              ? { bottom: `min(calc(${kbdViewportInset}px + 6px), calc(100% - 92px))` }
              : undefined
          }
          onPointerDown={(e) => e.preventDefault()}
          onMouseDown={(e) => e.preventDefault()}
        >
          <div className="pc-kbd-head">
            <div className="pc-kbd-head-left">
              <button
                type="button"
                className={`pc-kbd-chip ${softKbdFocused ? 'active' : ''}`}
                onClick={toggleSoftKbdFocus}
              >
                <svg
                  width="12"
                  height="12"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  aria-hidden="true"
                >
                  <rect x="2" y="4" width="20" height="16" rx="2" />
                  <path d="M6 8h.01M10 8h.01M14 8h.01M18 8h.01M8 12h.01M12 12h.01M16 12h.01M7 16h10" />
                </svg>
                <span>{t('softKeyboard')}</span>
              </button>
              {!imeCompact && (
                <>
                  <button
                    type="button"
                    className={`pc-kbd-chip ${fnRowOpen ? 'active' : ''}`}
                    onClick={() => setFnRowOpen((v) => !v)}
                  >
                    {t('fnKeys')}
                  </button>
                  <button
                    type="button"
                    className={`pc-kbd-chip ${combosOpen ? 'active' : ''}`}
                    onClick={() => setCombosOpen((v) => !v)}
                  >
                    {t('shortcuts')}
                  </button>
                </>
              )}
            </div>

            <div className="pc-kbd-head-right">
              {hasStickyMods ? (
                <button
                  type="button"
                  className="pc-kbd-chip active"
                  title={t('stickyHint')}
                  onClick={releaseAllStickyModifiers}
                >
                  {MODIFIER_META.filter((m) => stickyMods[m.id] !== 'off')
                    .map((m) => `${m.label}${stickyMods[m.id] === 'locked' ? '🔒' : ''}`)
                    .join('+')}
                </button>
              ) : (
                <span className="pc-kbd-hint">{t('stickyHint')}</span>
              )}
              <button
                type="button"
                className="pc-kbd-close"
                aria-label={t('hide')}
                onClick={() => {
                  releaseAllStickyModifiers();
                  if (document.activeElement === kbdProxyRef.current) {
                    kbdProxyRef.current?.blur();
                  }
                  setPcKbdOpen(false);
                }}
              >
                ×
              </button>
            </div>
          </div>

          {imeCompact ? (
            <div className="pc-kbd-row scroll-row">
              {MODIFIER_META.map((mod) => {
                const st = stickyMods[mod.id];
                return (
                  <button
                    key={mod.id}
                    type="button"
                    className={`pc-key mod compact-key ${st !== 'off' ? st : ''}`}
                    aria-pressed={st !== 'off'}
                    onPointerDown={(e) => {
                      e.preventDefault();
                      if (longPressTimerRef.current !== null) {
                        window.clearTimeout(longPressTimerRef.current);
                      }
                      longPressFiredRef.current = null;
                      longPressTimerRef.current = window.setTimeout(() => {
                        longPressFiredRef.current = mod.id;
                        setModifierState(mod.id, 'locked');
                      }, LONG_PRESS_MS);
                    }}
                    onPointerUp={() => {
                      if (longPressTimerRef.current !== null) {
                        window.clearTimeout(longPressTimerRef.current);
                        longPressTimerRef.current = null;
                      }
                    }}
                    onPointerCancel={() => {
                      if (longPressTimerRef.current !== null) {
                        window.clearTimeout(longPressTimerRef.current);
                        longPressTimerRef.current = null;
                      }
                    }}
                    onClick={() => {
                      void session.audio.unlock();
                      if (longPressFiredRef.current === mod.id) {
                        longPressFiredRef.current = null;
                        return;
                      }
                      cycleModifier(mod.id);
                    }}
                  >
                    {st === 'locked' && <span className="mod-lock-bar" aria-hidden="true" />}
                    {st === 'latched' && <span className="mod-state-dot" aria-hidden="true" />}
                    <span>{mod.label}</span>
                  </button>
                );
              })}
              <span className="pc-kbd-sep" />
              {PC_SPECIAL_KEYS.map((k) => (
                <button
                  key={k.label}
                  type="button"
                  className="pc-key compact-key"
                  onClick={() => {
                    void session.audio.unlock();
                    sendVirtualKey(k.vk);
                  }}
                >
                  {k.label}
                </button>
              ))}
              <span className="pc-kbd-sep" />
              {ARROW_KEYS.map((ak) => (
                <button
                  key={ak.titleKey}
                  type="button"
                  className="pc-key arrow compact-key"
                  title={t(ak.titleKey)}
                  aria-label={t(ak.titleKey)}
                  onClick={() => {
                    void session.audio.unlock();
                    sendVirtualKey(ak.vk);
                  }}
                >
                  {ak.label}
                </button>
              ))}
              <span className="pc-kbd-sep" />
              {QUICK_COMBOS.map((combo) => (
                <button
                  key={combo.label}
                  type="button"
                  className="pc-key combo"
                  onClick={() => {
                    void session.audio.unlock();
                    sendQuickCombo(combo.mods, combo.keyVk);
                  }}
                >
                  {combo.label}
                </button>
              ))}
            </div>
          ) : (
            <>
              {combosOpen && (
                <div className="pc-kbd-row scroll-row">
                  {QUICK_COMBOS.map((combo) => (
                    <button
                      key={combo.label}
                      type="button"
                      className="pc-key combo"
                      onClick={() => {
                        void session.audio.unlock();
                        sendQuickCombo(combo.mods, combo.keyVk);
                      }}
                    >
                      {combo.label}
                    </button>
                  ))}
                </div>
              )}

              {fnRowOpen && (
                <div className="pc-kbd-row scroll-row">
                  {F_KEYS.map((fk) => (
                    <button
                      key={fk.label}
                      type="button"
                      className="pc-key fn"
                      onClick={() => {
                        void session.audio.unlock();
                        sendVirtualKey(fk.vk);
                      }}
                    >
                      {fk.label}
                    </button>
                  ))}
                </div>
              )}

              <div className="pc-kbd-row">
                <div className="pc-kbd-group">
                  {MODIFIER_META.map((mod) => {
                    const st = stickyMods[mod.id];
                    return (
                      <button
                        key={mod.id}
                        type="button"
                        className={`pc-key mod ${st !== 'off' ? st : ''}`}
                        aria-pressed={st !== 'off'}
                        onPointerDown={(e) => {
                          e.preventDefault();
                          if (longPressTimerRef.current !== null) {
                            window.clearTimeout(longPressTimerRef.current);
                          }
                          longPressFiredRef.current = null;
                          longPressTimerRef.current = window.setTimeout(() => {
                            longPressFiredRef.current = mod.id;
                            setModifierState(mod.id, 'locked');
                          }, LONG_PRESS_MS);
                        }}
                        onPointerUp={() => {
                          if (longPressTimerRef.current !== null) {
                            window.clearTimeout(longPressTimerRef.current);
                            longPressTimerRef.current = null;
                          }
                        }}
                        onPointerCancel={() => {
                          if (longPressTimerRef.current !== null) {
                            window.clearTimeout(longPressTimerRef.current);
                            longPressTimerRef.current = null;
                          }
                        }}
                        onClick={() => {
                          void session.audio.unlock();
                          if (longPressFiredRef.current === mod.id) {
                            longPressFiredRef.current = null;
                            return;
                          }
                          cycleModifier(mod.id);
                        }}
                      >
                        {st === 'locked' && <span className="mod-lock-bar" aria-hidden="true" />}
                        {st === 'latched' && <span className="mod-state-dot" aria-hidden="true" />}
                        <span>{mod.label}</span>
                      </button>
                    );
                  })}
                </div>

                <span className="pc-kbd-sep" />

                <div className="pc-kbd-group">
                  {PC_SPECIAL_KEYS.slice(0, 3).map((k) => (
                    <button
                      key={k.label}
                      type="button"
                      className="pc-key"
                      onClick={() => {
                        void session.audio.unlock();
                        sendVirtualKey(k.vk);
                      }}
                    >
                      {k.label}
                    </button>
                  ))}
                </div>
              </div>

              <div className="pc-kbd-row">
                <div className="pc-kbd-group">
                  {PC_SPECIAL_KEYS.slice(3).map((k) => (
                    <button
                      key={k.label}
                      type="button"
                      className="pc-key"
                      onClick={() => {
                        void session.audio.unlock();
                        sendVirtualKey(k.vk);
                      }}
                    >
                      {k.label}
                    </button>
                  ))}
                </div>

                <span className="pc-kbd-sep" />

                <div className="pc-kbd-group">
                  {ARROW_KEYS.map((ak) => (
                    <button
                      key={ak.titleKey}
                      type="button"
                      className="pc-key arrow"
                      title={t(ak.titleKey)}
                      aria-label={t(ak.titleKey)}
                      onClick={() => {
                        void session.audio.unlock();
                        sendVirtualKey(ak.vk);
                      }}
                    >
                      {ak.label}
                    </button>
                  ))}
                </div>
              </div>

              <div className="pc-kbd-row">
                <button
                  type="button"
                  className="pc-key action-key"
                  title={t('keyBackspace')}
                  aria-label={t('keyBackspace')}
                  onClick={() => {
                    void session.audio.unlock();
                    sendVirtualKey(VK_BACKSPACE);
                  }}
                >
                  ⌫ {t('keyBackspace')}
                </button>
                <button
                  type="button"
                  className="pc-key space-key"
                  title={t('keySpace')}
                  aria-label={t('keySpace')}
                  onClick={() => {
                    void session.audio.unlock();
                    sendVirtualKey(VK_SPACE);
                  }}
                >
                  {t('keySpace')}
                </button>
                <button
                  type="button"
                  className="pc-key action-key"
                  title={t('keyEnter')}
                  aria-label={t('keyEnter')}
                  onClick={() => {
                    void session.audio.unlock();
                    sendVirtualKey(VK_RETURN);
                  }}
                >
                  ↵ {t('keyEnter')}
                </button>
              </div>
            </>
          )}
        </div>
      )}

      {/* Minimizable Mouse Action Bar (Mouse Mode, hidden while PC Keyboard is docked) */}
      {showMouseUi && !pcKbdOpen && (
        <div className="mouse-bar-wrap">
          {mouseBarMin ? (
            <button
              type="button"
              className="mouse-bar-toggle"
              title={t('expandMouseBar')}
              aria-label={t('expandMouseBar')}
              onClick={() => setMouseBarMin(false)}
            >
              <svg
                width="14"
                height="14"
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                strokeWidth="2.2"
                strokeLinecap="round"
                strokeLinejoin="round"
              >
                <path d="m18 15-6-6-6 6" />
              </svg>
            </button>
          ) : (
            <>
              <button
                type="button"
                className="mouse-bar-btn"
                onClick={() => {
                  void session.audio.unlock();
                  clickMouseBtn(BTN_LEFT);
                }}
              >
                {t('mouseLeft')}
              </button>
              <button
                type="button"
                className="mouse-bar-btn"
                onClick={() => {
                  void session.audio.unlock();
                  clickMouseBtn(BTN_MIDDLE);
                }}
              >
                {t('mouseMiddle')}
              </button>
              <button
                type="button"
                className="mouse-bar-btn"
                onClick={() => {
                  void session.audio.unlock();
                  clickMouseBtn(BTN_RIGHT);
                }}
              >
                {t('mouseRight')}
              </button>
              <button
                type="button"
                className={`mouse-bar-btn ${dragLocked ? 'active' : ''}`}
                onClick={() => {
                  void session.audio.unlock();
                  applyDragLock(!dragLocked);
                }}
              >
                {dragLocked ? t('mouseDragOn') : t('mouseDrag')}
              </button>
              <button
                type="button"
                className="mouse-bar-toggle"
                title={t('pcKeyboard')}
                aria-label={t('pcKeyboard')}
                onClick={() => setPcKbdOpen(true)}
              >
                <svg
                  width="14"
                  height="14"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                >
                  <rect x="2" y="4" width="20" height="16" rx="2" />
                  <path d="M6 8h.01M10 8h.01M14 8h.01M18 8h.01M8 12h.01M12 12h.01M16 12h.01M7 16h10" />
                </svg>
              </button>
              <button
                type="button"
                className="mouse-bar-toggle"
                title={t('minimizeMouseBar')}
                aria-label={t('minimizeMouseBar')}
                onClick={() => setMouseBarMin(true)}
              >
                <svg
                  width="14"
                  height="14"
                  viewBox="0 0 24 24"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="2.2"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                >
                  <path d="m6 9 6 6 6-6" />
                </svg>
              </button>
            </>
          )}
        </div>
      )}

      {/* Audio Autoplay Unlock Toast */}
      {needsAudioUnlock && (
        <button
          type="button"
          className={`session-toast ${pcKbdOpen ? 'above-kbd' : ''}`}
          onClick={() => void session.audio.unlock()}
        >
          {t('audioTapToEnable')}
        </button>
      )}
    </section>
  );
};
