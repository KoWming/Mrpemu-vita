import { batch, createEffect, createMemo, createSignal, For, Index, on, Show } from "solid-js";
import { Screen, Text, View } from "@pocketjs/framework/components";
import { focusNode } from "@pocketjs/framework/input";
import { createGesture } from "@pocketjs/framework/gesture";
import { onFrame } from "@pocketjs/framework/lifecycle";
import { canCommand, createController } from "./state.ts";
import type { Command, EmulatorSettings, Game } from "./contract.ts";
import { fitText, formatFileSize, gallerySlotIndex, isRunning, layout, problemText, stepSelection, wrapSelection, wrapText } from "./presentation.ts";
import { createMenuRepeater, initialMenu, MENU_BUTTON, menuStep } from "./menu-input.ts";
import { getInitialLetter, pinyinSortKey } from "./pinyin.ts";
import { canonicalGallerySort, sortCatalogGames } from "./gallery-sort.ts";
import { canonicalScreenFilter, SCREEN_FILTER_OPTIONS, stepScreenFilter } from "./screen-filter.ts";
import { StoreView } from "./StoreView.tsx";
import { SettingsView, DEFAULT_SETTINGS } from "./SettingsView.tsx";
import { MopoView } from "./MopoView.tsx";
import { computeStageVisibility, isMopoGameId, resolveMopoTransition } from "./mopo-ui.ts";
import { UiIcon } from "./Icons.tsx";
import { IndexClearPill, ListScrollbar, V34Canvas, V34Footer, V34SubHeader, V34Switch, type FooterItem } from "./UiChrome.tsx";
import {
  calcScrollThumb,
  clampListWindow,
  createListMomentum,
  LIST_SWIPE_STEP_PX,
  LIST_TRACK_HEIGHT,
  LIST_TRACK_TOP_Y,
  LIST_VISIBLE_ROWS,
  scrubListToY,
  scrollSwipeSteps,
  shiftListWindow,
} from "./list-scroll.ts";
import { tickTimers } from "./timers.ts";
import { getTheme, PURE_WING_PALETTE, type ThemeColors } from "./theme.ts";

const GRID_PAGE_SIZE = LIST_VISIBLE_ROWS;
const AZ_KEYS = Array.from({ length: 26 }, (_, i) => String.fromCharCode(65 + i)).concat("#");
const GALLERY_SLOTS = [
  { off: -4, left: -10, top: 40, w: 50, h: 46, op: 0.36, bgKey: "cardSide3" },
  { off: 4, left: 440, top: 40, w: 50, h: 46, op: 0.36, bgKey: "cardSide3" },
  { off: -3, left: 22, top: 35, w: 66, h: 56, op: 0.68, bgKey: "cardSide3" },
  { off: 3, left: 392, top: 35, w: 66, h: 56, op: 0.68, bgKey: "cardSide3" },
  { off: -2, left: 58, top: 29, w: 82, h: 68, op: 0.90, bgKey: "cardSide2" },
  { off: 2, left: 340, top: 29, w: 82, h: 68, op: 0.90, bgKey: "cardSide2" },
  { off: -1, left: 102, top: 22, w: 102, h: 82, op: 1.0, bgKey: "cardSide1" },
  { off: 1, left: 276, top: 22, w: 102, h: 82, op: 1.0, bgKey: "cardSide1" },
] as const;

const WING_BIT_NAV_FOOT = 24;
const WING_BIT_NUM_FOOT = 25;
const WING_BIT_MENU = 26;
const T9_KEYS: readonly { key: number; main: string; sub: string; x: number; y: number }[] = [
  { key: 1, main: "1", sub: ".,", x: 352, y: 58 },
  { key: 2, main: "2", sub: "ABC", x: 393, y: 58 },
  { key: 3, main: "3", sub: "DEF", x: 434, y: 58 },
  { key: 4, main: "4", sub: "GHI", x: 352, y: 99 },
  { key: 5, main: "5", sub: "JKL", x: 393, y: 99 },
  { key: 6, main: "6", sub: "MNO", x: 434, y: 99 },
  { key: 7, main: "7", sub: "PQRS", x: 352, y: 140 },
  { key: 8, main: "8", sub: "TUV", x: 393, y: 140 },
  { key: 9, main: "9", sub: "WXYZ", x: 434, y: 140 },
  { key: 10, main: "*", sub: "", x: 352, y: 181 },
  { key: 0, main: "0", sub: "+", x: 393, y: 181 },
  { key: 11, main: "#", sub: "", x: 434, y: 181 },
];

function pad2(n: number): string {
  return n < 10 ? `0${n}` : `${n}`;
}

function sameSettings(a: EmulatorSettings, b: EmulatorSettings): boolean {
  const ka = Object.keys(a) as (keyof EmulatorSettings)[];
  const kb = Object.keys(b) as (keyof EmulatorSettings)[];
  if (ka.length !== kb.length) return false;
  for (let i = 0; i < ka.length; i++) {
    const k = ka[i];
    const va = a[k];
    const vb = b[k];
    if (Array.isArray(va) && Array.isArray(vb)) {
      if (va.length !== vb.length) return false;
      for (let j = 0; j < va.length; j++) {
        if (va[j] !== vb[j]) return false;
      }
    } else if (va !== vb) {
      return false;
    }
  }
  return true;
}

