import { createEffect, createMemo, createSignal, For, onCleanup, Show } from "solid-js";
import { Text, View, type NodeMirror } from "@pocketjs/framework/components";
import { createGesture } from "@pocketjs/framework/gesture";
import type { T9Candidate } from "./contract.ts";
import { MENU_BUTTON } from "./menu-input.ts";
import { fitText } from "./presentation.ts";
import type { ThemeColors } from "./theme.ts";
import {
  applyT9CandidateCommit,
  createHoldRepeater,
  formatT9InputPreview,
  isT9CursorBlinkOn,
  paginateT9Labels,
  queryNativeT9,
  queryNativeT9Associate,
  stepT9Page,
  T9_DELETE_PHASE_PAUSE_MS,
  T9_KEYPAD_KEYS,
  T9_MAX_DIGITS,
  T9_MULTITAP_LOWER,
  T9_MULTITAP_TIMEOUT_MS,
  T9_MULTITAP_UPPER,
  T9_PUNCTUATION,
  t9ModeLabel,
  t9ModesForField,
  t9NextMode,
  type T9InputMode,
} from "./t9-keyboard.ts";

export interface T9KeyboardHandle {
  handleFrame(buttons: number, pressed: number, actions: number): void;
}

export interface T9KeyboardModalProps {
  theme: ThemeColors;
  title: string;
  initial: string;
  maxLen: number;
  allowPinyin: boolean;
  defaultMode: T9InputMode;
  isPassword: boolean;
  onConfirm: (value: string) => void;
  onCancel: () => void;
  bindHandle?: (handle: T9KeyboardHandle) => void;
}

const CAND_BAR_MAX_UNITS = 25;
// Fallback logical rect for Row 4 col 3 (`退格`/`删码`) inside centered 448x234 modal card.
const T9_BACKSPACE_BTN_RECT = { x: 350, y: 114, w: 104, h: 26 } as const;

interface BarItem {
  kind: "t9" | "assoc" | "punct" | "multitap";
  label: string;
  candidate?: T9Candidate;
}

