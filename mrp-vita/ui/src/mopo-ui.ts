import type { MopoGameEntry, MopoPhase, MopoStatusSnapshot } from "./contract.ts";
import type { MenuMode } from "./menu-input.ts";
import { fitText } from "./presentation.ts";

export const MOPO_DEFAULT_RESOLUTION = "240x320" as const;
export const MOPO_VISIBLE_GAMES = 7;
export const MOPO_LEFT_ROW_COUNT = 6;
export const MOPO_GAMES_TRACK_HEIGHT = 150;
export const MOPO_GAMES_TRACK_TOP_Y = 64; // 38 (card top) + 26 (ListScrollbar insetT)

// Right-hand MopO game list card sits at x=230..464, y=38..240 (w=234, h=202).
// Split flush into the main swipeable list area (w=216) and right scrollbar scrub strip (w=18).
export const MOPO_GAMES_SWIPE_RECT = { x: 230, y: 38, w: 216, h: 202 } as const;
export const MOPO_GAMES_SCRUB_RECT = { x: 446, y: 38, w: 18, h: 202 } as const;

export function mopoFormatResLabel(resolution: string): string {
  return resolution === "320x480" ? "320×480" : "240×320";
}

function displayUnits(value: string): number {
  let u = 0;
  for (const ch of value) u += ch.charCodeAt(0) > 127 ? 2 : 1;
  return u;
}

function clipUnitsExact(value: string, maxUnits: number): string {
  const clean = value.replace(/[\r\n\t]/g, " ");
  if (displayUnits(clean) <= maxUnits) return clean;
  if (maxUnits <= 2) return "..";
  let used = 0;
  let out = "";
  for (const ch of clean) {
    const next = ch.charCodeAt(0) > 127 ? 2 : 1;
    if (used + next > maxUnits - 2) return out + "..";
    used += next;
    out += ch;
  }
  return clean;
}

/**
 * Dynamically allocate the row's left-column budget between title and `.mrp` filename
 * so all official MopO entries display in full without premature `..` truncation,
 * while safely clipping extra-long custom names before they reach the right status tag.
 */
export function mopoFitRowLabels(
  title: string,
  mrpName: string,
  totalUnits = 27,
): { title: string; mrpName: string } {
  const cleanTitle = title.replace(/[\r\n\t]/g, " ");
  const cleanFile = mrpName.replace(/[\r\n\t]/g, " ");
  const tu = displayUnits(cleanTitle);
  const fu = displayUnits(cleanFile);
  if (tu + fu <= totalUnits) {
    return { title: cleanTitle, mrpName: cleanFile };
  }
  const fileBudget = Math.min(
    fu,
    Math.max(8, totalUnits - Math.min(tu, Math.max(12, totalUnits - 10))),
  );
  const titleBudget = Math.max(8, totalUnits - fileBudget);
  return {
    title: clipUnitsExact(cleanTitle, titleBudget),
    mrpName: clipUnitsExact(cleanFile, fileBudget),
  };
}

export function mopoNeedsDownload(game: MopoGameEntry): boolean {
  return !game.hasMainMrp || game.missingDepends.length > 0;
}

export function mopoGameTag(
  item: MopoGameEntry,
  st: MopoStatusSnapshot,
): { text: string; tone: "ok" | "accent" | "ink2" | "muted" } {
  const dl = st.download;
  if (dl?.active && dl.mrpName.toLowerCase() === item.mrpName.toLowerCase()) {
    const label = dl.totalFiles > 0 ? `下载 ${dl.completedFiles}/${dl.totalFiles}` : "下载中";
    return { text: label, tone: "accent" };
  }
  if (item.ready) return { text: "就绪", tone: "ok" };
  if (item.hasMainMrp && item.missingDepends.length > 0) return { text: "补依赖", tone: "accent" };
  if (!item.hasMainMrp) return { text: "可下载", tone: "ink2" };
  return { text: "缺入口", tone: "muted" };
}

export function mopoGameHint(
  game: MopoGameEntry | undefined,
  st: MopoStatusSnapshot,
  resolution: string,
): { text: string; tone: "accent" | "ink2" } {
  const dl = st.download;
  if (dl?.active) {
    return {
      text: dl.message || `正在下载 ${dl.title}...`,
      tone: "accent",
    };
  }
  if (dl?.error && (!game || dl.mrpName.toLowerCase() === game.mrpName.toLowerCase())) {
    return { text: dl.error, tone: "accent" };
  }
  if (!game) return { text: "暂无冒泡网游配置", tone: "ink2" };
  const resLabel = mopoFormatResLabel(resolution);
  if (!game.hasMainMrp) {
    return { text: `确认键下载 ${game.title} (${resLabel})`, tone: "ink2" };
  }
  if (game.missingDepends.length > 0) {
    return {
      text: `确认键补全依赖: ${game.missingDepends.join(", ")}`,
      tone: "ink2",
    };
  }
  if (!st.hasGwyaz) {
    return { text: "需先放入 gwyaz.mrp 到 mythroad/gwy/", tone: "ink2" };
  }
  return {
    text:
      st.phase === "loggedIn"
        ? `确认键启动 ${game.title}`
        : `确认键自动登录并启动 ${game.title}`,
    tone: "ink2",
  };
}