/** Native owns every press and touch in this branch. No focusable/onPress props. */
function RunningPanel(props: {
  title: string;
  showFps?: boolean;
  fps?: number;
  keypadSide?: string;
  pureWings?: boolean;
  pureKeys?: boolean;
  pressedMask?: number;
  theme?: string;
}) {
  const th = () => getTheme(props.theme);
  const pure = () => Boolean(props.pureWings);
  const showKeys = () => !pure() || Boolean(props.pureKeys);
  const isReversed = () => props.keypadSide === "reverse";
  const navX = () => (isReversed() ? 342 : 0);
  const numX = () => (isReversed() ? 0 : 342);
  const numShift = () => (isReversed() ? -342 : 0);
  const iconTone = () => (pure() ? "pure" : th().id);
  const isDown = (bit: number) => ((((props.pressedMask ?? 0) >>> bit) & 1) !== 0);
  const keyBg = (bit?: number) => {
    const down = bit !== undefined && isDown(bit);
    if (pure()) return down ? PURE_WING_PALETTE.keyActiveBg : PURE_WING_PALETTE.keyBg;
    return down ? th().wingKeyActiveBg : th().wingKeyBg;
  };
  const keyBorder = (bit?: number) => {
    const down = bit !== undefined && isDown(bit);
    if (pure()) return down ? PURE_WING_PALETTE.keyActiveBorder : PURE_WING_PALETTE.keyBorder;
    return down ? th().accent : th().wingKeyBorder;
  };
  const keyInk = (bit?: number) => {
    const down = bit !== undefined && isDown(bit);
    if (pure()) return down ? PURE_WING_PALETTE.keyActiveInk : PURE_WING_PALETTE.ink;
    return down ? th().accent : th().ink;
  };
  const keySubInk = (bit?: number) => {
    const down = bit !== undefined && isDown(bit);
    if (pure()) return down ? PURE_WING_PALETTE.keyActiveInk : PURE_WING_PALETTE.muted;
    return down ? th().accent : th().ink3;
  };
  const hasKeyShadow = (bit: number) => !pure() && !isDown(bit);
  const mutedInk = () => (pure() ? PURE_WING_PALETTE.muted : th().ink3);
  const hairlineColor = () => (pure() ? PURE_WING_PALETTE.hairline : th().hairline);

  return (
    <View class="absolute inset-0" style={{ width: 480, height: 272 }}>
      {/* 导航侧翼底板（138×272） */}
      <View
        class="absolute"
        style={{
          insetL: navX(),
          insetT: 0,
          width: 138,
          height: 272,
          bgColor: pure() ? PURE_WING_PALETTE.bg : th().wingBgFrom,
        }}
      />
      {/* 数字侧翼底板（138×272） */}
      <View
        class="absolute"
        style={{
          insetL: numX(),
          insetT: 0,
          width: 138,
          height: 272,
          bgColor: pure() ? PURE_WING_PALETTE.bg : th().wingBgFrom,
        }}
      />

      {/* 两侧翼内分割线（纯净收起按键时隐藏） */}
      <Show when={!pure() || showKeys()}>
        <View class="absolute" style={{ insetL: layout.game.x - 1, insetT: 0, width: 1, height: 272, bgColor: hairlineColor() }} />
        <View class="absolute" style={{ insetL: layout.game.x + layout.game.width, insetT: 0, width: 1, height: 272, bgColor: hairlineColor() }} />
      </Show>

      {/* 导航翼顶栏：无边框菜单按钮 + 游戏标题 */}
      <View class="absolute flex-row items-center justify-between" style={{ insetL: navX() + 10, insetT: 9, width: 118, height: 19 }}>
        <View
          class="flex-row items-center gap-[4]"
          style={{
            height: 18,
            paddingL: 3,
            paddingR: 4,
            radius: 5,
            bgColor: isDown(WING_BIT_MENU) ? (pure() ? PURE_WING_PALETTE.actionActiveBg : th().wingKeyActiveBg) : "#00000000",
          }}
        >
          <UiIcon kind="wing-pause" theme={iconTone()} box={10} />
          <Text
            class="text-xs"
            style={{
              textColor: isDown(WING_BIT_MENU)
                ? (pure() ? PURE_WING_PALETTE.keyActiveInk : th().accent)
                : (pure() ? PURE_WING_PALETTE.menuInk : th().ink),
            }}
          >
            菜单
          </Text>
        </View>
        <Show when={!pure() || showKeys()}>
          <Text class="text-xs" style={{ textColor: mutedInk() }}>{fitText(props.title, 10)}</Text>
        </Show>
      </View>
      <Show when={!pure() || showKeys()}>
        <View class="absolute" style={{ insetL: navX() + 10, insetT: 32, width: 118, height: 1, bgColor: hairlineColor() }} />
      </Show>

      {/* 数字翼顶栏：数字键盘 + FPS / T9 */}
      <Show when={!pure() || showKeys()}>
        <View class="absolute flex-row items-center justify-between" style={{ insetL: numX() + 10, insetT: 9, width: 118, height: 19 }}>
          <Text class="text-xs" style={{ textColor: mutedInk() }}>数字键盘</Text>
          <Show when={props.showFps} fallback={<Text class="text-2xs" style={{ textColor: mutedInk() }}>T9</Text>}>
            <View class="flex-row items-center gap-[2]">
              <Text class="text-xs font-bold" style={{ textColor: pure() ? PURE_WING_PALETTE.fpsInk : th().ink }}>
                {`${Math.round(props.fps || 0)}`}
              </Text>
              <Text class="text-2xs" style={{ textColor: mutedInk() }}>FPS</Text>
            </View>
          </Show>
        </View>
        <View class="absolute" style={{ insetL: numX() + 10, insetT: 32, width: 118, height: 1, bgColor: hairlineColor() }} />
      </Show>

      {/* 导航翼按键：左软键 / 右软键 + 114×114 十字方向盘 */}
      <Show when={showKeys()}>
        <View
          class={hasKeyShadow(17) ? "absolute items-center justify-center border shadow" : "absolute items-center justify-center border"}
          style={{ insetL: navX() + 10, insetT: 61 + (isDown(17) ? 1 : 0), width: 56, height: 28, radius: 7, bgColor: keyBg(17), borderColor: keyBorder(17) }}
        >
          <Text class="text-xs" style={{ textColor: keyInk(17) }}>左软键</Text>
        </View>
        <View
          class={hasKeyShadow(18) ? "absolute items-center justify-center border shadow" : "absolute items-center justify-center border"}
          style={{ insetL: navX() + 72, insetT: 61 + (isDown(18) ? 1 : 0), width: 56, height: 28, radius: 7, bgColor: keyBg(18), borderColor: keyBorder(18) }}
        >
          <Text class="text-xs" style={{ textColor: keyInk(18) }}>右软键</Text>
        </View>

        <View
          class="absolute border"
          style={{
            insetL: navX() + 12,
            insetT: 100,
            width: 114,
            height: 114,
            radius: 14,
            bgColor: pure() ? PURE_WING_PALETTE.wellBg : th().wingWell,
            borderColor: pure() ? PURE_WING_PALETTE.wellBorder : th().hairline,
          }}
        />
        <View
          class={hasKeyShadow(12) ? "absolute items-center justify-center border shadow" : "absolute items-center justify-center border"}
          style={{ insetL: navX() + 52, insetT: 103 + (isDown(12) ? 1 : 0), width: 34, height: 33, radius: 7, bgColor: keyBg(12), borderColor: keyBorder(12) }}
        >
          <UiIcon kind="wing-up" theme={iconTone()} box={14} />
        </View>
        <View
          class={hasKeyShadow(14) ? "absolute items-center justify-center border shadow" : "absolute items-center justify-center border"}
          style={{ insetL: navX() + 15, insetT: 140 + (isDown(14) ? 1 : 0), width: 33, height: 34, radius: 7, bgColor: keyBg(14), borderColor: keyBorder(14) }}
        >
          <UiIcon kind="wing-left" theme={iconTone()} box={14} />
        </View>
        <View
          class={hasKeyShadow(20) ? "absolute items-center justify-center shadow" : "absolute items-center justify-center"}
          style={{
            insetL: navX() + 52,
            insetT: 140 + (isDown(20) ? 1 : 0),
            width: 34,
            height: 34,
            radius: 999,
            bgColor: isDown(20)
              ? (pure() ? PURE_WING_PALETTE.okActiveBg : th().accent2)
              : (pure() ? PURE_WING_PALETTE.okBg : th().accent),
            borderWidth: pure() ? 1 : 0,
            borderColor: isDown(20)
              ? (pure() ? PURE_WING_PALETTE.okActiveBorder : "#00000000")
              : (pure() ? PURE_WING_PALETTE.okBorder : "#00000000"),
          }}
        >
          <Text class="text-2xs font-bold" style={{ textColor: pure() ? PURE_WING_PALETTE.okText : "#ffffff" }}>OK</Text>
        </View>
        <View
          class={hasKeyShadow(15) ? "absolute items-center justify-center border shadow" : "absolute items-center justify-center border"}
          style={{ insetL: navX() + 90, insetT: 140 + (isDown(15) ? 1 : 0), width: 33, height: 34, radius: 7, bgColor: keyBg(15), borderColor: keyBorder(15) }}
        >
          <UiIcon kind="wing-right" theme={iconTone()} box={14} />
        </View>
        <View
          class={hasKeyShadow(13) ? "absolute items-center justify-center border shadow" : "absolute items-center justify-center border"}
          style={{ insetL: navX() + 52, insetT: 178 + (isDown(13) ? 1 : 0), width: 34, height: 33, radius: 7, bgColor: keyBg(13), borderColor: keyBorder(13) }}
        >
          <UiIcon kind="wing-down" theme={iconTone()} box={14} />
        </View>

        {/* 数字翼 3×4 T9 按键 */}
        <For each={T9_KEYS}>
          {k => (
            <View
              class={hasKeyShadow(k.key) ? "absolute flex-col items-center justify-center border shadow" : "absolute flex-col items-center justify-center border"}
              style={{
                insetL: k.x + numShift(),
                insetT: k.y + (isDown(k.key) ? 1 : 0),
                width: 36,
                height: 36,
                radius: 7,
                bgColor: keyBg(k.key),
                borderColor: keyBorder(k.key),
              }}
            >
              <Text class="text-xs" style={{ textColor: keyInk(k.key) }}>{k.main}</Text>
              <Show when={k.sub}>
                <Text class="text-2xs" style={{ textColor: keySubInk(k.key) }}>{k.sub}</Text>
              </Show>
              <Show when={k.main === "5"}>
                <View class="absolute" style={{ insetL: 15, insetT: 31, width: 6, height: 2, radius: 1, bgColor: th().accent }} />
              </Show>
            </View>
          )}
        </For>
      </Show>

      {/* 导航翼底栏：纯净黑边 / 左右反转 */}
      <Show when={!pure()}>
        <View
          class="absolute flex-row items-center justify-center gap-[5] border"
          style={{
            insetL: navX() + 10,
            insetT: 241 + (isDown(WING_BIT_NAV_FOOT) ? 1 : 0),
            width: 118,
            height: 22,
            radius: 6,
            bgColor: isDown(WING_BIT_NAV_FOOT) ? th().wingKeyActiveBg : th().wingBgFrom,
            borderColor: isDown(WING_BIT_NAV_FOOT) ? th().accent : hairlineColor(),
          }}
        >
          <UiIcon kind="wing-frame" theme={th().id} box={10} />
          <Text class="text-xs" style={{ textColor: isDown(WING_BIT_NAV_FOOT) ? th().accent : mutedInk() }}>纯净黑边</Text>
        </View>
      </Show>
      <Show when={pure() && showKeys()}>
        <View
          class="absolute flex-row items-center justify-center gap-[5] border"
          style={{
            insetL: navX() + 10,
            insetT: 241 + (isDown(WING_BIT_NAV_FOOT) ? 1 : 0),
            width: 118,
            height: 22,
            radius: 6,
            bgColor: isDown(WING_BIT_NAV_FOOT) ? PURE_WING_PALETTE.actionActiveBg : PURE_WING_PALETTE.bg,
            borderColor: isDown(WING_BIT_NAV_FOOT) ? PURE_WING_PALETTE.actionActiveBorder : PURE_WING_PALETTE.actionBorder,
          }}
        >
          <UiIcon kind="wing-swap" theme="pure" box={10} />
          <Text class="text-xs" style={{ textColor: isDown(WING_BIT_NAV_FOOT) ? PURE_WING_PALETTE.actionActiveText : PURE_WING_PALETTE.actionText }}>左右反转</Text>
        </View>
      </Show>

      {/* 数字翼底栏：左右反转 / 唤出按键 / 收起按键 */}
      <View
        class="absolute flex-row items-center justify-center gap-[5] border"
        style={{
          insetL: numX() + 10,
          insetT: 241 + (isDown(WING_BIT_NUM_FOOT) ? 1 : 0),
          width: 118,
          height: 22,
          radius: 6,
          bgColor: isDown(WING_BIT_NUM_FOOT)
            ? (pure() ? PURE_WING_PALETTE.actionActiveBg : th().wingKeyActiveBg)
            : (pure() ? PURE_WING_PALETTE.bg : th().wingBgFrom),
          borderColor: isDown(WING_BIT_NUM_FOOT)
            ? (pure() ? PURE_WING_PALETTE.actionActiveBorder : th().accent)
            : (pure() ? PURE_WING_PALETTE.actionBorder : hairlineColor()),
        }}
      >
        <UiIcon kind={pure() ? "wing-keys" : "wing-swap"} theme={iconTone()} box={10} />
        <Text
          class="text-xs"
          style={{
            textColor: isDown(WING_BIT_NUM_FOOT)
              ? (pure() ? PURE_WING_PALETTE.actionActiveText : th().accent)
              : (pure() ? PURE_WING_PALETTE.actionText : mutedInk()),
          }}
        >
          {pure() ? (showKeys() ? "收起按键" : "唤出按键") : "左右反转"}
        </Text>
      </View>
    </View>
  );
}

