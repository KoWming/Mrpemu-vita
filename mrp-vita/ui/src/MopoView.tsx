import { createMemo, createSignal, Index, Show } from "solid-js";
import { Text, View } from "@pocketjs/framework/components";
import { createGesture } from "@pocketjs/framework/gesture";
import { onFrame } from "@pocketjs/framework/lifecycle";
import type { MopoAccountConfig, MopoGameEntry, MopoStatusSnapshot } from "./contract.ts";
import { createMenuRepeater, MENU_BUTTON } from "./menu-input.ts";
import { fitText } from "./presentation.ts";
import {
  calcScrollThumb,
  clampListWindow,
  createListMomentum,
  LIST_SWIPE_STEP_PX,
  scrubListToY,
  scrollSwipeSteps,
  shiftListWindow,
} from "./list-scroll.ts";
import {
  MOPO_DEFAULT_RESOLUTION,
  MOPO_GAMES_SCRUB_RECT,
  MOPO_GAMES_SWIPE_RECT,
  MOPO_GAMES_TRACK_HEIGHT,
  MOPO_GAMES_TRACK_TOP_Y,
  MOPO_LEFT_ROW_COUNT,
  MOPO_VISIBLE_GAMES,
  mopoFitRowLabels,
  mopoFormatResLabel,
  mopoGameHint,
  mopoGameTag,
  mopoNeedsDownload,
  mopoPhaseBadge,
  mopoStatusLine,
} from "./mopo-ui.ts";
import { T9KeyboardModal, type T9KeyboardHandle } from "./T9KeyboardModal.tsx";
import type { T9InputMode } from "./t9-keyboard.ts";
import { ListScrollbar, V34Canvas, V34Footer, V34SubHeader, V34Switch, type FooterItem } from "./UiChrome.tsx";
import { getTheme } from "./theme.ts";

export interface MopoViewProps {
  theme?: string;
  onClose: () => void;
}

type EditField = "account" | "password" | "esbServer";
type Pane = "account" | "games";

const DEFAULT_CONFIG: MopoAccountConfig = {
  account: "",
  password: "",
  rememberPassword: false,
  esbServer: "",
  resolution: MOPO_DEFAULT_RESOLUTION,
  lastSkyId: 0,
  lastNickName: "",
};

const EMPTY_STATUS: MopoStatusSnapshot = {
  phase: "idle",
  mainExtReady: false,
  esbState: 0,
  esbConnected: false,
  account: "",
  skyId: 0,
  nickName: "",
  esbServer: "",
  hasGwyaz: false,
  activeGame: null,
  error: null,
  games: [],
  download: null,
};

function readConfig(): MopoAccountConfig {
  if (globalThis.mrp?.mopoGetConfig) {
    try {
      const c = globalThis.mrp.mopoGetConfig();
      if (c && typeof c === "object") return { ...DEFAULT_CONFIG, ...c };
    } catch {}
  }
  return { ...DEFAULT_CONFIG };
}

function readStatus(): MopoStatusSnapshot {
  if (globalThis.mrp?.mopoGetStatus) {
    try {
      const s = globalThis.mrp.mopoGetStatus();
      if (s && typeof s === "object") return s;
    } catch {}
  }
  return { ...EMPTY_STATUS };
}

function maskPassword(pwd: string): string {
  if (!pwd) return "";
  return "*".repeat(Math.min(pwd.length, 16));
}