export function mopoPhaseBadge(
  st: MopoStatusSnapshot,
  fallbackAccount = "",
): { text: string; tone: "ok" | "accent" | "muted"; dot: boolean } {
  switch (st.phase as MopoPhase) {
    case "loggedIn": {
      const displayName = (st.nickName || st.account || fallbackAccount).trim();
      return {
        text: displayName ? fitText(displayName, 16) : "已登录",
        tone: "ok",
        dot: true,
      };
    }
    case "bootingMainExt":
      return { text: "启动引擎...", tone: "accent", dot: false };
    case "connectingEsb":
      return { text: "连接 ESB...", tone: "accent", dot: false };
    case "loggingIn":
      return { text: "正在鉴权...", tone: "accent", dot: false };
    case "launchingGame":
      return { text: "启动游戏中...", tone: "accent", dot: false };
    case "inGame":
    case "directLogin":
      return { text: "运行中", tone: "ok", dot: true };
    case "error":
      return { text: "登录异常", tone: "accent", dot: false };
    default:
      return st.hasGwyaz
        ? { text: "未登录", tone: "muted", dot: false }
        : { text: "缺少 gwyaz.mrp", tone: "accent", dot: false };
  }
}

export function isMopoGameId(gameId: string | null | undefined): boolean {
  return Boolean(gameId?.startsWith("__mopo__:"));
}

/** Decide which menu page to land on when an emulator session returns to idle/error. */
export function mopoReturnMenuMode(
  phase: string | undefined,
  wasMopoSession: boolean,
): "mopo" | "list" {
  if (wasMopoSession && (!phase || phase === "idle" || phase === "error")) {
    return "mopo";
  }
  return "list";
}

export interface MopoTransitionInput {
  prevPhase: string | undefined;
  nextPhase: string | undefined;
  nextGameId: string | null | undefined;
  currentMenuMode: MenuMode;
  activeMopoSession: boolean;
}

export interface MopoTransitionResult {
  menuMode: MenuMode;
  activeMopoSession: boolean;
  everLaunched: boolean;
}

/**
 * Resolve synchronous menu & MopO session state for a host snapshot update so
 * exiting or launching a MopO online game never flashes the Gallery view.
 */
export function resolveMopoTransition(input: MopoTransitionInput): MopoTransitionResult {
  const { prevPhase, nextPhase, nextGameId, currentMenuMode, activeMopoSession } = input;
  const isMopoHost = isMopoGameId(nextGameId);
  const isActivePhase =
    nextPhase === "loading"
    || nextPhase === "running"
    || nextPhase === "paused"
    || nextPhase === "stopping";

  if (nextPhase === prevPhase) {
    return {
      menuMode: currentMenuMode,
      activeMopoSession: isActivePhase ? activeMopoSession || isMopoHost : false,
      everLaunched:
        nextPhase === "loading" || nextPhase === "running" || nextPhase === "paused",
    };
  }

  if (nextPhase === "loading") {
    const nextActive = activeMopoSession || isMopoHost || currentMenuMode === "mopo";
    return {
      menuMode: nextActive ? "mopo" : "list",
      activeMopoSession: nextActive,
      everLaunched: true,
    };
  }

  if (nextPhase === "running" || nextPhase === "paused" || nextPhase === "stopping") {
    const nextActive = activeMopoSession || isMopoHost;
    return {
      menuMode: "list",
      activeMopoSession: nextActive,
      everLaunched: nextPhase !== "stopping",
    };
  }

  return {
    menuMode: mopoReturnMenuMode(nextPhase, activeMopoSession),
    activeMopoSession: false,
    everLaunched: false,
  };
}

export function computeStageVisibility(input: {
  phase: string | undefined;
  menuMode: MenuMode;
  activeMopoSession: boolean;
}): { showGameStage: boolean; showLibrary: boolean } {
  const { phase, menuMode, activeMopoSession } = input;
  const overlayMenu = menuMode === "store" || menuMode === "settings" || menuMode === "mopo";
  const isRunning = phase === "running";
  const isPausedOrStopping = phase === "paused" || phase === "stopping";
  const isLibraryOrLoading =
    !phase || phase === "idle" || phase === "error" || phase === "loading";
  return {
    showGameStage: isRunning || (isPausedOrStopping && !overlayMenu),
    showLibrary: isLibraryOrLoading && !overlayMenu && !activeMopoSession,
  };
}

export function mopoStatusLine(st: MopoStatusSnapshot, localMsg = ""): string {
  if (st.error) return st.error;
  if (st.phase === "launchingGame") return `正在启动 ${st.activeGame || "游戏"}...`;
  if (st.phase === "loggingIn") return "正在鉴权冒泡账号...";
  if (st.phase === "connectingEsb") return "正在连接冒泡 ESB 服务器...";
  if (st.phase === "bootingMainExt") return "正在加载 gwyaz.mrp 主模块...";
  if (localMsg) return localMsg;
  if (st.phase === "loggedIn") return "";
  if (!st.hasGwyaz) return "请将 gwyaz.mrp 放入 mythroad/gwy/";
  return "输入账号登录，或直接选网游";
}