export default function App() {
  const controller = createController();
  const initialUiState = controller.refresh();
  const [state, setState] = createSignal(initialUiState);
  const [menu, setMenu] = createSignal(initialMenu());
  const [everLaunched, setEverLaunched] = createSignal(
    initialUiState.host?.phase === "loading"
      || initialUiState.host?.phase === "running"
      || initialUiState.host?.phase === "paused",
  );
  const [activeMopoSession, setActiveMopoSession] = createSignal(
    isMopoGameId(initialUiState.host?.gameId),
  );
  const [libView, setLibView] = createSignal<"gallery" | "grid">("gallery");
  const [galleryFocus, setGalleryFocus] = createSignal<"cards" | "dock">("cards");
  const [dockIndex, setDockIndex] = createSignal(0);
  const [letterFilter, setLetterFilter] = createSignal<string | null>(null);
  const [showAz, setShowAz] = createSignal(false);
  const [azCursor, setAzCursor] = createSignal(0);

  const readSettings = (): EmulatorSettings => {
    if (globalThis.mrp?.getSettings) {
      try {
        const s = globalThis.mrp.getSettings();
        if (s && typeof s === "object") return { ...DEFAULT_SETTINGS, ...s };
      } catch {}
    }
    return { ...DEFAULT_SETTINGS };
  };
  const readPureKeys = (): boolean => {
    if (globalThis.mrp?.getPureKeys) {
      try { return Boolean(globalThis.mrp.getPureKeys()); } catch {}
    }
    return false;
  };

  const readSettingsVersion = (): number | null => {
    if (globalThis.mrp?.getSettingsVersion) {
      try {
        const v = globalThis.mrp.getSettingsVersion();
        if (typeof v === "number") return v;
      } catch {}
    }
    return null;
  };
  let lastSyncedSettingsVer = readSettingsVersion();
  const [currentSettings, setCurrentSettings] = createSignal<EmulatorSettings>(readSettings());
  const [pureKeys, setPureKeys] = createSignal<boolean>(readPureKeys());
  const syncSettings = () => {
    const ver = readSettingsVersion();
    if (ver === null || ver !== lastSyncedSettingsVer) {
      lastSyncedSettingsVer = ver;
      const next = readSettings();
      if (!sameSettings(currentSettings(), next)) setCurrentSettings(next);
    }
    const pk = readPureKeys();
    if (pk !== pureKeys()) setPureKeys(pk);
  };
  const saveQuickSettings = (patch: Partial<EmulatorSettings>) => {
    const next = { ...currentSettings(), ...patch };
    setCurrentSettings(next);
    if (globalThis.mrp?.saveSettings) {
      try {
        globalThis.mrp.saveSettings(next);
        lastSyncedSettingsVer = readSettingsVersion();
      } catch {}
    }
  };

  let frameButtons = 0;
  const touch = (action: () => void) => () => { if (frameButtons === 0) action(); };
  const update = (next: ReturnType<typeof controller.snapshot>) => {
    const prevPhase = state().host?.phase;
    const nextPhase = next.host?.phase;
    const nextGameId = next.host?.gameId;
    batch(() => {
      if (nextPhase !== prevPhase || isMopoGameId(nextGameId)) {
        const current = menu();
        const transition = resolveMopoTransition({
          prevPhase,
          nextPhase,
          nextGameId,
          currentMenuMode: current.mode,
          activeMopoSession: activeMopoSession(),
        });
        if (transition.everLaunched) setEverLaunched(true);
        if (transition.activeMopoSession !== activeMopoSession()) {
          setActiveMopoSession(transition.activeMopoSession);
        }
        if (
          transition.menuMode !== current.mode
          || (nextPhase !== prevPhase && (current.offset !== 0 || current.choice !== 0))
        ) {
          setMenu({ mode: transition.menuMode, offset: 0, choice: 0 });
        }
      }
      setState(next);
    });
  };
  const refresh = (reload = false) => update(controller.refresh(reload));
  const send = (command: Command) => {
    if (command.type === "start") {
      const target = indexedCatalog().byId.get(command.gameId);
      if (target) {
        const key = target.metadata?.fileName?.trim() || target.id;
        const prev = currentSettings().recentGames ?? [];
        if (prev[0]?.toLowerCase() !== key.toLowerCase()) {
          const nextRecent = [key, ...prev.filter(item => item.toLowerCase() !== key.toLowerCase())].slice(0, 64);
          setCurrentSettings({ ...currentSettings(), recentGames: nextRecent });
        }
      }
    }
    update(controller.send(command));
  };

  // Fine-grained state slices: catalog memos depend ONLY on `games()` reference,
  // never on `selectedId` / `pending` / `host` updates.
  const games = createMemo(() => state().games);
  const selectedId = createMemo(() => state().selectedId);
  const host = createMemo(() => state().host);
  const phase = createMemo(() => host()?.phase);
  const pending = createMemo(() => state().pending);
  const available = createMemo(() => state().available);
  const problem = createMemo(() => problemText(state()));

  const running = createMemo(() => isRunning(state()));
  const paused = createMemo(() => phase() === "paused");
  const library = createMemo(() => {
    const p = phase();
    return !p || p === "idle" || p === "error";
  });
  const menuMode = createMemo(() => menu().mode);
  const menuChoice = createMemo(() => menu().choice);
  const confirmStop = createMemo(() => menuMode() === "stop");
  const loadingGame = createMemo(() => phase() === "loading" || pending()?.type === "start");
  const th = createMemo(() => getTheme(currentSettings().theme));

  const indexedCatalog = createMemo(() => {
    const list = games();
    const letters = new Map<string, string>();
    const byId = new Map<string, Game>();
    const availableLetters = new Set<string>();
    for (let i = 0; i < list.length; i++) {
      const g = list[i];
      const l = getInitialLetter(g.title, g.metadata?.fileName || g.id);
      letters.set(g.id, l);
      byId.set(g.id, g);
      availableLetters.add(l);
    }
    return { letters, byId, available: availableLetters };
  });

  const gallerySort = createMemo(() => canonicalGallerySort(currentSettings().gallerySort));
  const recentGames = createMemo(() => currentSettings().recentGames ?? []);

  // Compute Pinyin sort keys lazily only when name sorting is actually selected,
  // avoiding a 1,171-game character scan during cold startup and default/recent views.
  const lazySortKeys = createMemo<Map<string, string> | undefined>(() => {
    const sort = gallerySort();
    if (sort !== "name_asc" && sort !== "name_desc") return undefined;
    const list = games();
    const keys = new Map<string, string>();
    for (let i = 0; i < list.length; i++) {
      const g = list[i];
      keys.set(g.id, pinyinSortKey(g.title, g.metadata?.fileName || g.id));
    }
    return keys;
  });

  const sortedGames = createMemo<Game[]>(() => {
    const list = games();
    const sort = gallerySort();
    if (sort === "default") return list;
    if (sort === "recent") return sortCatalogGames(list, sort, recentGames());
    return sortCatalogGames(list, sort, undefined, lazySortKeys());
  });

  const filteredGames = createMemo<Game[]>(() => {
    const list = sortedGames();
    const f = letterFilter();
    if (!f) return list;
    const { letters } = indexedCatalog();
    const matched = list.filter(g => letters.get(g.id) === f);
    return matched.length ? matched : list;
  });

  const filteredLookup = createMemo(() => {
    const idxById = new Map<string, number>();
    const list = filteredGames();
    for (let i = 0; i < list.length; i++) {
      idxById.set(list[i].id, i);
    }
    return idxById;
  });

  const index = createMemo(() => {
    const list = filteredGames();
    if (!list.length) return -1;
    const id = selectedId();
    const found = id ? filteredLookup().get(id) : undefined;
    return found !== undefined ? found : 0;
  });

  const cur = createMemo(() => Math.max(0, index()));

  const selectedGame = createMemo(() => {
    const list = filteredGames();
    const idx = index();
    return idx >= 0 ? list[idx] : undefined;
  });

  const activeGame = createMemo(() => {
    if (library()) {
      const g = selectedGame();
      if (g) return g;
      const id = selectedId();
      return id ? indexedCatalog().byId.get(id) : undefined;
    }
    const id = host()?.gameId;
    return id ? indexedCatalog().byId.get(id) : undefined;
  });
  const title = createMemo(() => {
    const active = activeGame();
    if (active) return active.title;
    const gid = host()?.gameId;
    if (gid && gid.startsWith("__mopo__:")) return gid.slice("__mopo__:".length);
    return gid ?? "尚未选择游戏";
  });
  const start = (): Command => {
    const target = selectedGame()?.id ?? selectedId() ?? "";
    return { type: "start", gameId: target };
  };
  const canStart = createMemo(() => canCommand(state(), start()));
  const triggerStart = () => {
    const cmd = start();
    if (canCommand(state(), cmd)) send(cmd);
  };
  const close = () => setMenu({ ...menu(), mode: "list", choice: 0 });
  const select = (id: string) => {
    if (pending()) return;
    update(controller.select(id));
  };
  const selectAt = (idx: number) => {
    const list = filteredGames();
    if (!list.length) return;
    const clamped = Math.max(0, Math.min(list.length - 1, idx));
    select(list[clamped].id);
  };
  const selectGalleryAt = (idx: number) => {
    const list = filteredGames();
    if (!list.length) return;
    select(list[wrapSelection(0, idx, list.length)].id);
  };

  const isMopoForeground = createMemo(() => activeMopoSession() || isMopoGameId(host()?.gameId));
  createEffect(on(phase, () => {
    setShowAz(false);
    syncSettings();
    focusNode(null);
  }));

  // A–Z index helpers
  const azOptions = createMemo(() => {
    const have = indexedCatalog().available;
    return AZ_KEYS.map((ch, i) => ({ ch, i, ok: have.has(ch) }));
  });
  const openAzModal = () => {
    const opts = azOptions();
    const cur = letterFilter() ? opts.findIndex(k => k.ch === letterFilter()) : -1;
    const fallback = opts.findIndex(k => k.ok);
    setAzCursor(cur >= 0 ? cur : (fallback >= 0 ? fallback : 0));
    setShowAz(true);
  };
  const moveAzCursor = (delta: number) => {
    const opts = azOptions();
    if (!opts.some(k => k.ok)) return;
    let i = azCursor();
    for (let step = 0; step < opts.length; step++) {
      i = ((i + delta) % opts.length + opts.length) % opts.length;
      if (opts[i].ok) { setAzCursor(i); return; }
    }
  };
  const applyAz = (ch?: string) => {
    const target = ch ?? azOptions()[azCursor()]?.ch;
    if (!target) return;
    setLetterFilter(target);
    setShowAz(false);
    setGalleryFocus("cards");
    const list = filteredGames();
    if (list.length) select(list[0].id);
  };
  const clearAz = () => {
    setLetterFilter(null);
    setShowAz(false);
    setGalleryFocus("cards");
  };

  // Gallery horizontal swipe gesture
  let galleryDrag = 0;
  createGesture({
    region: { rect: () => (library() && libView() === "gallery" && !showAz() && menu().mode === "list" ? { x: 0, y: 44, w: 480, h: 126 } : null) },
    axis: "x",
    onPanStart: () => { galleryDrag = 0; },
    onPanMove: contact => {
      galleryDrag += contact.fdx;
      const steps = Math.trunc(galleryDrag / 36);
      if (!steps) return;
      galleryDrag -= steps * 36;
      setGalleryFocus("cards");
      selectGalleryAt(Math.max(0, index()) - steps);
    },
    onPanEnd: () => { galleryDrag = 0; },
    onCancel: () => { galleryDrag = 0; },
  });

  const [gridTop, setGridTop] = createSignal(0);
  const [gridScrubbing, setGridScrubbing] = createSignal(false);
  const gridMomentum = createListMomentum();
  const gridWindowTop = createMemo(() => clampListWindow(cur(), gridTop(), filteredGames().length, GRID_PAGE_SIZE));

  const openGridView = () => {
    gridMomentum.stop();
    setGridScrubbing(false);
    const len = filteredGames().length;
    const aligned = Math.min(Math.floor(cur() / GRID_PAGE_SIZE) * GRID_PAGE_SIZE, Math.max(0, len - GRID_PAGE_SIZE));
    setGridTop(aligned);
    setLibView("grid");
  };

  const scrollGridBy = (delta: number) => {
    const list = filteredGames();
    const len = list.length;
    if (!len || !delta) return;
    const curIdx = cur();
    const { top: nextTop, index: nextIdx } = shiftListWindow(gridWindowTop(), curIdx, delta, len, GRID_PAGE_SIZE);
    setGridTop(nextTop);
    if (nextIdx !== curIdx) selectAt(nextIdx);
  };

  const scrubGridY = (y: number) => {
    const list = filteredGames();
    const len = list.length;
    if (!len) return;
    const thumbH = calcScrollThumb(LIST_TRACK_HEIGHT, len, GRID_PAGE_SIZE);
    const { top: nextTop, index: nextIdx } = scrubListToY(
      y, LIST_TRACK_TOP_Y, LIST_TRACK_HEIGHT, thumbH, len, GRID_PAGE_SIZE,
    );
    setGridTop(nextTop);
    if (nextIdx !== cur()) selectAt(nextIdx);
  };

  const stepGridPage = (delta: number) => {
    gridMomentum.stop();
    const list = filteredGames();
    const len = list.length;
    if (!len) return;
    const nextIdx = stepSelection(cur(), delta, len);
    const nextTop = clampListWindow(nextIdx, gridWindowTop() + delta, len, GRID_PAGE_SIZE);
    setGridTop(nextTop);
    selectAt(nextIdx);
  };

  // Grid vertical swipe gesture (natural direction: swipe UP -> scroll DOWN, swipe DOWN -> scroll UP)
  let gridDrag = 0;
  createGesture({
    region: { rect: () => (library() && libView() === "grid" && !showAz() && menu().mode === "list" ? { x: 16, y: 38, w: 249, h: 192 } : null) },
    axis: "y",
    panSlop: 6,
    onDown: () => { gridMomentum.stop(); },
    onPanStart: () => {
      gridMomentum.stop();
      gridDrag = 0;
    },
    onPanMove: contact => {
      gridDrag += contact.fdy;
      const { steps, remainder } = scrollSwipeSteps(gridDrag, LIST_SWIPE_STEP_PX);
      gridDrag = remainder;
      if (steps !== 0) scrollGridBy(steps);
    },
    onPanEnd: contact => {
      gridDrag = 0;
      gridMomentum.kick(contact.vy, filteredGames().length);
    },
    onCancel: () => {
      gridDrag = 0;
      gridMomentum.stop();
    },
  });

  // Grid right-side scrollbar direct-jump & drag scrubbing
  createGesture({
    region: { rect: () => (library() && libView() === "grid" && !showAz() && menu().mode === "list" ? { x: 265, y: 38, w: 18, h: 192 } : null) },
    axis: "y",
    panSlop: 1,
    onDown: contact => {
      gridMomentum.stop();
      setGridScrubbing(true);
      scrubGridY(contact.y);
    },
    onPanMove: contact => { scrubGridY(contact.y); },
    onTap: contact => {
      scrubGridY(contact.y);
      setGridScrubbing(false);
    },
    onUp: () => { setGridScrubbing(false); },
    onPanEnd: () => { setGridScrubbing(false); },
    onCancel: () => { setGridScrubbing(false); },
  });

  const repeat = createMenuRepeater();
  const [curButtons, setCurButtons] = createSignal(0);
  const [currentFps, setCurrentFps] = createSignal(0);
  const [wingPressMask, setWingPressMask] = createSignal(0);
  let lastFpsPollMs = 0;
  let lastRunSyncMs = 0;
  let prevEdgeButtons = 0;

  onFrame(buttons => {
    tickTimers();
    frameButtons = buttons;
    setCurButtons(buttons);
    refresh();
    const isGameRunning = running();
    const now = Date.now();
    if (isGameRunning) {
      if (globalThis.mrp?.getWingPressMask) {
        try {
          const m = globalThis.mrp.getWingPressMask();
          if (typeof m === "number") setWingPressMask(m >>> 0);
        } catch {}
      }
    } else if (wingPressMask() !== 0) {
      setWingPressMask(0);
    }
    if (isGameRunning && now - lastRunSyncMs >= 120) {
      lastRunSyncMs = now;
      syncSettings();
    }
    if (isGameRunning && currentSettings().showFps && now - lastFpsPollMs >= 240) {
      lastFpsPollMs = now;
      if (globalThis.mrp?.getFps) {
        try {
          const f = globalThis.mrp.getFps();
          if (typeof f === "number") setCurrentFps(f);
        } catch {}
      }
    }
    if (isGameRunning && buttons === 0) {
      gridMomentum.stop();
      prevEdgeButtons = 0;
      return;
    }
    focusNode(null);
    if (menu().mode === "store" || menu().mode === "settings" || menu().mode === "mopo") {
      gridMomentum.stop();
      prevEdgeButtons = buttons;
      return;
    }

    const pressed = buttons & ~prevEdgeButtons;
    prevEdgeButtons = buttons;
    const actions = repeat(buttons);
    if (actions === 0 && pressed === 0) {
      if (library() && libView() === "grid" && !showAz() && gridMomentum.active) {
        const delta = gridMomentum.step();
        if (delta !== 0) scrollGridBy(delta);
      }
      return;
    }
    gridMomentum.stop();

    // A–Z index modal input
    if (showAz()) {
      if (pressed & (MENU_BUTTON.cancel | MENU_BUTTON.square)) { setShowAz(false); return; }
      if (actions & MENU_BUTTON.left) { moveAzCursor(-1); return; }
      if (actions & MENU_BUTTON.right) { moveAzCursor(1); return; }
      if (actions & MENU_BUTTON.up) { moveAzCursor(-9); return; }
      if (actions & MENU_BUTTON.down) { moveAzCursor(9); return; }
      if (pressed & (MENU_BUTTON.confirm | MENU_BUTTON.start)) { applyAz(); return; }
      return;
    }

    // Paused & stop-confirm flow uses tested menuStep contract
    if (paused() || confirmStop()) {
      if (paused() && !confirmStop()) {
        if (pressed & MENU_BUTTON.l) {
          saveQuickSettings({ filter: stepScreenFilter(currentSettings().filter, -1) });
          return;
        }
        if (pressed & MENU_BUTTON.r) {
          saveQuickSettings({ filter: stepScreenFilter(currentSettings().filter, 1) });
          return;
        }
      }
      const result = menuStep(menu(), actions, {
        phase: state().host?.phase ?? "disconnected",
        selected: Math.max(0, index()),
        count: filteredGames().length,
        detailCount: 0,
        pending: !!state().pending,
      });
      setMenu(result.menu);
      if (result.command) send(result.command === "start" ? start() : { type: result.command });
      return;
    }

    if (!library() || state().pending) return;

    // Library gamepad controls aligned with V34
    if (pressed & MENU_BUTTON.select) {
      setMenu({ ...menu(), mode: "settings" });
      return;
    }
    if (pressed & MENU_BUTTON.square) {
      openAzModal();
      return;
    }
    if (pressed & MENU_BUTTON.triangle) {
      if (libView() === "gallery") openGridView();
      else setLibView("gallery");
      return;
    }
    if (pressed & MENU_BUTTON.cancel) {
      if (libView() === "grid") setLibView("gallery");
      else if (galleryFocus() === "dock") setGalleryFocus("cards");
      else if (letterFilter()) clearAz();
      return;
    }

    const activateDockItem = (slot: number) => {
      if (slot === 0) openGridView();
      else if (slot === 1) openAzModal();
      else if (slot === 2) setMenu({ ...menu(), mode: "store" });
      else if (slot === 3) setMenu({ ...menu(), mode: "mopo" });
      else setMenu({ ...menu(), mode: "settings" });
    };

    const list = filteredGames();
    if (libView() === "gallery") {
      if (pressed & MENU_BUTTON.down) {
        if (galleryFocus() !== "dock") setGalleryFocus("dock");
        return;
      }
      if (pressed & MENU_BUTTON.up) {
        if (galleryFocus() !== "cards") setGalleryFocus("cards");
        return;
      }
      if (galleryFocus() === "dock") {
        if (actions & MENU_BUTTON.left) {
          setDockIndex(i => (i + 4) % 5);
          return;
        }
        if (actions & MENU_BUTTON.right) {
          setDockIndex(i => (i + 1) % 5);
          return;
        }
        if (pressed & (MENU_BUTTON.confirm | MENU_BUTTON.start)) {
          activateDockItem(dockIndex());
          return;
        }
        return;
      }
      if (!list.length) return;
      const curIdx = Math.max(0, index());
      const delta =
        actions & MENU_BUTTON.left ? -1
          : actions & MENU_BUTTON.right ? 1
          : pressed & MENU_BUTTON.l ? -5
          : pressed & MENU_BUTTON.r ? 5
          : 0;
      if (delta !== 0) { selectGalleryAt(curIdx + delta); return; }
    } else {
      if (!list.length) return;
      const curIdx = Math.max(0, index());
      if (actions & MENU_BUTTON.up) {
        const nextIdx = stepSelection(curIdx, -1, list.length);
        setGridTop(clampListWindow(nextIdx, gridWindowTop(), list.length, GRID_PAGE_SIZE));
        selectAt(nextIdx);
        return;
      }
      if (actions & MENU_BUTTON.down) {
        const nextIdx = stepSelection(curIdx, 1, list.length);
        setGridTop(clampListWindow(nextIdx, gridWindowTop(), list.length, GRID_PAGE_SIZE));
        selectAt(nextIdx);
        return;
      }
      if (actions & MENU_BUTTON.left || (pressed & MENU_BUTTON.l)) {
        stepGridPage(-GRID_PAGE_SIZE);
        return;
      }
      if (actions & MENU_BUTTON.right || (pressed & MENU_BUTTON.r)) {
        stepGridPage(GRID_PAGE_SIZE);
        return;
      }
    }

    if (pressed & (MENU_BUTTON.confirm | MENU_BUTTON.start)) {
      const cmd = start();
      if (canCommand(state(), cmd)) send(cmd);
    }
  });

  // Keep a single RunningPanel instance across Running, Paused, and Stopping so
  // pressing SELECT or exiting a MopO game never tears down the stage or flashes Gallery.
  const stageVisibility = createMemo(() => computeStageVisibility({
    phase: phase(),
    menuMode: menuMode(),
    activeMopoSession: activeMopoSession(),
  }));
  const showGameStage = () => stageVisibility().showGameStage;
  const showLibrary = () => stageVisibility().showLibrary;

  return (
    <Screen class="relative w-full h-full overflow-hidden" style={{ bgColor: "#00000000" }}>
      {/* 单一 RunningPanel 首次加载时预挂载并跨 Idle/Running/Paused 常驻显隐复用，消除切入/退出重建 90+ 节点的单帧卡顿 */}
      <Show when={everLaunched()}>
        <View
          class={showGameStage() ? "absolute w-full h-full" : "hidden"}
          style={{ insetL: 0, insetT: 0, display: showGameStage() ? 0 : 1 }}
        >
          <RunningPanel
            title={title()}
            showFps={currentSettings().showFps}
            fps={currentFps()}
            keypadSide={currentSettings().keypadSide}
            pureWings={currentSettings().pureWings}
            pureKeys={pureKeys()}
            pressedMask={wingPressMask()}
            theme={currentSettings().theme}
          />
        </View>
      </Show>

      {/* 游戏库（画廊 / 列表）常驻显隐复用，避免退回主菜单时整树重建与 GC 尖峰 */}
      <View
        class={showLibrary() ? "absolute w-full h-full" : "hidden"}
        style={{ insetL: 0, insetT: 0, display: showLibrary() ? 0 : 1 }}
      >
        <Show
          when={libView() === "gallery"}
          fallback={
            <GridView
              theme={th()}
              games={filteredGames()}
              letters={indexedCatalog().letters}
              cur={cur()}
              top={gridWindowTop()}
              scrubbing={gridScrubbing()}
              letterFilter={letterFilter()}
              showAz={showAz()}
              canStart={canStart()}
              touch={touch}
              onSelect={select}
              onStart={triggerStart}
              onPageStep={stepGridPage}
              onOpenGallery={() => { gridMomentum.stop(); setLibView("gallery"); }}
              onOpenAz={openAzModal}
              onApplyAz={() => applyAz()}
              onCloseAz={() => setShowAz(false)}
              onClearAz={clearAz}
            />
          }
        >
          <GalleryView
            theme={th()}
            games={filteredGames()}
            cur={cur()}
            focusZone={galleryFocus()}
            dockIndex={dockIndex()}
            available={available()}
            problem={problem()}
            letterFilter={letterFilter()}
            showAz={showAz()}
            touch={touch}
            onSelect={id => { setGalleryFocus("cards"); select(id); }}
            onStart={() => { setGalleryFocus("cards"); triggerStart(); }}
            onQuickFlip={delta => { setGalleryFocus("cards"); selectGalleryAt(cur() + delta); }}
            onOpenGrid={() => { setDockIndex(0); openGridView(); }}
            onOpenStore={() => { setDockIndex(2); setMenu({ ...menu(), mode: "store" }); }}
            onOpenMopo={() => { setDockIndex(3); setMenu({ ...menu(), mode: "mopo" }); }}
            onOpenSettings={() => { setDockIndex(4); setMenu({ ...menu(), mode: "settings" }); }}
            onOpenAz={() => { setDockIndex(1); openAzModal(); }}
            onApplyAz={() => applyAz()}
            onCloseAz={() => setShowAz(false)}
            onClearAz={clearAz}
          />
        </Show>
      </View>

      <Show when={!running()}>
        {/* MRP 应用商店 */}
        <Show when={menuMode() === "store"}>
          <StoreView
            games={games()}
            buttons={curButtons()}
            theme={currentSettings().theme}
            onClose={() => {
              refresh(true);
              setMenu({ ...menu(), mode: "list" });
            }}
            onLaunch={gameId => {
              refresh(true);
              select(gameId);
              setMenu({ ...menu(), mode: "list" });
              send({ type: "start", gameId });
            }}
            onRefreshLocal={() => refresh(true)}
          />
        </Show>

        {/* 系统设置 */}
        <Show when={menuMode() === "settings"}>
          <SettingsView
            settings={currentSettings()}
            onSave={s => {
              const prevSort = canonicalGallerySort(currentSettings().gallerySort);
              const nextSort = canonicalGallerySort(s.gallerySort);
              setCurrentSettings(s);
              lastSyncedSettingsVer = readSettingsVersion();
              if (prevSort !== nextSort) {
                const first = filteredGames()[0];
                if (first) select(first.id);
              }
            }}
            onClose={() => {
              syncSettings();
              setMenu({ ...menu(), mode: "list" });
            }}
            onFrame={onFrame}
          />
        </Show>

        {/* 冒泡社区登录器 */}
        <Show when={menuMode() === "mopo"}>
          <MopoView
            theme={currentSettings().theme}
            onClose={() => {
              syncSettings();
              setMenu({ ...menu(), mode: "list" });
            }}
          />
        </Show>

        {/* 浮层弹窗（A-Z 索引 / 暂停菜单 / 退出确认 / 错误提示） */}
        <Show when={menuMode() !== "store" && menuMode() !== "settings" && menuMode() !== "mopo"}>

          {/* A-Z 首字母索引弹窗（底部留 24px 保留底栏） */}
          <Show when={showAz() && library()}>
            <View
              class="absolute items-center justify-center"
              style={{ insetL: 0, insetT: 0, width: 480, height: 248, bgColor: th().overlay }}
              focusable
              onPress={touch(() => setShowAz(false))}
            >
              <View
                class="flex-col gap-[10] shadow-lg"
                style={{
                  width: 352,
                  paddingT: 13,
                  paddingB: 14,
                  paddingL: 14,
                  paddingR: 14,
                  radius: 14,
                  bgColor: th().cardFocusBg,
                  borderWidth: 1,
                  borderColor: th().cardBorder,
                }}
              >
                <View class="flex-row items-center justify-between" style={{ width: 324 }}>
                  <Text class="text-xs" style={{ textColor: th().ink }}>按首字母定位</Text>
                  <View
                    focusable
                    onPress={touch(clearAz)}
                    class="items-center justify-center border"
                    style={{
                      height: 18,
                      paddingL: 8,
                      paddingR: 8,
                      radius: 999,
                      bgColor: th().modalBg,
                      borderColor: th().cardBorder,
                      opacity: letterFilter() ? 1 : 0.45,
                    }}
                  >
                    <Text class="text-xs" style={{ textColor: th().ink2 }}>全部游戏</Text>
                  </View>
                </View>

                <View class="flex-row flex-wrap gap-[5]" style={{ width: 324 }}>
                  <For each={azOptions()}>
                    {k => {
                      const highlighted = createMemo(() => letterFilter() === k.ch || azCursor() === k.i);
                      return (
                        <View
                          focusable={k.ok}
                          onPress={k.ok ? touch(() => applyAz(k.ch)) : undefined}
                          class="items-center justify-center"
                          style={{
                            width: 31,
                            height: 24,
                            radius: 6,
                            opacity: k.ok ? 1 : 0.3,
                            bgColor: highlighted() ? th().accentTileBg : th().wellBg,
                            borderWidth: highlighted() ? 1 : 0,
                            borderColor: highlighted() ? th().accent : "#00000000",
                          }}
                        >
                          <Text class="text-2xs font-bold" style={{ textColor: highlighted() ? th().accent : th().ink2 }}>
                            {k.ch}
                          </Text>
                        </View>
                      );
                    }}
                  </For>
                </View>
              </View>
            </View>
          </Show>

          {/* 暂停居中弹窗（带 V34 4 项快捷开关） */}
          <Show when={paused() && !confirmStop()}>
            <View
              class="absolute inset-0 items-center justify-center"
              style={{ width: 480, height: 272, bgColor: th().overlay }}
              focusable
              onPress={touch(() => { if (canCommand(state(), { type: "resume" })) send({ type: "resume" }); })}
            >
              <View
                focusable
                onPress={() => {}}
                class="flex-col gap-[10] shadow-lg"
                style={{
                  width: 264,
                  paddingT: 14,
                  paddingB: 14,
                  paddingL: 16,
                  paddingR: 16,
                  radius: 14,
                  bgColor: th().cardFocusBg,
                  borderWidth: 1,
                  borderColor: th().cardBorder,
                }}
              >
                <View class="flex-col items-center gap-[3]">
                  <Text class="text-xs" style={{ textColor: th().accent }}>游戏已暂停</Text>
                  <Text class="text-xs" style={{ textColor: th().ink }}>{fitText(title(), 26)}</Text>
                </View>

                <View class="flex-col gap-[8]" style={{ paddingT: 8, paddingB: 8, borderWidth: 0 }}>
                  <View style={{ width: 232, height: 1, bgColor: th().hairline }} />
                  <View class="flex-row items-center justify-between" style={{ width: 232 }}>
                    <Text class="text-xs" style={{ textColor: th().ink }}>纯净黑边</Text>
                    <V34Switch
                      theme={th()}
                      value={Boolean(currentSettings().pureWings)}
                      onToggle={touch(() => saveQuickSettings({ pureWings: !currentSettings().pureWings }))}
                    />
                  </View>
                  <View class="flex-row items-center justify-between" style={{ width: 232 }}>
                    <Text class="text-xs" style={{ textColor: th().ink }}>显示 FPS</Text>
                    <V34Switch
                      theme={th()}
                      value={currentSettings().showFps}
                      onToggle={touch(() => saveQuickSettings({ showFps: !currentSettings().showFps }))}
                    />
                  </View>
                  <View class="flex-row items-center justify-between" style={{ width: 232 }}>
                    <View class="flex-row items-center gap-[3]">
                      <Text class="text-xs" style={{ textColor: th().ink }}>滤镜</Text>
                      <Text class="text-2xs" style={{ textColor: th().ink3 }}>L/R</Text>
                    </View>
                    <View
                      class="flex-row items-center gap-[2]"
                      style={{ radius: 7, paddingT: 2, paddingB: 2, paddingL: 2, paddingR: 2, bgColor: th().wellBg }}
                    >
                      <For each={SCREEN_FILTER_OPTIONS}>
                        {opt => {
                          const active = () => canonicalScreenFilter(currentSettings().filter) === opt.value;
                          return (
                            <View
                              focusable
                              onPress={touch(() => saveQuickSettings({ filter: opt.value }))}
                              class="items-center justify-center"
                              style={{
                                height: 17,
                                paddingL: 5,
                                paddingR: 5,
                                radius: 5,
                                bgColor: active() ? th().accent : "#00000000",
                              }}
                            >
                              <Text class="text-xs" style={{ textColor: active() ? "#ffffff" : th().ink2 }}>
                                {opt.label}
                              </Text>
                            </View>
                          );
                        }}
                      </For>
                    </View>
                  </View>
                  <View class="flex-row items-center justify-between" style={{ width: 232 }}>
                    <Text class="text-xs" style={{ textColor: th().ink }}>侧翼反转</Text>
                    <V34Switch
                      theme={th()}
                      value={currentSettings().keypadSide === "reverse"}
                      onToggle={touch(() => saveQuickSettings({ keypadSide: currentSettings().keypadSide === "reverse" ? "normal" : "reverse" }))}
                    />
                  </View>
                  <View style={{ width: 232, height: 1, bgColor: th().hairline }} />
                </View>

                <View class="flex-row gap-[8]" style={{ width: 232 }}>
                  <View
                    focusable={canCommand(state(), { type: "stop" })}
                    onPress={touch(() => setMenu({ ...menu(), mode: "stop", choice: 0 }))}
                    class="flex-1 items-center justify-center border"
                    style={{
                      height: 26,
                      radius: 999,
                      bgColor: menuChoice() === 1 ? th().accentTileBg : th().btnBg,
                      borderColor: menuChoice() === 1 ? th().accent : th().cardBorder,
                    }}
                  >
                    <Text class="text-xs" style={{ textColor: menuChoice() === 1 ? th().accent : th().ink }}>返回列表</Text>
                  </View>
                  <View
                    focusable={canCommand(state(), { type: "resume" })}
                    onPress={touch(() => send({ type: "resume" }))}
                    class="flex-1 items-center justify-center"
                    style={{ height: 26, radius: 999, bgColor: th().accent }}
                  >
                    <Text class="text-xs" style={{ textColor: "#ffffff" }}>继续游戏</Text>
                  </View>
                </View>
              </View>
            </View>
          </Show>

          {/* 结束游戏二次确认居中弹窗 */}
          <Show when={confirmStop()}>
            <View
              class="absolute inset-0 items-center justify-center"
              style={{ width: 480, height: 272, bgColor: th().overlay }}
              focusable
              onPress={touch(close)}
            >
              <View
                class="flex-col p-4 justify-between shadow-lg"
                style={{ width: 264, height: 124, radius: 14, bgColor: th().cardFocusBg, borderWidth: 1, borderColor: th().cardBorder }}
              >
                <View class="flex-col gap-[4]">
                  <Text class="text-xs" style={{ textColor: th().ink }}>
                    {isMopoForeground() ? "结束当前网游并返回冒泡网游？" : "结束当前游戏并返回列表？"}
                  </Text>
                  <Text class="text-xs" style={{ textColor: th().ink2 }}>未保存的进度可能丢失。不会删除游戏文件。</Text>
                </View>
                <View class="flex-row gap-[8]" style={{ width: 232 }}>
                  <View
                    focusable
                    onPress={touch(close)}
                    class="flex-1 items-center justify-center border"
                    style={{
                      height: 26,
                      radius: 999,
                      bgColor: menuChoice() === 0 ? th().accentTileBg : th().btnBg,
                      borderColor: menuChoice() === 0 ? th().accent : th().cardBorder,
                    }}
                  >
                    <Text class="text-xs" style={{ textColor: menuChoice() === 0 ? th().accent : th().ink }}>取消保留</Text>
                  </View>
                  <View
                    focusable={canCommand(state(), { type: "stop" })}
                    onPress={touch(() => { close(); send({ type: "stop" }); })}
                    class="flex-1 items-center justify-center"
                    style={{ height: 26, radius: 999, bgColor: th().accent }}
                  >
                    <Text class="text-xs" style={{ textColor: "#ffffff" }}>确认结束</Text>
                  </View>
                </View>
              </View>
            </View>
          </Show>

          {/* 启动游戏居中加载弹窗 */}
          <Show when={loadingGame()}>
            <View class="absolute inset-0 items-center justify-center" style={{ width: 480, height: 272, bgColor: th().overlay }}>
              <View
                class="flex-col p-4 justify-between shadow-lg"
                style={{ width: 264, height: 118, radius: 14, bgColor: th().cardFocusBg, borderWidth: 1, borderColor: th().cardBorder }}
              >
                <View class="flex-col gap-[4]">
                  <Text class="text-xs" style={{ textColor: th().accent }}>正在启动游戏</Text>
                  <Text class="text-xs" style={{ textColor: th().ink }}>{fitText(title(), 26)}</Text>
                  <Text class="text-xs" style={{ textColor: th().ink2 }}>正在解析 MRP 资源包并装载字库...</Text>
                </View>
                <View class="flex-row items-center justify-between" style={{ width: 232 }}>
                  <Text class="text-2xs" style={{ textColor: th().ink3 }}>Mrpemu</Text>
                  <Text class="text-xs" style={{ textColor: th().ok }}>加载中...</Text>
                </View>
              </View>
            </View>
          </Show>
        </Show>
      </Show>
    </Screen>
  );
}

