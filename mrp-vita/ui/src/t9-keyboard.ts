import type { T9Candidate, T9QueryResult } from "./contract.ts";

export type T9InputMode = "pinyin" | "lower" | "upper" | "numeric";

export interface T9KeySpec {
  id: string;
  label: string;
  sub: string;
}

export const T9_KEYPAD_KEYS: readonly T9KeySpec[] = [
  { id: "1", label: "1", sub: ".,:" },
  { id: "2", label: "2", sub: "ABC" },
  { id: "3", label: "3", sub: "DEF" },
  { id: "4", label: "4", sub: "GHI" },
  { id: "5", label: "5", sub: "JKL" },
  { id: "6", label: "6", sub: "MNO" },
  { id: "7", label: "7", sub: "PQRS" },
  { id: "8", label: "8", sub: "TUV" },
  { id: "9", label: "9", sub: "WXYZ" },
  { id: "*", label: "*", sub: "标点" },
  { id: "0", label: "0", sub: "空格" },
  { id: "#", label: "#", sub: "模式" },
];

export const T9_PUNCTUATION: readonly string[] = [
  "~", "～", "，", "。", "！", "？", "：", "；",
  ".", ":", "_", "-", "@", "!", "?", "/",
  "+", "*", "#", "(", ")", "、", "（", "）",
  "·", "—", "…", "“", "”", "《", "》", " ",
];

export const T9_MULTITAP_LOWER: Record<string, string> = {
  "1": ".,:_-@?!1",
  "2": "abc2",
  "3": "def3",
  "4": "ghi4",
  "5": "jkl5",
  "6": "mno6",
  "7": "pqrs7",
  "8": "tuv8",
  "9": "wxyz9",
  "0": " 0",
};

export const T9_MULTITAP_UPPER: Record<string, string> = {
  "1": ".,:_-@?!1",
  "2": "ABC2",
  "3": "DEF3",
  "4": "GHI4",
  "5": "JKL5",
  "6": "MNO6",
  "7": "PQRS7",
  "8": "TUV8",
  "9": "WXYZ9",
  "0": " 0",
};

export const T9_MAX_DIGITS = 18;
export const T9_MULTITAP_TIMEOUT_MS = 750;
export const T9_CURSOR_BLINK_PERIOD_MS = 1000;
export const T9_CURSOR_BLINK_ON_MS = 530;
export const T9_DELETE_HOLD_DELAY_MS = 320;
export const T9_DELETE_REPEAT_INTERVAL_MS = 60;
export const T9_DELETE_PHASE_PAUSE_MS = 180;

export interface HoldRepeater {
  start(now: number): void;
  stop(): void;
  isActive(): boolean;
  pauseUntil(targetMs: number): void;
  step(now: number): boolean;
}

/**
 * Deterministic hold-to-repeat helper for rapid long-press deletion on both
 * physical buttons (`□` / `×`) and touch-held `退格`/`删码`.
 */
export function createHoldRepeater(
  delayMs = T9_DELETE_HOLD_DELAY_MS,
  intervalMs = T9_DELETE_REPEAT_INTERVAL_MS,
): HoldRepeater {
  let active = false;
  let nextFireAt = 0;
  return {
    start(now: number) {
      active = true;
      nextFireAt = now + delayMs;
    },
    stop() {
      active = false;
      nextFireAt = 0;
    },
    isActive() {
      return active;
    },
    pauseUntil(targetMs: number) {
      if (active && targetMs > nextFireAt) {
        nextFireAt = targetMs;
      }
    },
    step(now: number) {
      if (!active || now < nextFireAt) return false;
      nextFireAt = now + intervalMs;
      return true;
    },
  };
}

/**
 * Format input text for a single-line box with a trailing cursor: when the text
 * exceeds `maxHalfWidthUnits`, keep the trailing suffix (prefixed with `".."`)
 * so the active end and blinking cursor remain visible.
 */
export function formatT9InputPreview(text: string, maxHalfWidthUnits: number): string {
  if (!text || maxHalfWidthUnits <= 0) return "";
  let total = 0;
  for (let i = 0; i < text.length; i++) {
    total += text.charCodeAt(i) > 127 ? 2 : 1;
  }
  if (total <= maxHalfWidthUnits) return text;
  const budget = Math.max(1, maxHalfWidthUnits - 2);
  let used = 0;
  let start = text.length;
  for (let i = text.length - 1; i >= 0; i--) {
    const w = text.charCodeAt(i) > 127 ? 2 : 1;
    if (used + w > budget) break;
    used += w;
    start = i;
  }
  return `..${text.slice(start)}`;
}

export function isT9CursorBlinkOn(now: number, lastActivityMs: number): boolean {
  const elapsed = Math.max(0, now - lastActivityMs);
  return (elapsed % T9_CURSOR_BLINK_PERIOD_MS) < T9_CURSOR_BLINK_ON_MS;
}