export function T9KeyboardModal(props: T9KeyboardModalProps) {
  const th = () => props.theme;
  const [draft, setDraft] = createSignal<string>(props.initial);
  const [mode, setMode] = createSignal<T9InputMode>(props.defaultMode);
  const [showPwd, setShowPwd] = createSignal<boolean>(false);

  // T9 continuous Pinyin state
  const [digits, setDigits] = createSignal<string>("");
  const [syllables, setSyllables] = createSignal<string[]>([]);
  const [sylIdx, setSylIdx] = createSignal<number>(0);
  const [sylLocked, setSylLocked] = createSignal<boolean>(false);
  const [candidates, setCandidates] = createSignal<T9Candidate[]>([]);

  // Contextual association state
  const [assocItems, setAssocItems] = createSignal<string[]>([]);

  // Punctuation state
  const [punctOpen, setPunctOpen] = createSignal<boolean>(false);

  // Multi-tap state (`abc` / `ABC`)
  const [mtKey, setMtKey] = createSignal<string | null>(null);
  const [mtIdx, setMtIdx] = createSignal<number>(0);
  const [mtAt, setMtAt] = createSignal<number>(0);

  // Focus navigation: `keypad` (4x4 grid: cols 0..2 = 9-key, col 3 = actions) or `cand` (candidate bar)
  const [zone, setZone] = createSignal<"keypad" | "cand">("keypad");
  const [padRow, setPadRow] = createSignal<number>(0);
  const [padCol, setPadCol] = createSignal<number>(0);
  const [candIdx, setCandIdx] = createSignal<number>(0);

  // Blinking input caret + long-press rapid deletion state
  const [cursorVisible, setCursorVisible] = createSignal<boolean>(true);
  const [touchDelActive, setTouchDelActive] = createSignal<boolean>(false);
  let lastActivityMs = Date.now();
  let backspaceNode: NodeMirror | null = null;
  const padSquareHold = createHoldRepeater();
  const padConfirmHold = createHoldRepeater();
  const touchDeleteHold = createHoldRepeater();

  function markActivity(now = Date.now()) {
    lastActivityMs = now;
    if (!cursorVisible()) setCursorVisible(true);
  }

  function stopAllDeleteHolds() {
    padSquareHold.stop();
    padConfirmHold.stop();
    touchDeleteHold.stop();
    if (touchDelActive()) setTouchDelActive(false);
  }

  function pauseActiveDeleteHolds(targetMs: number) {
    padSquareHold.pauseUntil(targetMs);
    padConfirmHold.pauseUntil(targetMs);
    touchDeleteHold.pauseUntil(targetMs);
  }

  onCleanup(stopAllDeleteHolds);

  const modes = createMemo(() => t9ModesForField(props.allowPinyin));

  const pendingMtChar = createMemo<string>(() => {
    const k = mtKey();
    if (!k) return "";
    const tbl = mode() === "upper" ? T9_MULTITAP_UPPER : T9_MULTITAP_LOWER;
    const chars = tbl[k];
    if (!chars) return "";
    return chars[mtIdx() % chars.length] ?? "";
  });

  const barItems = createMemo<BarItem[]>(() => {
    if (punctOpen()) {
      return T9_PUNCTUATION.map(ch => ({ kind: "punct", label: ch === " " ? "空格" : ch }));
    }
    if (digits().length > 0) {
      return candidates().map(c => ({ kind: "t9", label: c.text, candidate: c }));
    }
    const k = mtKey();
    if (k) {
      const tbl = mode() === "upper" ? T9_MULTITAP_UPPER : T9_MULTITAP_LOWER;
      const chars = tbl[k] ?? "";
      return chars.split("").map(ch => ({ kind: "multitap", label: ch === " " ? "空格" : ch }));
    }
    if (mode() === "pinyin" && assocItems().length > 0) {
      return assocItems().map(w => ({ kind: "assoc", label: w }));
    }
    return [];
  });

  const pageSlice = createMemo(() =>
    paginateT9Labels(barItems(), item => item.label, candIdx(), CAND_BAR_MAX_UNITS),
  );

  function clearT9() {
    setDigits("");
    setSyllables([]);
    setSylIdx(0);
    setSylLocked(false);
    setCandidates([]);
    setCandIdx(0);
  }

  function clearAssoc() {
    setAssocItems([]);
  }

  function refreshAssoc(text: string) {
    if (!props.allowPinyin || props.isPassword || mode() !== "pinyin") {
      setAssocItems([]);
      return;
    }
    const next = queryNativeT9Associate(text.slice(-4));
    setAssocItems(next);
    setCandIdx(0);
  }

  function runT9Lookup(nextDigits: string, lockedSyl?: string) {
    if (!nextDigits) {
      clearT9();
      return;
    }
    const res = queryNativeT9(nextDigits, lockedSyl);
    setDigits(nextDigits);
    if (!lockedSyl) {
      setSyllables(res.syllables);
      setSylIdx(0);
      setSylLocked(false);
    }
    setCandidates(res.candidates);
    setCandIdx(0);
  }

  function commitMultitap(): boolean {
    const ch = pendingMtChar();
    const had = mtKey() !== null;
    setMtKey(null);
    setMtIdx(0);
    setMtAt(0);
    if (had && ch) {
      if (draft().length < props.maxLen) {
        setDraft(draft() + ch);
        markActivity();
      }
      return true;
    }
    return false;
  }

  function cancelMultitap(): boolean {
    const had = mtKey() !== null;
    setMtKey(null);
    setMtIdx(0);
    setMtAt(0);
    return had;
  }

  function appendText(text: string) {
    const cur = draft();
    const room = Math.max(0, props.maxLen - cur.length);
    if (room > 0) {
      setDraft(cur + text.slice(0, room));
      markActivity();
    }
  }

  function switchMode(next: T9InputMode) {
    stopAllDeleteHolds();
    commitMultitap();
    clearT9();
    clearAssoc();
    setPunctOpen(false);
    setZone("keypad");
    setMode(next);
    markActivity();
  }

  function togglePunct() {
    stopAllDeleteHolds();
    commitMultitap();
    clearT9();
    clearAssoc();
    const next = !punctOpen();
    setPunctOpen(next);
    setCandIdx(0);
    if (!next && zone() === "cand") setZone("keypad");
    markActivity();
  }

  function commitBarItem(index: number) {
    stopAllDeleteHolds();
    const list = barItems();
    const item = list[index];
    if (!item) return;
    markActivity();
    if (item.kind === "punct") {
      const ch = T9_PUNCTUATION[index] ?? "";
      appendText(ch);
      setPunctOpen(false);
      setZone("keypad");
      return;
    }
    if (item.kind === "multitap") {
      setMtIdx(index);
      commitMultitap();
      setZone("keypad");
      return;
    }
    if (item.kind === "assoc") {
      const nextDraft = draft() + item.label.slice(0, Math.max(0, props.maxLen - draft().length));
      setDraft(nextDraft);
      refreshAssoc(nextDraft);
      if (assocItems().length === 0) setZone("keypad");
      return;
    }
    if (item.kind === "t9" && item.candidate) {
      const { draft: nextDraft, remainderDigits } = applyT9CandidateCommit(
        draft(),
        props.maxLen,
        digits(),
        item.candidate,
      );
      setDraft(nextDraft);
      if (remainderDigits.length > 0) {
        runT9Lookup(remainderDigits);
      } else {
        clearT9();
        refreshAssoc(nextDraft);
        setZone("keypad");
      }
    }
  }

  function selectSyllable(idx: number) {
    const list = syllables();
    if (idx < 0 || idx >= list.length) return;
    setSylIdx(idx);
    setSylLocked(true);
    runT9Lookup(digits(), list[idx]);
  }

  function deleteOnce(isRepeat: boolean, now = Date.now()) {
    markActivity(now);
    if (punctOpen()) {
      if (!isRepeat) {
        setPunctOpen(false);
        setZone("keypad");
      }
      stopAllDeleteHolds();
      return;
    }
    if (digits().length > 0) {
      const next = digits().slice(0, -1);
      if (next.length === 0) {
        clearT9();
        refreshAssoc(draft());
        if (zone() === "cand" && assocItems().length === 0) setZone("keypad");
        if (draft().length > 0) {
          // Brief pause after finishing Pinyin digits before deleting committed text.
          pauseActiveDeleteHolds(now + T9_DELETE_PHASE_PAUSE_MS);
        } else {
          stopAllDeleteHolds();
        }
      } else {
        runT9Lookup(next);
      }
      return;
    }
    if (cancelMultitap()) {
      if (draft().length > 0) {
        pauseActiveDeleteHolds(now + T9_DELETE_PHASE_PAUSE_MS);
      } else {
        stopAllDeleteHolds();
      }
      return;
    }
    clearAssoc();
    const cur = draft();
    if (cur.length > 0) {
      const next = cur.slice(0, -1);
      setDraft(next);
      if (zone() === "cand") setZone("keypad");
      if (next.length === 0) stopAllDeleteHolds();
    } else {
      stopAllDeleteHolds();
    }
  }

  function hasDeletableContent(): boolean {
    return digits().length > 0 || mtKey() !== null || draft().length > 0;
  }

  function handleConfirm() {
    stopAllDeleteHolds();
    commitMultitap();
    if (digits().length > 0 && candidates().length > 0) {
      commitBarItem(candIdx());
      if (digits().length > 0) return;
    }
    props.onConfirm(draft());
  }

  function pressKeypadKey(keyId: string) {
    stopAllDeleteHolds();
    markActivity();
    // Expire pending multi-tap first
    if (mtKey() !== null && Date.now() - mtAt() >= T9_MULTITAP_TIMEOUT_MS) {
      commitMultitap();
    }
    if (keyId === "#") {
      switchMode(t9NextMode(mode(), props.allowPinyin));
      return;
    }
    if (keyId === "*") {
      togglePunct();
      return;
    }
    if (punctOpen()) {
      if (keyId === "0") {
        setCandIdx(stepT9Page(barItems(), it => it.label, candIdx(), 1, CAND_BAR_MAX_UNITS));
        return;
      }
      const slot = Number(keyId) - 1;
      const slice = pageSlice();
      if (slot >= 0 && slot < slice.items.length) {
        commitBarItem(slice.start + slot);
      }
      return;
    }
    const curMode = mode();
    if (curMode === "numeric") {
      appendText(keyId);
      return;
    }
    if (curMode === "lower" || curMode === "upper") {
      const tbl = curMode === "upper" ? T9_MULTITAP_UPPER : T9_MULTITAP_LOWER;
      const chars = tbl[keyId];
      if (!chars) return;
      if (mtKey() === keyId) {
        const nextIdx = (mtIdx() + 1) % chars.length;
        setMtIdx(nextIdx);
        setCandIdx(nextIdx);
      } else {
        commitMultitap();
        setMtKey(keyId);
        setMtIdx(0);
        setCandIdx(0);
      }
      setMtAt(Date.now());
      return;
    }
    // Pinyin mode
    if (keyId === "0") {
      if (digits().length > 0 || assocItems().length > 0) {
        setCandIdx(stepT9Page(barItems(), it => it.label, candIdx(), 1, CAND_BAR_MAX_UNITS));
      } else {
        appendText(" ");
      }
      return;
    }
    if (keyId === "1") {
      if (digits().length > 0 && syllables().length > 1) {
        selectSyllable((sylIdx() + 1) % syllables().length);
      } else {
        togglePunct();
      }
      return;
    }
    if (digits().length >= T9_MAX_DIGITS) return;
    const nextDigits = digits() + keyId;
    const res = queryNativeT9(nextDigits);
    if (res.valid) {
      clearAssoc();
      setDigits(nextDigits);
      setSyllables(res.syllables);
      setSylIdx(0);
      setSylLocked(false);
      setCandidates(res.candidates);
      setCandIdx(0);
    }
  }

  function pressActionCol(row: number) {
    if (row === 0) {
      deleteOnce(false);
    } else if (row === 1) {
      stopAllDeleteHolds();
      cancelMultitap();
      clearT9();
      clearAssoc();
      setPunctOpen(false);
      setDraft("");
      setZone("keypad");
      markActivity();
    } else if (row === 2) {
      switchMode(t9NextMode(mode(), props.allowPinyin));
    } else {
      handleConfirm();
    }
  }

  // Touch long-press support directly on the `退格`/`删码` button (Row 4, Col 3).
  createGesture({
    region: {
      node: () => backspaceNode,
      rect: () => T9_BACKSPACE_BTN_RECT,
    },
    tapSlop: 14,
    onDown: () => {
      const now = Date.now();
      const hadPunct = punctOpen();
      setZone("keypad");
      setPadRow(0);
      setPadCol(3);
      setTouchDelActive(true);
      deleteOnce(false, now);
      if (!hadPunct && hasDeletableContent()) {
        touchDeleteHold.start(now);
      }
    },
    onMove: contact => {
      if (Math.abs(contact.dx) > 28 || Math.abs(contact.dy) > 20) {
        touchDeleteHold.stop();
        setTouchDelActive(false);
      }
    },
    onTap: () => {
      // Initial delete already ran onDown; claiming onTap prevents duplicate activation.
    },
    onUp: () => {
      touchDeleteHold.stop();
      setTouchDelActive(false);
    },
    onCancel: () => {
      touchDeleteHold.stop();
      setTouchDelActive(false);
    },
  });

  function tick(buttons: number) {
    const now = Date.now();
    if (mtKey() !== null && now - mtAt() >= T9_MULTITAP_TIMEOUT_MS) {
      commitMultitap();
    }

    if (!(buttons & MENU_BUTTON.square)) {
      padSquareHold.stop();
    }
    if (
      !(buttons & MENU_BUTTON.confirm) ||
      zone() !== "keypad" ||
      padCol() !== 3 ||
      padRow() !== 0
    ) {
      padConfirmHold.stop();
    }

    const repeatSq = padSquareHold.step(now);
    const repeatCf = padConfirmHold.step(now);
    const repeatTc = touchDeleteHold.step(now);
    if (repeatSq || repeatCf || repeatTc) {
      deleteOnce(true, now);
    }

    const blink = isT9CursorBlinkOn(now, lastActivityMs);
    if (blink !== cursorVisible()) {
      setCursorVisible(blink);
    }
  }

  function handleFrame(buttons: number, pressed: number, actions: number) {
    tick(buttons);
    if (pressed === 0 && actions === 0) return;

    if (pressed & MENU_BUTTON.start) {
      handleConfirm();
      return;
    }
    if (pressed & MENU_BUTTON.square) {
      const now = Date.now();
      const hadPunct = punctOpen();
      deleteOnce(false, now);
      if (!hadPunct && hasDeletableContent()) {
        padSquareHold.start(now);
      }
      return;
    }
    if (pressed & MENU_BUTTON.triangle) {
      switchMode(t9NextMode(mode(), props.allowPinyin));
      return;
    }
    if (pressed & MENU_BUTTON.cancel) {
      stopAllDeleteHolds();
      if (punctOpen()) {
        setPunctOpen(false);
        setZone("keypad");
      } else if (digits().length > 0) {
        clearT9();
        setZone("keypad");
      } else if (mtKey() !== null) {
        cancelMultitap();
      } else {
        props.onCancel();
      }
      markActivity();
      return;
    }
    if (pressed & MENU_BUTTON.l) {
      stopAllDeleteHolds();
      if (digits().length > 0 && syllables().length > 1) {
        selectSyllable((sylIdx() + syllables().length - 1) % syllables().length);
      } else if (barItems().length > 0) {
        setCandIdx(stepT9Page(barItems(), it => it.label, candIdx(), -1, CAND_BAR_MAX_UNITS));
      }
      return;
    }
    if (pressed & MENU_BUTTON.r) {
      stopAllDeleteHolds();
      if (digits().length > 0 && syllables().length > 1) {
        selectSyllable((sylIdx() + 1) % syllables().length);
      } else if (barItems().length > 0) {
        setCandIdx(stepT9Page(barItems(), it => it.label, candIdx(), 1, CAND_BAR_MAX_UNITS));
      }
      return;
    }

    const items = barItems();
    if (zone() === "cand") {
      if (items.length === 0) {
        setZone("keypad");
      } else {
        if (actions & MENU_BUTTON.left) {
          stopAllDeleteHolds();
          setCandIdx(c => (c + items.length - 1) % items.length);
          return;
        }
        if (actions & MENU_BUTTON.right) {
          stopAllDeleteHolds();
          setCandIdx(c => (c + 1) % items.length);
          return;
        }
        if (actions & MENU_BUTTON.down) {
          stopAllDeleteHolds();
          setZone("keypad");
          return;
        }
        if (actions & MENU_BUTTON.up) {
          stopAllDeleteHolds();
          if (digits().length > 0 && syllables().length > 1) {
            selectSyllable((sylIdx() + 1) % syllables().length);
          }
          return;
        }
        if (pressed & MENU_BUTTON.confirm) {
          commitBarItem(candIdx());
          return;
        }
      }
    }

    // Keypad 4x4 grid navigation (`col 0..2` = 3x4 T9 keys, `col 3` = 4 right action buttons)
    if (actions & MENU_BUTTON.left) {
      stopAllDeleteHolds();
      setPadCol(c => (c + 3) % 4);
      return;
    }
    if (actions & MENU_BUTTON.right) {
      stopAllDeleteHolds();
      setPadCol(c => (c + 1) % 4);
      return;
    }
    if (actions & MENU_BUTTON.up) {
      stopAllDeleteHolds();
      if (padRow() === 0 && items.length > 0) {
        setZone("cand");
        setCandIdx(c => Math.min(c, items.length - 1));
      } else {
        setPadRow(r => (r + 3) % 4);
      }
      return;
    }
    if (actions & MENU_BUTTON.down) {
      stopAllDeleteHolds();
      setPadRow(r => (r + 1) % 4);
      return;
    }
    if (pressed & MENU_BUTTON.confirm) {
      const col = padCol();
      const row = padRow();
      if (col < 3) {
        const keySpec = T9_KEYPAD_KEYS[row * 3 + col];
        if (keySpec) pressKeypadKey(keySpec.id);
      } else if (row === 0) {
        const now = Date.now();
        const hadPunct = punctOpen();
        deleteOnce(false, now);
        if (!hadPunct && hasDeletableContent()) {
          padConfirmHold.start(now);
        }
      } else {
        pressActionCol(row);
      }
    }
  }

  createEffect(() => {
    props.bindHandle?.({ handleFrame });
  });

  const previewText = createMemo(() => {
    const raw = draft();
    if (!raw) return "";
    const shown = props.isPassword && !showPwd() ? "*".repeat(raw.length) : raw;
    return formatT9InputPreview(shown, pendingMtChar() ? 42 : 46);
  });

  const hasDisplayContent = createMemo(() => draft().length > 0 || pendingMtChar().length > 0);

  const visibleSyllables = createMemo(() => {
    const list = syllables();
    if (list.length === 0) return [];
    const start = Math.max(0, Math.min(sylIdx(), Math.max(0, list.length - 4)));
    return list.slice(start, start + 4).map((syl, offset) => ({ syl, idx: start + offset }));
  });

  const actionLabels = createMemo(() => [
    digits().length > 0 ? "删码" : "退格",
    "清空",
    `模式:${t9ModeLabel(mode())}`,
    "完成",
  ]);

  return (
    <View
      class="absolute inset-0 items-center justify-center"
      style={{ width: 480, height: 247, bgColor: th().overlay }}
    >
      <View
        class="flex-col gap-[5] shadow-lg"
        style={{
          width: 448,
          height: 234,
          paddingT: 7,
          paddingB: 7,
          paddingL: 10,
          paddingR: 10,
          radius: 12,
          bgColor: th().cardFocusBg,
          borderWidth: 1,
          borderColor: th().cardBorder,
        }}
      >
        {/* Row 1: 标题 + 模式切换胶囊 */}
        <View class="flex-row items-center justify-between" style={{ width: 428, height: 18 }}>
          <Text class="text-xs" style={{ textColor: th().ink }}>
            {fitText(props.title, 22)}
          </Text>
          <View class="flex-row items-center gap-[4]">
            <Show when={props.isPassword}>
              <View
                focusable
                onPress={() => setShowPwd(v => !v)}
                class="items-center justify-center"
                style={{
                  height: 16,
                  paddingL: 6,
                  paddingR: 6,
                  radius: 4,
                  bgColor: showPwd() ? th().accentTileBg : th().cardSide1,
                  borderWidth: 1,
                  borderColor: showPwd() ? th().accent : th().cardBorder,
                }}
              >
                <Text class="text-2xs" style={{ textColor: showPwd() ? th().accent : th().ink2 }}>
                  {showPwd() ? "隐密" : "显密"}
                </Text>
              </View>
            </Show>
            <For each={modes()}>
              {m => {
                const active = () => mode() === m;
                return (
                  <View
                    focusable
                    onPress={() => switchMode(m)}
                    class="items-center justify-center"
                    style={{
                      height: 16,
                      paddingL: 7,
                      paddingR: 7,
                      radius: 4,
                      bgColor: active() ? th().accent : th().wellBg,
                    }}
                  >
                    <Text class="text-2xs" style={{ textColor: active() ? "#ffffff" : th().ink3 }}>
                      {t9ModeLabel(m)}
                    </Text>
                  </View>
                );
              }}
            </For>
          </View>
        </View>

        {/* Row 2: 输入内容预览框（实底色 + 闪烁输入光标） */}
        <View
          class="flex-row items-center justify-between"
          style={{
            width: 428,
            height: 24,
            paddingL: 8,
            paddingR: 8,
            radius: 6,
            bgColor: th().btnBg,
            borderWidth: 1,
            borderColor: th().accent,
          }}
        >
          <View class="flex-row items-center overflow-hidden" style={{ width: 370, height: 20 }}>
            <Show when={previewText().length > 0}>
              <Text class="text-xs" style={{ textColor: th().ink }}>
                {previewText()}
              </Text>
            </Show>
            <Show when={pendingMtChar().length > 0}>
              <Text class="text-xs" style={{ textColor: th().accent }}>
                {`[${pendingMtChar()}]`}
              </Text>
            </Show>
            <View
              style={{
                width: 2,
                height: 13,
                marginL: hasDisplayContent() ? 1 : 0,
                radius: 1,
                bgColor: cursorVisible() ? th().accent : "#00000000",
              }}
            />
            <Show when={!hasDisplayContent()}>
              <Text class="text-xs" style={{ marginL: 4, textColor: th().ink3 }}>
                请使用下方9键输入
              </Text>
            </Show>
          </View>
          <Text class="text-2xs" style={{ textColor: th().ink3 }}>
            {`${draft().length}/${props.maxLen}`}
          </Text>
        </View>

        {/* Row 3: 音节/联想提示 + 候选词条 */}
        <View
          class="flex-col justify-between"
          style={{
            width: 428,
            height: 44,
            paddingT: 2,
            paddingB: 2,
            paddingL: 5,
            paddingR: 5,
            radius: 7,
            bgColor: th().cardSide1,
            borderWidth: 1,
            borderColor: zone() === "cand" ? th().accent : th().cardBorder,
          }}
        >
          {/* 3a: 音节切换条 / 状态提示 */}
          <View class="flex-row items-center justify-between" style={{ width: 416, height: 17 }}>
            <Show
              when={digits().length > 0}
              fallback={
                <Text class="text-2xs" style={{ textColor: th().ink3 }}>
                  {punctOpen()
                    ? `标点符号 ${pageSlice().pageIndex + 1}/${pageSlice().totalPages} (触摸直选 · L/R翻页)`
                    : mtKey() !== null
                      ? "连续按键选字母 · 停顿自动上屏 · 或直接点击下方字母"
                      : mode() === "pinyin" && assocItems().length > 0
                        ? "智能联想 (触摸直选 · 按↑键选词)"
                        : "支持T9连拼与简拼 · 长按退格连删 · △切模式 · *标点"}
                </Text>
              }
            >
              <View class="flex-row items-center gap-[4]">
                <For each={visibleSyllables()}>
                  {entry => {
                    const active = () => entry.idx === sylIdx();
                    return (
                      <View
                        focusable
                        onPress={() => selectSyllable(entry.idx)}
                        class="items-center justify-center"
                        style={{
                          height: 15,
                          paddingL: 5,
                          paddingR: 5,
                          radius: 4,
                          bgColor: active() ? th().accent : th().btnBg,
                        }}
                      >
                        <Text class="text-2xs" style={{ textColor: active() ? "#ffffff" : th().ink }}>
                          {entry.syl}
                        </Text>
                      </View>
                    );
                  }}
                </For>
              </View>
              <Text class="text-2xs" style={{ textColor: th().ink3 }}>
                {digits().length > 10 ? digits().slice(-10) : digits()}
              </Text>
            </Show>
          </View>

          {/* 3b: 候选词 / 联想词 / 标点条 */}
          <View class="flex-row items-center justify-between" style={{ width: 416, height: 22 }}>
            <View
              focusable
              onPress={() =>
                setCandIdx(stepT9Page(barItems(), it => it.label, candIdx(), -1, CAND_BAR_MAX_UNITS))
              }
              class="items-center justify-center"
              style={{
                width: 22,
                height: 20,
                radius: 4,
                bgColor: pageSlice().pageIndex > 0 ? th().btnBg : "#00000000",
              }}
            >
              <Text
                class="text-xs"
                style={{ textColor: pageSlice().pageIndex > 0 ? th().ink : th().ink3 }}
              >
                {"<"}
              </Text>
            </View>

            <View class="flex-row items-center gap-[4] overflow-hidden" style={{ width: 366, height: 20 }}>
              <For each={pageSlice().items}>
                {(item, localIdx) => {
                  const realIdx = () => pageSlice().start + localIdx();
                  const active = () =>
                    (zone() === "cand" || digits().length > 0 || punctOpen() || mtKey() !== null) &&
                    realIdx() === candIdx();
                  return (
                    <View
                      focusable
                      onPress={() => commitBarItem(realIdx())}
                      class="items-center justify-center"
                      style={{
                        height: 20,
                        paddingL: 7,
                        paddingR: 7,
                        radius: 5,
                        bgColor: active() ? th().accent : th().cardBg,
                        borderWidth: 1,
                        borderColor: active() ? th().accent : th().cardBorder,
                      }}
                    >
                      <Text class="text-xs" style={{ textColor: active() ? "#ffffff" : th().ink }}>
                        {item.label}
                      </Text>
                    </View>
                  );
                }}
              </For>
            </View>

            <View
              focusable
              onPress={() =>
                setCandIdx(stepT9Page(barItems(), it => it.label, candIdx(), 1, CAND_BAR_MAX_UNITS))
              }
              class="items-center justify-center"
              style={{
                width: 22,
                height: 20,
                radius: 4,
                bgColor: pageSlice().pageIndex + 1 < pageSlice().totalPages ? th().btnBg : "#00000000",
              }}
            >
              <Text
                class="text-xs"
                style={{
                  textColor: pageSlice().pageIndex + 1 < pageSlice().totalPages ? th().ink : th().ink3,
                }}
              >
                {">"}
              </Text>
            </View>
          </View>
        </View>

        {/* Row 4: 经典 3x4 九宫格按键 + 右侧功能列 */}
        <View class="flex-row gap-[8]" style={{ width: 428, height: 118 }}>
          {/* 左侧 3x4 九宫格 */}
          <View class="flex-col gap-[4]" style={{ width: 316, height: 118 }}>
            <For each={[0, 1, 2, 3]}>
              {row => (
                <View class="flex-row gap-[5]" style={{ width: 316, height: 26 }}>
                  <For each={[0, 1, 2]}>
                    {col => {
                      const keySpec = T9_KEYPAD_KEYS[row * 3 + col]!;
                      const focused = () => zone() === "keypad" && padRow() === row && padCol() === col;
                      return (
                        <View
                          focusable
                          onPress={() => {
                            setZone("keypad");
                            setPadRow(row);
                            setPadCol(col);
                            pressKeypadKey(keySpec.id);
                          }}
                          class="flex-row items-center justify-center gap-[5]"
                          style={{
                            width: 102,
                            height: 26,
                            radius: 6,
                            bgColor: focused() ? th().accent : th().btnBg,
                            borderWidth: 1,
                            borderColor: focused() ? th().accent : th().cardBorder,
                          }}
                        >
                          <Text class="text-xs" style={{ textColor: focused() ? "#ffffff" : th().ink }}>
                            {keySpec.label}
                          </Text>
                          <Text class="text-2xs" style={{ textColor: focused() ? "#ffffff" : th().ink3 }}>
                            {keySpec.sub}
                          </Text>
                        </View>
                      );
                    }}
                  </For>
                </View>
              )}
            </For>
          </View>

          {/* 右侧 4 个快捷功能键 */}
          <View class="flex-col gap-[4]" style={{ width: 104, height: 118 }}>
            {/* Row 0: 退格 / 删码（由专属 gesture 承载点击与长按连删，避免重复触发） */}
            <View
              nodeRef={el => { backspaceNode = el; }}
              class="items-center justify-center"
              style={{
                width: 104,
                height: 26,
                radius: 6,
                bgColor: touchDelActive()
                  ? th().accent
                  : zone() === "keypad" && padRow() === 0 && padCol() === 3
                    ? th().accentTileBg
                    : th().btnBg,
                borderWidth: 1,
                borderColor:
                  touchDelActive() || (zone() === "keypad" && padRow() === 0 && padCol() === 3)
                    ? th().accent
                    : th().cardBorder,
              }}
            >
              <Text
                class="text-xs"
                style={{
                  textColor: touchDelActive()
                    ? "#ffffff"
                    : zone() === "keypad" && padRow() === 0 && padCol() === 3
                      ? th().accent
                      : th().ink,
                }}
              >
                {actionLabels()[0]}
              </Text>
            </View>
            <For each={[1, 2, 3]}>
              {row => {
                const focused = () => zone() === "keypad" && padRow() === row && padCol() === 3;
                const isDone = row === 3;
                return (
                  <View
                    focusable
                    onPress={() => {
                      setZone("keypad");
                      setPadRow(row);
                      setPadCol(3);
                      pressActionCol(row);
                    }}
                    class="items-center justify-center"
                    style={{
                      width: 104,
                      height: 26,
                      radius: 6,
                      bgColor: isDone
                        ? th().accent
                        : focused()
                          ? th().accentTileBg
                          : th().btnBg,
                      borderWidth: 1,
                      borderColor: focused() ? (isDone ? th().ink : th().accent) : (isDone ? th().accent : th().cardBorder),
                    }}
                  >
                    <Text
                      class="text-xs"
                      style={{
                        textColor: isDone ? "#ffffff" : focused() ? th().accent : th().ink,
                      }}
                    >
                      {actionLabels()[row]}
                    </Text>
                  </View>
                );
              }}
            </For>
          </View>
        </View>
      </View>
    </View>
  );
}