interface GalleryViewProps {
  theme: ThemeColors;
  games: readonly Game[];
  cur: number;
  focusZone: "cards" | "dock";
  dockIndex: number;
  available: boolean;
  problem: string | null;
  letterFilter: string | null;
  showAz: boolean;
  touch: (action: () => void) => () => void;
  onSelect: (id: string) => void;
  onStart: () => void;
  onQuickFlip: (delta: number) => void;
  onOpenGrid: () => void;
  onOpenStore: () => void;
  onOpenMopo: () => void;
  onOpenSettings: () => void;
  onOpenAz: () => void;
  onApplyAz: () => void;
  onCloseAz: () => void;
  onClearAz: () => void;
}

function GalleryView(props: GalleryViewProps) {
  const hero = createMemo(() => props.games[props.cur]);
  const hasHero = createMemo(() => props.games.length > 0 && hero() !== undefined);
  const heroTitleLines = createMemo(() => {
    const h = hero();
    return h ? wrapText(h.title, 15).slice(0, 2) : [];
  });
  const heroDescLines = createMemo(() => {
    const h = hero();
    return h ? wrapText(h.metadata?.description || "本地 MRP 应用，点击卡片启动运行", 18).slice(0, 2) : [];
  });
  const heroVendor = createMemo(() => fitText(hero()?.metadata?.vendor || "MRP", 10));
  const heroSize = createMemo(() => {
    const sz = hero()?.metadata?.fileSize;
    return sz ? formatFileSize(sz) : "";
  });

  const dotCount = createMemo(() => Math.min(7, props.games.length));
  const dotIndices = createMemo(() => Array.from({ length: dotCount() }, (_, i) => i));
  const activeDot = createMemo(() => {
    const len = props.games.length;
    return len <= 1 ? 0 : Math.floor((props.cur / (len - 1)) * Math.max(0, dotCount() - 1));
  });

  const cardsFocused = () => props.focusZone === "cards";
  const dockFocused = () => props.focusZone === "dock";
  const isDockSlotFocused = (idx: number) => dockFocused() && props.dockIndex === idx;

  const footerLeft = createMemo<readonly FooterItem[]>(() =>
    props.showAz
      ? [{ icon: "direction", label: "选择" }, { icon: "cross", label: "定位", onPress: props.touch(props.onApplyAz) }]
      : dockFocused()
        ? [
            { icon: "direction", label: "选择" },
            {
              icon: "cross",
              label: "进入",
              onPress: props.touch(() => {
                if (props.dockIndex === 0) props.onOpenGrid();
                else if (props.dockIndex === 1) props.onOpenAz();
                else if (props.dockIndex === 2) props.onOpenStore();
                else if (props.dockIndex === 3) props.onOpenMopo();
                else props.onOpenSettings();
              }),
            },
          ]
        : [
            { icon: "direction", label: "拨动" },
            { icon: "cross", label: "启动", onPress: props.touch(props.onStart) },
            { icon: "shoulder", label: "快翻", onPress: props.touch(() => props.onQuickFlip(5)) },
          ]
  );
  const footerRight = createMemo<readonly FooterItem[]>(() =>
    props.showAz
      ? [{ icon: "square", label: "关闭", onPress: props.touch(props.onCloseAz) }]
      : [
          { icon: "triangle", label: "游戏库", onPress: props.touch(props.onOpenGrid) },
          { icon: "square", label: "索引", onPress: props.touch(props.onOpenAz) },
        ]
  );

  return (
    <V34Canvas theme={props.theme}>
      {/* 顶栏 */}
      <View class="absolute flex-row items-center justify-between" style={{ insetL: 16, insetT: 0, width: 448, height: 32 }}>
        <Text class="text-xs font-bold" style={{ textColor: props.theme.ink }}>Mrpemu</Text>
        <View class="flex-row items-center gap-[8]">
          <Show when={props.letterFilter}>
            <IndexClearPill theme={props.theme} onPress={props.touch(props.onClearAz)} />
          </Show>
          <Text class="text-2xs" style={{ textColor: props.theme.ink2 }}>
            {props.games.length ? `${pad2(props.cur + 1)} / ${props.games.length}` : "0 / 0"}
          </Text>
        </View>
      </View>

      <Show when={props.problem}>
        {msg => (
          <View class="absolute items-center justify-center" style={{ insetL: 16, insetT: 26, width: 448, height: 16 }}>
            <Text class="text-xs" style={{ textColor: props.theme.accent }}>{fitText(msg(), 48)}</Text>
          </View>
        )}
      </Show>

      {/* 画廊 9 卡景深叠层舞台 */}
      <View class="absolute overflow-hidden" style={{ insetL: 0, insetT: 44, width: 480, height: 136 }}>
        <Show
          when={hasHero()}
          fallback={
            <View class="flex-1 items-center justify-center gap-[4]">
              <Text class="text-xs" style={{ textColor: props.theme.ink }}>{props.available ? "暂无游戏" : "等待连接"}</Text>
              <Text class="text-xs" style={{ textColor: props.theme.ink3 }}>{props.available ? "将 .mrp 放入 mythroad 后重启，或打开商店下载" : "请检查模拟器运行环境"}</Text>
            </View>
          }
        >
          <For each={GALLERY_SLOTS}>
            {sl => {
              const targetIdx = createMemo(() => gallerySlotIndex(props.cur, sl.off, props.games.length));
              const item = createMemo(() => {
                const idx = targetIdx();
                return idx !== null ? props.games[idx] : undefined;
              });
              const abs = Math.abs(sl.off);
              const isFar = abs === 4;
              const isRight = sl.off > 0;
              const padV = abs === 1 ? 7 : abs === 2 ? 6 : 5;
              const padInner = abs === 1 ? 36 : abs === 2 ? 40 : 32;
              const padOuter = abs === 1 ? 8 : abs === 2 ? 7 : 6;
              const textW = Math.max(16, sl.w - padInner - padOuter);
              const titleUnits = abs === 1 ? 8 : abs === 2 ? 4 : 3;
              const maxLines = 2;
              const titleLines = createMemo(() => {
                if (isFar) return [];
                const g = item();
                return g ? wrapText(g.title, titleUnits).slice(0, maxLines) : [];
              });
              return (
                <Show when={item()}>
                  {g => (
                    <View
                      focusable={!isFar}
                      onPress={isFar ? undefined : props.touch(() => props.onSelect(g().id))}
                      class={abs === 1 ? "absolute flex-col justify-between shadow-md" : "absolute flex-col justify-between"}
                      style={{
                        insetL: sl.left,
                        insetT: sl.top,
                        width: sl.w,
                        height: sl.h,
                        radius: 10,
                        opacity: sl.op,
                        bgColor: props.theme[sl.bgKey],
                        borderWidth: 1,
                        borderColor: props.theme.cardBorder,
                        paddingT: padV,
                        paddingB: padV,
                        paddingL: isRight ? padInner : padOuter,
                        paddingR: isRight ? padOuter : padInner,
                      }}
                    >
                      <Show when={!isFar}>
                        <View class={isRight ? "flex-row justify-end" : "flex-row justify-start"} style={{ width: textW }}>
                          <Text class="text-2xs" style={{ textColor: props.theme.ink3 }}>{pad2((targetIdx() ?? 0) + 1)}</Text>
                        </View>
                        <View
                          class={isRight ? "flex-col items-end overflow-hidden" : "flex-col items-start overflow-hidden"}
                          style={{ width: textW }}
                        >
                          <Index each={titleLines()}>
                            {line => (
                              <Text class="text-xs" style={{ textColor: abs === 1 ? props.theme.ink2 : props.theme.ink3 }}>{line()}</Text>
                            )}
                          </Index>
                        </View>
                        <View style={{ height: 1 }} />
                      </Show>
                    </View>
                  )}
                </Show>
              );
            }}
          </For>

          {/* 中心选中卡片高亮外光晕 + 主卡片 */}
          <Show when={cardsFocused()}>
            <View
              class="absolute"
              style={{ insetL: 169, insetT: 12, width: 142, height: 102, radius: 14, bgColor: props.theme.accentGlow }}
            />
          </Show>
          <View
            focusable
            onPress={props.touch(props.onStart)}
            class="absolute flex-col justify-between shadow-lg"
            style={{
              insetL: 171,
              insetT: 14,
              width: 138,
              height: 98,
              radius: 12,
              paddingT: 8,
              paddingB: 7,
              paddingL: 10,
              paddingR: 10,
              bgColor: props.theme.cardFocusBg,
              borderWidth: cardsFocused() ? 2 : 1,
              borderColor: cardsFocused() ? props.theme.accent : props.theme.cardBorder,
            }}
          >
            <View class="flex-row items-start justify-between gap-[6]" style={{ width: 118 }}>
              <Text class="text-2xs font-bold" style={{ textColor: props.theme.accent }}>{pad2(props.cur + 1)}</Text>
              <View class="flex-1 flex-col items-end overflow-hidden" style={{ height: 28 }}>
                <Index each={heroTitleLines()}>
                  {line => <Text class="text-xs" style={{ textColor: props.theme.ink }}>{line()}</Text>}
                </Index>
              </View>
            </View>
            <View class="flex-1 flex-col items-center justify-center overflow-hidden" style={{ width: 118 }}>
              <Index each={heroDescLines()}>
                {line => <Text class="text-xs" style={{ textColor: props.theme.ink2 }}>{line()}</Text>}
              </Index>
            </View>
            <View class="flex-col" style={{ width: 118 }}>
              <View style={{ width: 118, height: 1, bgColor: props.theme.hairline }} />
              <View class="flex-row items-center justify-between" style={{ width: 118, paddingT: 3 }}>
                <Text class="text-xs" style={{ textColor: props.theme.ink3 }}>{heroVendor()}</Text>
                <Text class="text-2xs" style={{ textColor: props.theme.ink2 }}>{heroSize()}</Text>
              </View>
            </View>
          </View>
        </Show>
      </View>

      {/* 画廊进度微点 */}
      <View class="absolute flex-row items-center justify-center gap-[4]" style={{ insetL: 0, insetT: 175, width: 480, height: 10 }}>
        <For each={dotIndices()}>
          {i => {
            const active = createMemo(() => i === activeDot());
            return (
              <View
                style={{
                  width: active() ? 12 : 4,
                  height: 4,
                  radius: 999,
                  bgColor: active() ? props.theme.accent : props.theme.hairline,
                }}
              />
            );
          }}
        </For>
      </View>

      {/* 底部圆形 Dock */}
      <Show when={!props.showAz}>
        <View class="absolute flex-row items-center justify-center gap-[10]" style={{ insetL: 0, insetT: 188, width: 480, height: 50 }}>
          <View
            focusable
            onPress={props.touch(props.onOpenGrid)}
            class="flex-col items-center justify-center gap-[3]"
            style={{ width: 62, height: 48 }}
          >
            <View
              class="items-center justify-center shadow"
              style={{
                width: 28,
                height: 28,
                radius: 999,
                bgColor: props.theme.btnBg,
                borderWidth: 1,
                borderColor: isDockSlotFocused(0) ? props.theme.accent : props.theme.cardBorder,
              }}
            >
              <UiIcon kind="dock-grid" theme={props.theme.id} box={14} />
            </View>
            <Text class="text-xs" style={{ textColor: isDockSlotFocused(0) ? props.theme.accent : props.theme.ink3 }}>游戏库</Text>
          </View>

          <View
            focusable
            onPress={props.touch(props.onOpenAz)}
            class="flex-col items-center justify-center gap-[3]"
            style={{ width: 62, height: 48 }}
          >
            <View
              class="items-center justify-center shadow"
              style={{
                width: 28,
                height: 28,
                radius: 999,
                bgColor: props.letterFilter ? props.theme.accent : props.theme.btnBg,
                borderWidth: 1,
                borderColor: props.letterFilter || isDockSlotFocused(1) ? props.theme.accent : props.theme.cardBorder,
              }}
            >
              <Text
                class="text-2xs font-bold"
                style={{
                  textColor: props.letterFilter
                    ? "#ffffff"
                    : isDockSlotFocused(1)
                      ? props.theme.accent
                      : props.theme.ink2,
                }}
              >
                A-Z
              </Text>
            </View>
            <Text class="text-xs" style={{ textColor: props.letterFilter || isDockSlotFocused(1) ? props.theme.accent : props.theme.ink3 }}>索引</Text>
          </View>

          <View
            focusable
            onPress={props.touch(props.onOpenStore)}
            class="flex-col items-center justify-center gap-[3]"
            style={{ width: 62, height: 48 }}
          >
            <View
              class="items-center justify-center shadow"
              style={{
                width: 28,
                height: 28,
                radius: 999,
                bgColor: props.theme.btnBg,
                borderWidth: 1,
                borderColor: isDockSlotFocused(2) ? props.theme.accent : props.theme.cardBorder,
              }}
            >
              <UiIcon kind="dock-store" theme={props.theme.id} box={14} />
            </View>
            <Text class="text-xs" style={{ textColor: isDockSlotFocused(2) ? props.theme.accent : props.theme.ink3 }}>商店</Text>
          </View>

          <View
            focusable
            onPress={props.touch(props.onOpenMopo)}
            class="flex-col items-center justify-center gap-[3]"
            style={{ width: 62, height: 48 }}
          >
            <View
              class="items-center justify-center shadow"
              style={{
                width: 28,
                height: 28,
                radius: 999,
                bgColor: props.theme.btnBg,
                borderWidth: 1,
                borderColor: isDockSlotFocused(3) ? props.theme.accent : props.theme.cardBorder,
              }}
            >
              <Text
                class="text-2xs font-bold"
                style={{
                  textColor: isDockSlotFocused(3) ? props.theme.accent : props.theme.ink2,
                }}
              >
                MP
              </Text>
            </View>
            <Text class="text-xs" style={{ textColor: isDockSlotFocused(3) ? props.theme.accent : props.theme.ink3 }}>冒泡网游</Text>
          </View>

          <View
            focusable
            onPress={props.touch(props.onOpenSettings)}
            class="flex-col items-center justify-center gap-[3]"
            style={{ width: 62, height: 48 }}
          >
            <View
              class="items-center justify-center shadow"
              style={{
                width: 28,
                height: 28,
                radius: 999,
                bgColor: props.theme.btnBg,
                borderWidth: 1,
                borderColor: isDockSlotFocused(4) ? props.theme.accent : props.theme.cardBorder,
              }}
            >
              <UiIcon kind="dock-gear" theme={props.theme.id} box={14} />
            </View>
            <Text class="text-xs" style={{ textColor: isDockSlotFocused(4) ? props.theme.accent : props.theme.ink3 }}>设置</Text>
          </View>
        </View>
      </Show>

      <V34Footer theme={props.theme} left={footerLeft()} right={footerRight()} />
    </V34Canvas>
  );
}