export function t9ModesForField(allowPinyin: boolean): readonly T9InputMode[] {
  return allowPinyin
    ? (["pinyin", "lower", "upper", "numeric"] as const)
    : (["lower", "upper", "numeric"] as const);
}

export function t9NextMode(mode: T9InputMode, allowPinyin: boolean): T9InputMode {
  const list = t9ModesForField(allowPinyin);
  const idx = list.indexOf(mode);
  return list[(idx + 1) % list.length]!;
}

export function t9ModeLabel(mode: T9InputMode): string {
  if (mode === "pinyin") return "拼";
  if (mode === "lower") return "abc";
  if (mode === "upper") return "ABC";
  return "123";
}

export interface T9PageSlice<T> {
  pageIndex: number;
  totalPages: number;
  start: number;
  items: T[];
}

/**
 * Pack variable-length Chinese/ASCII candidate labels into fixed-width visual pages
 * so long phrases (e.g. `不好意思`) never clip or overflow the candidate bar.
 */
export function paginateT9Labels<T>(
  items: readonly T[],
  getLabel: (item: T) => string,
  activeIdx: number,
  maxWidthUnits: number,
): T9PageSlice<T> {
  if (items.length === 0) {
    return { pageIndex: 0, totalPages: 1, start: 0, items: [] };
  }
  const pages: Array<{ start: number; items: T[] }> = [];
  let cur: T[] = [];
  let curStart = 0;
  let used = 0;

  for (let i = 0; i < items.length; i++) {
    const label = getLabel(items[i]!);
    let w = 1.1; // pill horizontal padding
    for (let k = 0; k < label.length; k++) {
      w += label.charCodeAt(k) > 127 ? 1.5 : 0.85;
    }
    w = Math.max(w, 2.5);
    if (cur.length > 0 && used + w > maxWidthUnits) {
      pages.push({ start: curStart, items: cur });
      cur = [];
      curStart = i;
      used = 0;
    }
    cur.push(items[i]!);
    used += w;
  }
  if (cur.length > 0) {
    pages.push({ start: curStart, items: cur });
  }
  const clamped = Math.max(0, Math.min(activeIdx, items.length - 1));
  let pageIndex = 0;
  for (let p = 0; p < pages.length; p++) {
    const page = pages[p]!;
    if (clamped >= page.start && clamped < page.start + page.items.length) {
      pageIndex = p;
      break;
    }
  }
  const active = pages[pageIndex]!;
  return {
    pageIndex,
    totalPages: pages.length,
    start: active.start,
    items: active.items,
  };
}

export function stepT9Page<T>(
  items: readonly T[],
  getLabel: (item: T) => string,
  activeIdx: number,
  deltaPages: number,
  maxWidthUnits: number,
): number {
  if (items.length === 0) return 0;
  const pageStarts: number[] = [];
  let used = 0;
  for (let i = 0; i < items.length; i++) {
    const label = getLabel(items[i]!);
    let w = 1.1;
    for (let k = 0; k < label.length; k++) {
      w += label.charCodeAt(k) > 127 ? 1.5 : 0.85;
    }
    w = Math.max(w, 2.5);
    if (i === 0 || used + w > maxWidthUnits) {
      pageStarts.push(i);
      used = w;
    } else {
      used += w;
    }
  }
  if (pageStarts.length <= 1) return activeIdx;
  let curPage = 0;
  for (let p = pageStarts.length - 1; p >= 0; p--) {
    if (pageStarts[p]! <= activeIdx) {
      curPage = p;
      break;
    }
  }
  const nextPage = ((curPage + deltaPages) % pageStarts.length + pageStarts.length) % pageStarts.length;
  return pageStarts[nextPage]!;
}

export function queryNativeT9(digits: string, syllable?: string): T9QueryResult {
  if (!digits) return { syllables: [], candidates: [], valid: false };
  if (globalThis.mrp?.t9Query) {
    try {
      const res = globalThis.mrp.t9Query(syllable ? { digits, syllable } : { digits });
      if (res && typeof res === "object") return res;
    } catch {}
  }
  return { syllables: [], candidates: [], valid: false };
}

export function queryNativeT9Associate(text: string): string[] {
  if (!text) return [];
  if (globalThis.mrp?.t9Associate) {
    try {
      const res = globalThis.mrp.t9Associate({ text });
      if (Array.isArray(res)) return res;
    } catch {}
  }
  return [];
}

export function applyT9CandidateCommit(
  draft: string,
  maxLen: number,
  digits: string,
  cand: T9Candidate,
): { draft: string; remainderDigits: string } {
  const room = Math.max(0, maxLen - draft.length);
  const appended = room > 0 ? cand.text.slice(0, room) : "";
  const consumed = Math.min(cand.consumedDigits, digits.length);
  return {
    draft: draft + appended,
    remainderDigits: digits.slice(consumed),
  };
}