export function MopoView(props: MopoViewProps) {
  const th = () => getTheme(props.theme);
  const initialCfg = readConfig();
  const [account, setAccount] = createSignal<string>(initialCfg.account);
  const [password, setPassword] = createSignal<string>(initialCfg.password);
  const [rememberPassword, setRememberPassword] = createSignal<boolean>(initialCfg.rememberPassword);
  const [esbServer, setEsbServer] = createSignal<string>(initialCfg.esbServer);
  const [resolution, setResolution] = createSignal<string>(
    initialCfg.resolution === "320x480" ? "320x480" : MOPO_DEFAULT_RESOLUTION,
  );
  const [status, setStatus] = createSignal<MopoStatusSnapshot>(readStatus());
  const [localMsg, setLocalMsg] = createSignal<string>("");

  const [pane, setPane] = createSignal<Pane>("account");
  const [acctRow, setAcctRow] = createSignal<number>(0);
  const [gameIdx, setGameIdx] = createSignal<number>(0);
  const [gameTop, setGameTop] = createSignal<number>(0);
  const [scrubbing, setScrubbing] = createSignal<boolean>(false);

  // Built-in T9 9-key keyboard modal (never invokes native Vita SceImeDialog)
  const [kbField, setKbField] = createSignal<EditField | null>(null);
  let t9Handle: T9KeyboardHandle | null = null;

  const games = createMemo<MopoGameEntry[]>(() => status().games ?? []);
  const clampedTop = createMemo(() => clampListWindow(gameIdx(), gameTop(), games().length, MOPO_VISIBLE_GAMES));
  const visibleGames = createMemo(() => games().slice(clampedTop(), clampedTop() + MOPO_VISIBLE_GAMES));
  const selectedGame = createMemo<MopoGameEntry | undefined>(() => games()[gameIdx()]);
  const readyCount = createMemo(() => games().filter(g => g.ready).length);

  const isBusy = createMemo(() => {
    const p = status().phase;
    return p === "bootingMainExt" || p === "connectingEsb" || p === "loggingIn" || p === "launchingGame";
  });
  const isDownloading = createMemo(() => Boolean(status().download?.active));
  const isLoggedIn = createMemo(() => status().phase === "loggedIn");
  const badge = createMemo(() => mopoPhaseBadge(status(), account()));

  function buildConfig(): MopoAccountConfig {
    const st = status();
    return {
      account: account().trim(),
      password: password(),
      rememberPassword: rememberPassword(),
      esbServer: esbServer().trim(),
      resolution: resolution(),
      lastSkyId: st.skyId || initialCfg.lastSkyId,
      lastNickName: st.nickName || initialCfg.lastNickName,
    };
  }

  function persistConfig(silent = false): boolean {
    if (!globalThis.mrp?.mopoSaveConfig) return true;
    try {
      globalThis.mrp.mopoSaveConfig(buildConfig());
      return true;
    } catch (e: unknown) {
      if (!silent) setLocalMsg(String(e));
      return false;
    }
  }

  function applyFieldValue(field: EditField, value: string) {
    if (field === "account") setAccount(value.trim());
    else if (field === "password") setPassword(value);
    else setEsbServer(value.trim());
    setLocalMsg("");
    persistConfig(false);
  }

  function fieldMeta(field: EditField): {
    title: string;
    initial: string;
    maxLen: number;
    isPwd: boolean;
    allowPinyin: boolean;
    defaultMode: T9InputMode;
  } {
    if (field === "account") {
      return {
        title: "输入冒泡账号",
        initial: account(),
        maxLen: 32,
        isPwd: false,
        allowPinyin: true,
        defaultMode: "pinyin",
      };
    }
    if (field === "password") {
      return {
        title: "输入登录密码",
        initial: password(),
        maxLen: 32,
        isPwd: true,
        allowPinyin: false,
        defaultMode: "lower",
      };
    }
    return {
      title: "ESB服务器 (IP:端口,留空默认)",
      initial: esbServer(),
      maxLen: 48,
      isPwd: false,
      allowPinyin: false,
      defaultMode: "numeric",
    };
  }

  function openFieldEditor(field: EditField) {
    t9Handle = null;
    setKbField(field);
  }

  function doLoginOrLogout() {
    if (isLoggedIn() || isBusy()) {
      if (globalThis.mrp?.mopoLogout) {
        try {
          setStatus(globalThis.mrp.mopoLogout());
          setLocalMsg("已退出冒泡账号");
        } catch (e: unknown) {
          setLocalMsg(String(e));
        }
      }
      return;
    }
    if (!persistConfig(false)) return;
    if (!globalThis.mrp?.mopoLogin) {
      setLocalMsg("当前环境不支持冒泡登录");
      return;
    }
    try {
      const next = globalThis.mrp.mopoLogin({
        account: account().trim(),
        password: password(),
        esbServer: esbServer().trim(),
        resolution: resolution(),
      });
      setStatus(next);
      setLocalMsg("正在启动 gwyaz.mrp 并鉴权...");
    } catch (e: unknown) {
      setLocalMsg(String(e));
    }
  }

  function doDownloadGame(game?: MopoGameEntry, force = false) {
    const target = game ?? selectedGame();
    if (!target) return;
    if (isDownloading()) {
      setLocalMsg("已有冒泡网游正在下载，请稍候");
      return;
    }
    if (!globalThis.mrp?.mopoDownloadGame) {
      setLocalMsg("当前环境不支持冒泡网游在线下载");
      return;
    }
    persistConfig(true);
    try {
      const next = globalThis.mrp.mopoDownloadGame({
        mrpName: target.mrpName,
        resolution: resolution(),
        force,
      });
      setStatus(next);
      setLocalMsg(
        next.download?.message ||
          `正在下载 ${target.title} (${mopoFormatResLabel(resolution())})...`,
      );
    } catch (e: unknown) {
      setLocalMsg(String(e));
    }
  }

  function doGamePrimaryAction(game?: MopoGameEntry) {
    const target = game ?? selectedGame();
    if (!target) return;
    if (isDownloading()) {
      setLocalMsg("正在下载网游包，请稍候...");
      return;
    }
    if (mopoNeedsDownload(target)) {
      doDownloadGame(target, false);
    } else {
      doLaunchGame(target);
    }
  }

  function doLaunchGame(game?: MopoGameEntry) {
    const target = game ?? selectedGame();
    if (!target) return;
    if (!globalThis.mrp?.mopoLaunchGame) {
      setLocalMsg("当前环境不支持冒泡网游启动");
      return;
    }
    if (!status().hasGwyaz) {
      setLocalMsg("请先将 gwyaz.mrp 放入 mythroad/gwy/ 目录");
      return;
    }
    if (!target.hasMainMrp) {
      doDownloadGame(target, false);
      return;
    }
    if (!persistConfig(false)) return;
    try {
      const next = globalThis.mrp.mopoLaunchGame({
        mrpName: target.mrpName,
        account: account().trim() || undefined,
        password: password() || undefined,
        esbServer: esbServer().trim() || undefined,
        resolution: resolution(),
      });
      setStatus(next);
      setLocalMsg(isLoggedIn() ? `正在启动 ${target.title}...` : `登录并自动启动 ${target.title}...`);
    } catch (e: unknown) {
      setLocalMsg(String(e));
    }
  }

  function activateLeftRow(row: number) {
    if (row === 0) openFieldEditor("account");
    else if (row === 1) openFieldEditor("password");
    else if (row === 2) {
      setRememberPassword(v => !v);
      persistConfig(true);
    } else if (row === 3) openFieldEditor("esbServer");
    else if (row === 4) {
      setResolution(r => (r === "240x320" ? "320x480" : "240x320"));
      persistConfig(true);
    } else if (row === 5) doLoginOrLogout();
  }

  const statusLine = createMemo(() => mopoStatusLine(status(), localMsg()));

  const gameHint = createMemo(() => mopoGameHint(selectedGame(), status(), resolution()));

  const gameMomentum = createListMomentum();

  function scrollGamesBy(delta: number) {
    const len = games().length;
    if (len <= 0 || delta === 0) return;
    setPane("games");
    const { top, index } = shiftListWindow(clampedTop(), gameIdx(), delta, len, MOPO_VISIBLE_GAMES);
    setGameTop(top);
    setGameIdx(index);
  }

  function scrubGamesY(y: number) {
    const len = games().length;
    if (len <= 0) return;
    setPane("games");
    const thumbH = calcScrollThumb(MOPO_GAMES_TRACK_HEIGHT, len, MOPO_VISIBLE_GAMES);
    const { top, index } = scrubListToY(
      y,
      MOPO_GAMES_TRACK_TOP_Y,
      MOPO_GAMES_TRACK_HEIGHT,
      thumbH,
      len,
      MOPO_VISIBLE_GAMES,
    );
    setGameTop(top);
    setGameIdx(index);
  }

  const canTouchScrollGames = () =>
    kbField() === null && games().length > MOPO_VISIBLE_GAMES;

  let dragRemainder = 0;
  // Natural touch swipe on the right MopO game list: swipe UP -> scroll DOWN, swipe DOWN -> scroll UP
  createGesture({
    region: { rect: () => (canTouchScrollGames() ? MOPO_GAMES_SWIPE_RECT : null) },
    axis: "y",
    panSlop: 6,
    onDown: () => { gameMomentum.stop(); },
    onPanStart: () => {
      gameMomentum.stop();
      dragRemainder = 0;
      setPane("games");
    },
    onPanMove: contact => {
      dragRemainder += contact.fdy;
      const { steps, remainder } = scrollSwipeSteps(dragRemainder, LIST_SWIPE_STEP_PX);
      dragRemainder = remainder;
      if (steps !== 0) scrollGamesBy(steps);
    },
    onPanEnd: contact => {
      dragRemainder = 0;
      gameMomentum.kick(contact.vy, games().length);
    },
    onCancel: () => {
      dragRemainder = 0;
      gameMomentum.stop();
    },
  });

  // Right-side scrollbar direct-jump & drag scrubbing for the MopO game list
  createGesture({
    region: { rect: () => (canTouchScrollGames() ? MOPO_GAMES_SCRUB_RECT : null) },
    axis: "y",
    panSlop: 1,
    onDown: contact => {
      gameMomentum.stop();
      setScrubbing(true);
      scrubGamesY(contact.y);
    },
    onPanMove: contact => { scrubGamesY(contact.y); },
    onTap: contact => {
      scrubGamesY(contact.y);
      setScrubbing(false);
    },
    onUp: () => { setScrubbing(false); },
    onPanEnd: () => { setScrubbing(false); },
    onCancel: () => { setScrubbing(false); },
  });

  const repeater = createMenuRepeater();
  let prevButtons = -1;
  let pollCounter = 0;

  onFrame(buttons => {
    // 1. Periodically refresh MopO ESB & download status (~3Hz idle, ~5Hz while downloading)
    pollCounter += 1;
    const pollInterval = isDownloading() ? 12 : 18;
    if (pollCounter >= pollInterval) {
      pollCounter = 0;
      const prev = status();
      const prevPhase = prev.phase;
      const prevDlActive = Boolean(prev.download?.active);
      const prevMrp = selectedGame()?.mrpName;
      const next = readStatus();
      const nextDl = next.download;
      if (next.phase !== prevPhase && (next.phase === "loggedIn" || next.phase === "error")) {
        setLocalMsg("");
      }
      if (prevDlActive && !nextDl?.active) {
        if (nextDl?.error) {
          setLocalMsg(nextDl.error);
        } else if (nextDl?.message) {
          setLocalMsg(nextDl.message);
        }
        if (nextDl?.mrpName && !nextDl.error) {
          const movedIdx = next.games.findIndex(
            g => g.mrpName.toLowerCase() === nextDl.mrpName.toLowerCase(),
          );
          if (movedIdx >= 0) {
            setGameIdx(movedIdx);
            setGameTop(clampListWindow(movedIdx, clampedTop(), next.games.length, MOPO_VISIBLE_GAMES));
          }
        }
      } else if (prevMrp) {
        const curAtIdx = next.games[gameIdx()];
        if (!curAtIdx || curAtIdx.mrpName.toLowerCase() !== prevMrp.toLowerCase()) {
          const tracked = next.games.findIndex(
            g => g.mrpName.toLowerCase() === prevMrp.toLowerCase(),
          );
          if (tracked >= 0) {
            setGameIdx(tracked);
            setGameTop(clampListWindow(tracked, clampedTop(), next.games.length, MOPO_VISIBLE_GAMES));
          }
        }
      }
      setStatus(next);
    }

    if (prevButtons < 0) {
      prevButtons = buttons;
      return;
    }
    const pressed = buttons & ~prevButtons;
    prevButtons = buttons;
    const actions = repeater(buttons);

    // Built-in T9 9-key keyboard modal controls (runs every frame for blink + hold-delete)
    if (kbField() !== null) {
      t9Handle?.handleFrame(buttons, pressed, actions);
      return;
    }

    if (actions === 0 && pressed === 0) {
      if (gameMomentum.active) {
        const delta = gameMomentum.step();
        if (delta !== 0) scrollGamesBy(delta);
      }
      return;
    }
    gameMomentum.stop();

    if (pressed & MENU_BUTTON.cancel) {
      persistConfig(true);
      props.onClose();
      return;
    }
    if (pressed & (MENU_BUTTON.l | MENU_BUTTON.r)) {
      setPane(p => (p === "account" ? "games" : "account"));
      return;
    }
    if (pressed & MENU_BUTTON.left) {
      if (pane() === "games") {
        setPane("account");
        return;
      }
      if (acctRow() === 2) {
        setRememberPassword(v => !v);
        persistConfig(true);
      } else if (acctRow() === 4) {
        setResolution(r => (r === "320x480" ? "240x320" : "320x480"));
        persistConfig(true);
      }
      return;
    }
    if (pressed & MENU_BUTTON.right) {
      if (pane() === "account") {
        if (acctRow() === 2) {
          setRememberPassword(v => !v);
          persistConfig(true);
        } else if (acctRow() === 4) {
          setResolution(r => (r === "320x480" ? "240x320" : "320x480"));
          persistConfig(true);
        } else {
          setPane("games");
        }
      }
      return;
    }

    if (pane() === "account") {
      if (actions & MENU_BUTTON.up) {
        setAcctRow(r => (r + MOPO_LEFT_ROW_COUNT - 1) % MOPO_LEFT_ROW_COUNT);
        return;
      }
      if (actions & MENU_BUTTON.down) {
        setAcctRow(r => (r + 1) % MOPO_LEFT_ROW_COUNT);
        return;
      }
      if (pressed & (MENU_BUTTON.confirm | MENU_BUTTON.start)) {
        activateLeftRow(acctRow());
      }
    } else {
      const len = games().length;
      if (!len) return;
      if (actions & MENU_BUTTON.up) {
        const next = Math.max(0, gameIdx() - 1);
        setGameIdx(next);
        setGameTop(clampListWindow(next, clampedTop(), len, MOPO_VISIBLE_GAMES));
        return;
      }
      if (actions & MENU_BUTTON.down) {
        const next = Math.min(len - 1, gameIdx() + 1);
        setGameIdx(next);
        setGameTop(clampListWindow(next, clampedTop(), len, MOPO_VISIBLE_GAMES));
        return;
      }
      if (pressed & (MENU_BUTTON.confirm | MENU_BUTTON.start)) {
        doGamePrimaryAction();
      } else if (pressed & MENU_BUTTON.triangle) {
        const g = selectedGame();
        if (g && g.hasMainMrp && !isDownloading()) {
          doDownloadGame(g, true);
        }
      }
    }
  });

  const gamePrimaryLabel = createMemo(() => {
    if (isDownloading()) return "下载中";
    const g = selectedGame();
    if (!g) return "启动网游";
    if (!g.hasMainMrp) return "下载网游";
    if (g.missingDepends.length > 0) return "补全依赖";
    return "启动网游";
  });

  const footerLeft = createMemo<readonly FooterItem[]>(() =>
    kbField() !== null
      ? [
          { icon: "direction", label: "选择" },
          { icon: "cross", label: "输入/选词" },
          { icon: "triangle", label: "切模式" },
          { icon: "square", label: "长按退格" },
        ]
      : [
          { icon: "direction", label: "移动" },
          { icon: "cross", label: pane() === "account" ? "编辑/确认" : gamePrimaryLabel() },
          { icon: "shoulder", label: "切换栏", onPress: () => setPane(p => (p === "account" ? "games" : "account")) },
        ],
  );
  const footerRight = createMemo<readonly FooterItem[]>(() => {
    if (kbField() !== null) {
      return [
        { icon: "start", label: "完成", onPress: () => t9Handle?.handleFrame(0, MENU_BUTTON.start, 0) },
        { icon: "circle", label: "取消", onPress: () => { t9Handle = null; setKbField(null); } },
      ];
    }
    const items: FooterItem[] = [];
    const g = selectedGame();
    if (pane() === "games" && g?.hasMainMrp && !isDownloading()) {
      items.push({
        icon: "triangle",
        label: `重下${mopoFormatResLabel(resolution())}`,
        onPress: () => doDownloadGame(g, true),
      });
    }
    items.push({ icon: "circle", label: "返回", onPress: () => { persistConfig(true); props.onClose(); } });
    return items;
  });

  const isLeftFocused = (row: number) => pane() === "account" && acctRow() === row;

  return (
    <V34Canvas theme={th()}>
      <V34SubHeader
        theme={th()}
        backLabel="游戏库"
        onBack={() => { persistConfig(true); props.onClose(); }}
        title="欢迎进入冒泡网游"
        sideWidth={140}
        right={
          <View class="flex-row items-center justify-end gap-[5]">
            <Show when={badge().dot}>
              <View
                style={{
                  width: 6,
                  height: 6,
                  radius: 999,
                  bgColor:
                    badge().tone === "ok"
                      ? th().ok
                      : badge().tone === "accent"
                        ? th().accent
                        : th().ink3,
                }}
              />
            </Show>
            <Text
              class="text-xs"
              style={{
                textColor:
                  badge().tone === "ok"
                    ? th().ink
                    : badge().tone === "accent"
                      ? th().accent
                      : th().ink3,
              }}
            >
              {badge().text}
            </Text>
          </View>
        }
      />

      {/* 双栏主体：左侧冒泡账号登录 + 右侧经典冒泡网游列表 */}
      <View class="absolute flex-row gap-[8]" style={{ insetL: 16, insetT: 38, width: 448, height: 202 }}>
        {/* 左侧账号配置卡片 */}
        <View
          class="flex-col justify-between shadow-md"
          style={{
            width: 206,
            height: 202,
            paddingT: 9,
            paddingB: 7,
            paddingL: 9,
            paddingR: 9,
            radius: 11,
            bgColor: th().cardBg,
            borderWidth: 1,
            borderColor: pane() === "account" ? th().accent : th().cardBorder,
          }}
        >
          <View class="flex-col gap-[4]" style={{ width: 188 }}>
            {/* Row 0: 账号 */}
            <View
              focusable
              onPress={() => { setPane("account"); setAcctRow(0); openFieldEditor("account"); }}
              class="flex-row items-center justify-between"
              style={{
                width: 188,
                height: 25,
                paddingL: 7,
                paddingR: 7,
                radius: 6,
                bgColor: isLeftFocused(0) ? th().accentTileBg : th().wellBg,
                borderWidth: 1,
                borderColor: isLeftFocused(0) ? th().accent : th().cardBorder,
              }}
            >
              <Text class="text-2xs" style={{ textColor: isLeftFocused(0) ? th().accent : th().ink3 }}>账号</Text>
              <Text class="text-xs" style={{ textColor: account() ? th().ink : th().ink3 }}>
                {account() ? fitText(account(), 15) : "点击输入账号"}
              </Text>
            </View>

            {/* Row 1: 密码 */}
            <View
              focusable
              onPress={() => { setPane("account"); setAcctRow(1); openFieldEditor("password"); }}
              class="flex-row items-center justify-between"
              style={{
                width: 188,
                height: 25,
                paddingL: 7,
                paddingR: 7,
                radius: 6,
                bgColor: isLeftFocused(1) ? th().accentTileBg : th().wellBg,
                borderWidth: 1,
                borderColor: isLeftFocused(1) ? th().accent : th().cardBorder,
              }}
            >
              <Text class="text-2xs" style={{ textColor: isLeftFocused(1) ? th().accent : th().ink3 }}>密码</Text>
              <Text class="text-xs" style={{ textColor: password() ? th().ink : th().ink3 }}>
                {password() ? maskPassword(password()) : "点击输入密码"}
              </Text>
            </View>

            {/* Row 2: 记住密码 */}
            <View
              class="flex-row items-center justify-between"
              style={{
                width: 188,
                height: 22,
                paddingL: 6,
                paddingR: 4,
                radius: 5,
                bgColor: isLeftFocused(2) ? th().accentTileBg : "#00000000",
              }}
            >
              <Text class="text-xs" style={{ textColor: isLeftFocused(2) ? th().accent : th().ink2 }}>记住密码</Text>
              <V34Switch
                theme={th()}
                value={rememberPassword()}
                onToggle={() => { setPane("account"); setAcctRow(2); setRememberPassword(v => !v); persistConfig(true); }}
              />
            </View>

            {/* Row 3: ESB 服务器 */}
            <View
              focusable
              onPress={() => { setPane("account"); setAcctRow(3); openFieldEditor("esbServer"); }}
              class="flex-row items-center justify-between"
              style={{
                width: 188,
                height: 25,
                paddingL: 7,
                paddingR: 7,
                radius: 6,
                bgColor: isLeftFocused(3) ? th().accentTileBg : th().wellBg,
                borderWidth: 1,
                borderColor: isLeftFocused(3) ? th().accent : th().cardBorder,
              }}
            >
              <Text class="text-2xs" style={{ textColor: isLeftFocused(3) ? th().accent : th().ink3 }}>ESB</Text>
              <Text class="text-xs" style={{ textColor: esbServer() ? th().ink : th().ink3 }}>
                {esbServer() ? fitText(esbServer(), 16) : "默认"}
              </Text>
            </View>

            {/* Row 4: 网游分辨率（默认 240×320） */}
            <View
              class="flex-row items-center justify-between"
              style={{
                width: 188,
                height: 22,
                paddingL: 6,
                paddingR: 4,
                radius: 5,
                bgColor: isLeftFocused(4) ? th().accentTileBg : "#00000000",
              }}
            >
              <Text class="text-xs" style={{ textColor: isLeftFocused(4) ? th().accent : th().ink2 }}>网游尺寸</Text>
              <View class="flex-row items-center gap-[3]">
                <View
                  focusable
                  onPress={() => {
                    setPane("account");
                    setAcctRow(4);
                    setResolution("240x320");
                    persistConfig(true);
                  }}
                  class="items-center justify-center"
                  style={{
                    height: 15,
                    paddingL: 5,
                    paddingR: 5,
                    radius: 4,
                    bgColor: resolution() === "240x320" ? th().accent : th().wellBg,
                  }}
                >
                  <Text class="text-2xs" style={{ textColor: resolution() === "240x320" ? "#ffffff" : th().ink3 }}>240×320</Text>
                </View>
                <View
                  focusable
                  onPress={() => {
                    setPane("account");
                    setAcctRow(4);
                    setResolution("320x480");
                    persistConfig(true);
                  }}
                  class="items-center justify-center"
                  style={{
                    height: 15,
                    paddingL: 5,
                    paddingR: 5,
                    radius: 4,
                    bgColor: resolution() === "320x480" ? th().accent : th().wellBg,
                  }}
                >
                  <Text class="text-2xs" style={{ textColor: resolution() === "320x480" ? "#ffffff" : th().ink3 }}>320×480</Text>
                </View>
              </View>
            </View>

            {/* Row 5: 登录 / 退出按钮 */}
            <View
              focusable
              onPress={() => { setPane("account"); setAcctRow(5); doLoginOrLogout(); }}
              class="items-center justify-center"
              style={{
                width: 188,
                height: 25,
                marginT: 2,
                radius: 999,
                bgColor: isLoggedIn() || isBusy() ? th().btnBg : th().accent,
                borderWidth: 1,
                borderColor: isLeftFocused(5) ? th().ink : th().accent,
              }}
            >
              <Text class="text-xs" style={{ textColor: isLoggedIn() || isBusy() ? th().accent : "#ffffff" }}>
                {isLoggedIn() ? "退出登录" : isBusy() ? "取消连接" : "登录冒泡账号"}
              </Text>
            </View>
          </View>

          {/* 状态提示栏（已登录时不显示账号昵称/ID，仅展示连接进度或异常提示） */}
          <View class="overflow-hidden" style={{ width: 188, height: 15 }}>
            <Show when={statusLine()}>
              <Text class="text-xs" style={{ textColor: status().error ? th().accent : th().ink3 }}>
                {fitText(statusLine(), 30)}
              </Text>
            </Show>
          </View>
        </View>

        {/* 右侧冒泡网游列表卡片 */}
        <View
          class="relative flex-col justify-between shadow-md"
          style={{
            width: 234,
            height: 202,
            paddingT: 7,
            paddingB: 6,
            paddingL: 8,
            paddingR: 12,
            radius: 11,
            bgColor: th().cardBg,
            borderWidth: 1,
            borderColor: pane() === "games" ? th().accent : th().cardBorder,
          }}
        >
          <View class="flex-row items-center justify-between" style={{ width: 214, height: 16 }}>
            <Text class="text-xs" style={{ textColor: th().ink }}>官方冒泡网游</Text>
            <Text class="text-2xs" style={{ textColor: th().ink3 }}>{`就绪 ${readyCount()}/${games().length}`}</Text>
          </View>

          <View class="flex-col" style={{ width: 210, height: 154 }}>
            <Index each={visibleGames()}>
              {(g, rowIdx) => {
                const realIdx = createMemo(() => clampedTop() + rowIdx);
                const focused = createMemo(() => pane() === "games" && realIdx() === gameIdx());
                const selected = createMemo(() => realIdx() === gameIdx());
                const tag = createMemo(() => {
                  const res = mopoGameTag(g(), status());
                  const color =
                    res.tone === "ok"
                      ? th().ok
                      : res.tone === "accent"
                        ? th().accent
                        : res.tone === "ink2"
                          ? th().ink2
                          : th().ink3;
                  return { text: res.text, color };
                });
                const wideTag = createMemo(() => tag().text.length > 3);
                const rowLabels = createMemo(() =>
                  mopoFitRowLabels(g().title, g().mrpName, wideTag() ? 24 : 27),
                );
                return (
                  <View
                    focusable
                    onPress={() => {
                      gameMomentum.stop();
                      setPane("games");
                      if (selected()) {
                        doGamePrimaryAction(g());
                      } else {
                        setGameIdx(realIdx());
                      }
                    }}
                    class="flex-row items-center justify-between"
                    style={{
                      width: 210,
                      height: 22,
                      paddingL: 6,
                      paddingR: 6,
                      radius: 5,
                      bgColor: focused() ? th().accentTileBg : (selected() ? th().wellBg : "#00000000"),
                      borderWidth: focused() ? 1 : 0,
                      borderColor: focused() ? th().accent : "#00000000",
                    }}
                  >
                    <View
                      class="flex-row items-center gap-[5] overflow-hidden"
                      style={{ width: wideTag() ? 156 : 166 }}
                    >
                      <Text class="text-xs" style={{ textColor: focused() ? th().accent : th().ink }}>
                        {rowLabels().title}
                      </Text>
                      <Text class="text-2xs" style={{ textColor: th().ink3 }}>
                        {rowLabels().mrpName}
                      </Text>
                    </View>
                    <Text class="text-2xs" style={{ textColor: tag().color }}>{tag().text}</Text>
                  </View>
                );
              }}
            </Index>
          </View>

          <ListScrollbar
            theme={th()}
            total={games().length}
            top={clampedTop()}
            pageSize={MOPO_VISIBLE_GAMES}
            trackHeight={MOPO_GAMES_TRACK_HEIGHT}
            insetR={4}
            insetT={26}
            active={scrubbing()}
          />

          <View class="overflow-hidden" style={{ width: 214, height: 15 }}>
            <Text
              class="text-xs"
              style={{ textColor: gameHint().tone === "accent" ? th().accent : th().ink2 }}
            >
              {fitText(gameHint().text, 34)}
            </Text>
          </View>
        </View>
      </View>

      {/* 内置智能 T9 九宫格键盘浮层（支持连拼/联想/abc/ABC/123/标点，不拉起系统键盘） */}
      <Show when={kbField()} keyed>
        {field => {
          const meta = fieldMeta(field);
          return (
            <T9KeyboardModal
              theme={th()}
              title={meta.title}
              initial={meta.initial}
              maxLen={meta.maxLen}
              allowPinyin={meta.allowPinyin}
              defaultMode={meta.defaultMode}
              isPassword={meta.isPwd}
              bindHandle={h => { t9Handle = h; }}
              onConfirm={value => {
                t9Handle = null;
                setKbField(null);
                applyFieldValue(field, value);
              }}
              onCancel={() => {
                t9Handle = null;
                setKbField(null);
              }}
            />
          );
        }}
      </Show>

      <V34Footer theme={th()} left={footerLeft()} right={footerRight()} />
    </V34Canvas>
  );
}