interface GridViewProps {
  theme: ThemeColors;
  games: readonly Game[];
  letters: ReadonlyMap<string, string>;
  cur: number;
  top: number;
  scrubbing: boolean;
  letterFilter: string | null;
  showAz: boolean;
  canStart: boolean;
  touch: (action: () => void) => () => void;
  onSelect: (id: string) => void;
  onStart: () => void;
  onPageStep: (delta: number) => void;
  onOpenGallery: () => void;
  onOpenAz: () => void;
  onApplyAz: () => void;
  onCloseAz: () => void;
  onClearAz: () => void;
}

function GridView(props: GridViewProps) {
  const page = createMemo(() => Math.floor(props.cur / GRID_PAGE_SIZE));
  const totalPages = createMemo(() => Math.max(1, Math.ceil(props.games.length / GRID_PAGE_SIZE)));
  const pageStart = createMemo(() => props.top);
  const pageItems = createMemo(() => {
    const startIdx = pageStart();
    return props.games.slice(startIdx, startIdx + GRID_PAGE_SIZE);
  });
  const numWidth = createMemo(() => (props.games.length >= 100 ? 24 : 16));
  const curGame = createMemo(() => props.games[props.cur]);
  const hasCurGame = createMemo(() => curGame() !== undefined);
  const curLetter = createMemo(() => {
    const g = curGame();
    return g ? (props.letters.get(g.id) ?? "#") : "#";
  });
  const detailTitleLines = createMemo(() => {
    const g = curGame();
    return g ? wrapText(g.title, 22).slice(0, 2) : [];
  });
  const detailDescLines = createMemo(() => {
    const g = curGame();
    return g ? wrapText(g.metadata?.description || "本地安装的 MRP 应用程序，点击启动运行。", 22).slice(0, 3) : [];
  });

  const footerLeft = createMemo<readonly FooterItem[]>(() =>
    props.showAz
      ? [{ icon: "direction", label: "选择" }, { icon: "cross", label: "定位", onPress: props.touch(props.onApplyAz) }]
      : [{ icon: "direction", label: "选择" }, { icon: "cross", label: "启动", onPress: props.touch(props.onStart) }]
  );
  const footerRight = createMemo<readonly FooterItem[]>(() =>
    props.showAz
      ? [{ icon: "square", label: "关闭", onPress: props.touch(props.onCloseAz) }]
      : [
          { icon: "shoulder", label: "整页", onPress: props.touch(() => props.onPageStep(GRID_PAGE_SIZE)) },
          { icon: "square", label: "索引", onPress: props.touch(props.onOpenAz) },
          { icon: "circle", label: "画廊", onPress: props.touch(props.onOpenGallery) },
        ]
  );

  return (
    <V34Canvas theme={props.theme}>
      <V34SubHeader
        theme={props.theme}
        backLabel="画廊"
        onBack={props.touch(props.onOpenGallery)}
        title="游戏库"
        sideWidth={152}
        right={
          <View class="flex-row items-center gap-[6]">
            <Show when={props.letterFilter}>
              <IndexClearPill theme={props.theme} onPress={props.touch(props.onClearAz)} />
            </Show>
            <Text class="text-xs" style={{ textColor: props.theme.ink3 }}>{`${props.games.length} 款游戏`}</Text>
          </View>
        }
      />

      {/* V34 游戏库双栏：左 8 行列表 + 右侧滚动条 + 右 176px 详情 */}
      <View class="absolute flex-row gap-[8]" style={{ insetL: 16, insetT: 38, width: 448, height: 192 }}>
        <View
          class="relative flex-1 flex-col shadow-md"
          style={{
            height: 192,
            paddingT: 5,
            paddingB: 5,
            paddingL: 6,
            paddingR: 14,
            radius: 11,
            bgColor: props.theme.cardBg,
            borderWidth: 1,
            borderColor: props.theme.cardBorder,
          }}
        >
          <Show
            when={pageItems().length > 0}
            fallback={
              <View class="flex-1 items-center justify-center">
                <Text class="text-xs" style={{ textColor: props.theme.ink3 }}>暂无匹配游戏</Text>
              </View>
            }
          >
            <Index each={pageItems()}>
              {(g, j) => {
                const realIdx = createMemo(() => pageStart() + j);
                const focused = createMemo(() => realIdx() === props.cur);
                const prevFocused = createMemo(() => realIdx() - 1 === props.cur);
                const showHairline = createMemo(() => j > 0 && !focused() && !prevFocused());
                return (
                  <View
                    focusable
                    onPress={props.touch(() => {
                      if (focused()) {
                        props.onStart();
                      } else {
                        props.onSelect(g().id);
                      }
                    })}
                    class="relative flex-row items-center gap-[6]"
                    style={{
                      width: 242,
                      height: 22,
                      paddingL: 12,
                      paddingR: 6,
                      radius: 5,
                      bgColor: focused() ? props.theme.accentSoft : "#00000000",
                    }}
                  >
                    {j > 0 && (
                      <View
                        class="absolute"
                        style={{
                          insetL: 8,
                          insetT: 0,
                          width: 226,
                          height: 1,
                          bgColor: showHairline() ? props.theme.hairline : "#00000000",
                        }}
                      />
                    )}
                    <View
                      class="absolute"
                      style={{
                        insetL: 4,
                        insetT: 9,
                        width: 4,
                        height: 4,
                        radius: 999,
                        bgColor: focused() ? props.theme.accent : "#00000000",
                      }}
                    />
                    <Text class="text-2xs" style={{ width: numWidth(), textColor: focused() ? props.theme.accent : props.theme.ink3 }}>
                      {pad2(realIdx() + 1)}
                    </Text>
                    <View class="flex-1 overflow-hidden">
                      <Text class="text-xs" style={{ textColor: focused() ? props.theme.accent : props.theme.ink }}>
                        {fitText(g().title, 19)}
                      </Text>
                    </View>
                    <Text class="text-2xs" style={{ textColor: props.theme.ink3 }}>
                      {g().metadata?.fileSize ? formatFileSize(g().metadata!.fileSize) : ""}
                    </Text>
                  </View>
                );
              }}
            </Index>
          </Show>
          <ListScrollbar
            theme={props.theme}
            total={props.games.length}
            top={props.top}
            active={props.scrubbing}
          />
        </View>

        <View
          class="flex-col justify-between shadow-md"
          style={{
            width: 176,
            height: 192,
            paddingT: 11,
            paddingB: 10,
            paddingL: 12,
            paddingR: 12,
            radius: 11,
            bgColor: props.theme.cardBg,
            borderWidth: 1,
            borderColor: props.theme.cardBorder,
          }}
        >
          <Show when={hasCurGame()} fallback={<Text class="text-xs" style={{ textColor: props.theme.ink3 }}>未选择游戏</Text>}>
            <View class="flex-1 flex-col justify-between" style={{ width: 152 }}>
              <View class="flex-col">
                <Text class="text-xs" style={{ textColor: props.theme.ink3 }}>
                  {`第 ${pad2(props.cur + 1)} 款 · ${fitText(curGame()?.metadata?.vendor || "MRP", 10)}`}
                </Text>
                <View class="flex-col overflow-hidden" style={{ marginT: 6, height: 32 }}>
                  <Index each={detailTitleLines()}>
                    {line => <Text class="text-xs" style={{ textColor: props.theme.ink }}>{line()}</Text>}
                  </Index>
                </View>
                <Text class="text-xs" style={{ marginT: 4, textColor: props.theme.ink2 }}>
                  {`${(() => { const sz = curGame()?.metadata?.fileSize; return sz ? formatFileSize(sz) : "未知大小"; })()} · 字母 ${curLetter()}`}
                </Text>
                <View style={{ marginT: 8, width: 152, height: 1, bgColor: props.theme.hairline }} />
                <View class="flex-col overflow-hidden" style={{ marginT: 6, height: 48 }}>
                  <Index each={detailDescLines()}>
                    {line => <Text class="text-xs" style={{ textColor: props.theme.ink2 }}>{line()}</Text>}
                  </Index>
                </View>
              </View>
              <View
                focusable={props.canStart}
                onPress={props.touch(props.onStart)}
                class="items-center justify-center"
                style={{ width: 152, height: 24, radius: 999, bgColor: props.theme.accent }}
              >
                <Text class="text-xs" style={{ textColor: "#ffffff" }}>启动</Text>
              </View>
            </View>
          </Show>
        </View>
      </View>

      <View class="absolute flex-row items-center justify-between" style={{ insetL: 16, insetT: 233, width: 448, height: 13 }}>
        <Text class="text-xs" style={{ textColor: props.theme.ink3 }}>
          {props.letterFilter ? `字母筛选：${props.letterFilter} · 共 ${props.games.length} 款` : `全部游戏 · ${props.games.length} 款`}
        </Text>
        <View class="flex-row items-center gap-[6]">
          <View focusable onPress={props.touch(() => props.onPageStep(-GRID_PAGE_SIZE))} class="items-center justify-center" style={{ width: 14, height: 13 }}>
            <UiIcon kind="ico-left" theme={props.theme.id} box={10} />
          </View>
          <Text class="text-xs" style={{ textColor: props.theme.ink3 }}>{`第 ${page() + 1} / ${totalPages()} 页`}</Text>
          <View focusable onPress={props.touch(() => props.onPageStep(GRID_PAGE_SIZE))} class="items-center justify-center" style={{ width: 14, height: 13 }}>
            <UiIcon kind="ico-right" theme={props.theme.id} box={10} />
          </View>
        </View>
      </View>

      <V34Footer theme={props.theme} left={footerLeft()} right={footerRight()} />
    </V34Canvas>
  );
}
