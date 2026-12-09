import { describe, expect, test } from "bun:test";
import { connect, type MopoStatusSnapshot, type MrpBridge } from "../src/contract.ts";
import { calcScrollThumb, scrubListToY, shiftListWindow } from "../src/list-scroll.ts";
import {
  MOPO_DEFAULT_RESOLUTION,
  MOPO_GAMES_SCRUB_RECT,
  MOPO_GAMES_SWIPE_RECT,
  MOPO_GAMES_TRACK_HEIGHT,
  MOPO_GAMES_TRACK_TOP_Y,
  MOPO_LEFT_ROW_COUNT,
  MOPO_VISIBLE_GAMES,
  computeStageVisibility,
  mopoFitRowLabels,
  mopoGameHint,
  mopoGameTag,
  mopoPhaseBadge,
  mopoReturnMenuMode,
  mopoStatusLine,
  resolveMopoTransition,
} from "../src/mopo-ui.ts";

const mopoViewSource = await Bun.file(new URL("../src/MopoView.tsx", import.meta.url)).text();
const appSource = await Bun.file(new URL("../src/App.tsx", import.meta.url)).text();

function makeStatus(overrides: Partial<MopoStatusSnapshot> = {}): MopoStatusSnapshot {
  return {
    phase: "idle",
    mainExtReady: false,
    esbState: 0,
    esbConnected: false,
    account: "",
    skyId: 0,
    nickName: "",
    esbServer: "",
    hasGwyaz: true,
    activeGame: null,
    error: null,
    games: [],
    ...overrides,
  };
}

describe("MopO and IME bridge contract", () => {
  test("forwards optional MopO and IME methods when present", () => {
    const calls: string[] = [];
    const raw: MrpBridge = {
      apiVersion: 1,
      listGames: () => [],
      getState: () => ({ phase: "idle", gameId: null, error: null }),
      command: () => ({ phase: "idle", gameId: null, error: null }),
      mopoGetStatus: () => {
        calls.push("status");
        return {
          phase: "idle",
          mainExtReady: false,
          esbState: 0,
          esbConnected: false,
          account: "",
          skyId: 0,
          nickName: "",
          esbServer: "",
          hasGwyaz: true,
          activeGame: null,
          error: null,
          games: [],
        };
      },
      mopoGetConfig: () => ({
        account: "hero",
        password: "",
        rememberPassword: false,
        esbServer: "",
        resolution: "240x320",
        lastSkyId: 0,
        lastNickName: "",
      }),
      mopoSaveConfig: cfg => cfg,
      mopoLogin: opts => {
        calls.push(`login:${opts.account}`);
        return raw.mopoGetStatus!();
      },
      mopoLogout: () => {
        calls.push("logout");
        return raw.mopoGetStatus!();
      },
      mopoLaunchGame: opts => {
        calls.push(`launch:${opts.mrpName}`);
        return raw.mopoGetStatus!();
      },
      mopoLaunchDirect: () => {
        calls.push("direct");
        return raw.mopoGetStatus!();
      },
      mopoDownloadGame: opts => {
        calls.push(`download:${opts.mrpName}:${opts.resolution ?? ""}`);
        return raw.mopoGetStatus!();
      },
      t9Query: () => ({ syllables: ["ni'hao"], candidates: [{ text: "你好", consumedDigits: 5, pinyin: "ni'hao" }], valid: true }),
      t9Associate: () => ["吗", "呀"],
      imeOpen: () => ({ opened: true, supported: true }),
      imePoll: () => ({ supported: true, status: "idle", text: null }),
    };

    const bridge = connect(raw);
    expect(bridge.mopoGetStatus?.().hasGwyaz).toBe(true);
    expect(bridge.mopoGetConfig?.().resolution).toBe("240x320");
    bridge.mopoLogin?.({ account: "hero", password: "pw" });
    bridge.mopoLaunchGame?.({ mrpName: "tlbb.mrp" });
    bridge.mopoLaunchDirect?.();
    bridge.mopoDownloadGame?.({ mrpName: "wxjwq.mrp", resolution: "240x320" });
    bridge.mopoLogout?.();
    expect(bridge.t9Query?.({ digits: "64426" }).candidates[0]?.text).toBe("你好");
    expect(bridge.t9Associate?.({ text: "你好" })).toEqual(["吗", "呀"]);
    expect(bridge.imeOpen?.({ title: "账号" })).toEqual({ opened: true, supported: true });
    expect(bridge.imePoll?.().status).toBe("idle");
    expect(calls).toEqual([
      "status",
      "login:hero",
      "status",
      "launch:tlbb.mrp",
      "status",
      "direct",
      "status",
      "download:wxjwq.mrp:240x320",
      "status",
      "logout",
      "status",
    ]);
  });

  test("omits MopO and IME methods cleanly on minimal v1 bindings", () => {
    const bridge = connect({
      apiVersion: 1,
      listGames: () => [],
      getState: () => ({ phase: "idle", gameId: null, error: null }),
      command: () => ({ phase: "idle", gameId: null, error: null }),
    });
    expect(bridge.mopoGetStatus).toBeUndefined();
    expect(bridge.mopoLogin).toBeUndefined();
    expect(bridge.imeOpen).toBeUndefined();
  });

  test("mopoFitRowLabels displays all 8 official MopO games without ellipsis and clips extreme custom entries", () => {
    const official: [string, string][] = [
      ["幻想三国", "sanguo.mrp"],
      ["战场女神", "xaqd.mrp"],
      ["傲剑仙尊", "zsol.mrp"],
      ["诛剑奇侠传", "tlbb.mrp"],
      ["仙剑问情", "wxjwq.mrp"],
      ["主公快跑", "yxlm.mrp"],
      ["苍神劫", "gcsjol.mrp"],
      ["诛剑奇侠传", "xlsbb.mrp"],
    ];
    for (const [title, mrpName] of official) {
      expect(mopoFitRowLabels(title, mrpName, 27)).toEqual({ title, mrpName });
      expect(mopoFitRowLabels(title, mrpName, 24)).toEqual({ title, mrpName });
    }
    const clipped = mopoFitRowLabels("超长自定义冒泡网游标题名称", "very_long_custom_online_game.mrp", 27);
    expect(clipped.title.endsWith("..")).toBe(true);
    expect(clipped.mrpName.endsWith("..")).toBe(true);
  });
});

describe("MopO UI presentation and touch-scroll contract", () => {
  test("top-right logged-in badge displays left solid dot + MopO nickname without 已登录 prefix", () => {
    const logged = makeStatus({
      phase: "loggedIn",
      account: "江湖~剑客",
      skyId: 100012345,
      nickName: "冒泡侠客",
    });
    expect(mopoPhaseBadge(logged)).toEqual({ text: "冒泡侠客", tone: "ok", dot: true });
    expect(mopoPhaseBadge(logged).text).not.toContain("已登录");
    expect(mopoPhaseBadge(logged).text).not.toContain("ID:");
    expect(mopoPhaseBadge(logged).text).not.toContain("100012345");
    expect(mopoPhaseBadge(logged).text).not.toContain("江湖~剑客");

    const noNick = makeStatus({ phase: "loggedIn", account: "江湖~剑客", skyId: 100012345, nickName: "" });
    expect(mopoPhaseBadge(noNick)).toEqual({ text: "江湖~剑客", tone: "ok", dot: true });

    const fallback = makeStatus({ phase: "loggedIn", account: "", skyId: 100012345, nickName: "" });
    expect(mopoPhaseBadge(fallback, "hero_account")).toEqual({ text: "hero_account", tone: "ok", dot: true });
    expect(mopoPhaseBadge(fallback, "")).toEqual({ text: "已登录", tone: "ok", dot: true });

    const veryLong = makeStatus({ phase: "loggedIn", nickName: "这是一个特别长的冒泡社区昵称测试" });
    expect(mopoPhaseBadge(veryLong).text.endsWith("..")).toBe(true);
    expect(mopoPhaseBadge(makeStatus({ phase: "idle" }))).toEqual({ text: "未登录", tone: "muted", dot: false });
  });

  test("returning from a MopO online game lands back on MopO list without flashing Gallery", () => {
    expect(mopoReturnMenuMode("idle", true)).toBe("mopo");
    expect(mopoReturnMenuMode("error", true)).toBe("mopo");
    expect(mopoReturnMenuMode("running", true)).toBe("list");
    expect(mopoReturnMenuMode("idle", false)).toBe("list");
    expect(mopoReturnMenuMode("error", false)).toBe("list");

    // Full MopO lifecycle: idle(mopo) -> loading -> running -> paused -> stop modal -> stopping -> idle
    // Gallery (showLibrary) must remain strictly false on every single transition frame.
    let menuMode: "list" | "stop" | "mopo" = "mopo";
    let activeMopo = false;
    let prevPhase: string | undefined = "idle";
    const steps: Array<{ phase: string; gameId: string | null; expectStage: boolean; expectMenu: string }> = [
      { phase: "loading", gameId: "__mopo__:幻想三国", expectStage: false, expectMenu: "mopo" },
      { phase: "running", gameId: "__mopo__:幻想三国", expectStage: true, expectMenu: "list" },
      { phase: "paused", gameId: "__mopo__:幻想三国", expectStage: true, expectMenu: "list" },
      { phase: "stopping", gameId: "__mopo__:幻想三国", expectStage: true, expectMenu: "list" },
      { phase: "idle", gameId: null, expectStage: false, expectMenu: "mopo" },
    ];
    for (const step of steps) {
      const tr = resolveMopoTransition({
        prevPhase,
        nextPhase: step.phase,
        nextGameId: step.gameId,
        currentMenuMode: menuMode,
        activeMopoSession: activeMopo,
      });
      menuMode = tr.menuMode as "list" | "stop" | "mopo";
      activeMopo = tr.activeMopoSession;
      prevPhase = step.phase;
      const vis = computeStageVisibility({ phase: step.phase, menuMode, activeMopoSession: activeMopo });
      expect(menuMode).toBe(step.expectMenu);
      expect(vis.showGameStage).toBe(step.expectStage);
      expect(vis.showLibrary).toBe(false);
    }

    // Confirm modal while paused in a MopO game must stay open across same-phase polls.
    const samePhase = resolveMopoTransition({
      prevPhase: "paused",
      nextPhase: "paused",
      nextGameId: "__mopo__:幻想三国",
      currentMenuMode: "stop",
      activeMopoSession: true,
    });
    expect(samePhase.menuMode).toBe("stop");
    expect(samePhase.activeMopoSession).toBe(true);

    // Stopping a single-player library game keeps stage visible during stopping and returns to Gallery on idle.
    const spStopping = resolveMopoTransition({
      prevPhase: "paused",
      nextPhase: "stopping",
      nextGameId: "classic.mrp",
      currentMenuMode: "list",
      activeMopoSession: false,
    });
    expect(computeStageVisibility({ phase: "stopping", menuMode: spStopping.menuMode, activeMopoSession: spStopping.activeMopoSession }))
      .toEqual({ showGameStage: true, showLibrary: false });
    const spIdle = resolveMopoTransition({
      prevPhase: "stopping",
      nextPhase: "idle",
      nextGameId: null,
      currentMenuMode: spStopping.menuMode,
      activeMopoSession: spStopping.activeMopoSession,
    });
    expect(spIdle.menuMode).toBe("list");
    expect(computeStageVisibility({ phase: "idle", menuMode: spIdle.menuMode, activeMopoSession: spIdle.activeMopoSession }))
      .toEqual({ showGameStage: false, showLibrary: true });
  });

  test("left card status line hides account nickname and skyId once logged in", () => {
    const logged = makeStatus({
      phase: "loggedIn",
      account: "江湖~剑客",
      skyId: 100012345,
      nickName: "冒泡侠客",
    });
    expect(mopoStatusLine(logged)).toBe("");
    expect(mopoStatusLine(logged, "缺少 gkdxy.mrp，请放入 mythroad/gwy/")).toBe(
      "缺少 gkdxy.mrp，请放入 mythroad/gwy/",
    );
    expect(mopoStatusLine({ ...logged, error: "网络异常" })).toBe("网络异常");
    expect(mopoStatusLine(makeStatus({ phase: "connectingEsb" }))).toBe("正在连接冒泡 ESB 服务器...");
    expect(mopoStatusLine(makeStatus({ hasGwyaz: false }))).toContain("mythroad/gwy/");
  });

  test("right MopO game list touch swipe and scrollbar scrub cover all 15 games cleanly", () => {
    expect(MOPO_LEFT_ROW_COUNT).toBe(6);
    expect(MOPO_GAMES_SWIPE_RECT.x + MOPO_GAMES_SWIPE_RECT.w).toBe(MOPO_GAMES_SCRUB_RECT.x);
    expect(MOPO_GAMES_SCRUB_RECT.x + MOPO_GAMES_SCRUB_RECT.w).toBe(464);

    const total = 15;
    expect(shiftListWindow(0, 0, 4, total, MOPO_VISIBLE_GAMES)).toEqual({ top: 4, index: 4 });
    expect(shiftListWindow(4, 4, 8, total, MOPO_VISIBLE_GAMES)).toEqual({ top: 8, index: 8 });
    expect(shiftListWindow(8, 8, 10, total, MOPO_VISIBLE_GAMES)).toEqual({ top: 8, index: 14 });

    const thumbH = calcScrollThumb(MOPO_GAMES_TRACK_HEIGHT, total, MOPO_VISIBLE_GAMES);
    expect(
      scrubListToY(
        MOPO_GAMES_TRACK_TOP_Y,
        MOPO_GAMES_TRACK_TOP_Y,
        MOPO_GAMES_TRACK_HEIGHT,
        thumbH,
        total,
        MOPO_VISIBLE_GAMES,
      ),
    ).toEqual({ top: 0, index: 0 });
    expect(
      scrubListToY(
        MOPO_GAMES_TRACK_TOP_Y + MOPO_GAMES_TRACK_HEIGHT,
        MOPO_GAMES_TRACK_TOP_Y,
        MOPO_GAMES_TRACK_HEIGHT,
        thumbH,
        total,
        MOPO_VISIBLE_GAMES,
      ),
    ).toEqual({ top: 8, index: 14 });
  });

  test("MopoView and App align titles, dot+nickname badge, return-to-mopo navigation, and online download", () => {
    expect(MOPO_DEFAULT_RESOLUTION).toBe("240x320");
    expect(appSource).toContain(">冒泡网游</Text>");
    expect(appSource).toContain("resolveMopoTransition");
    expect(appSource).toContain("computeStageVisibility");
    expect(mopoViewSource).toContain('title="欢迎进入冒泡网游"');
    expect(mopoViewSource).not.toContain("冒泡社区登录器");
    expect(mopoViewSource).toContain("badge().dot");
    expect(mopoViewSource).not.toContain("内置入口登录");
    expect(mopoViewSource).not.toContain("内置入口");
    expect(mopoViewSource).not.toContain("doLaunchDirect");
    expect(mopoViewSource).not.toContain("accentSoft");
    expect(mopoViewSource).toContain("accentTileBg");
    expect(mopoViewSource).toContain("mopoDownloadGame");
    expect(mopoViewSource).toContain("createGesture");
    expect(mopoViewSource).toContain("MOPO_GAMES_SWIPE_RECT");
    expect(mopoViewSource).toContain("MOPO_GAMES_SCRUB_RECT");
    expect(mopoViewSource).toContain("active={scrubbing()}");
    expect(mopoViewSource).toContain("T9KeyboardModal");
    expect(mopoViewSource).not.toContain("imeOpen");
    expect(mopoViewSource).not.toContain("imePoll");

    const missingGame = {
      title: "仙剑问情",
      mrpName: "wxjwq.mrp",
      extId: 58816,
      entryCode: 124352,
      hasMainMrp: false,
      missingDepends: [],
      ready: false,
    };
    const depMissingGame = { ...missingGame, hasMainMrp: true, missingDepends: ["smsbase.mrp"] };
    const readyGame = { ...missingGame, hasMainMrp: true, ready: true };
    const base = makeStatus();

    expect(mopoGameTag(readyGame, base)).toEqual({ text: "就绪", tone: "ok" });
    expect(mopoGameTag(missingGame, base)).toEqual({ text: "可下载", tone: "ink2" });
    expect(mopoGameTag(depMissingGame, base)).toEqual({ text: "补依赖", tone: "accent" });
    expect(mopoGameHint(missingGame, base, "240x320")).toEqual({
      text: "确认键下载 仙剑问情 (240×320)",
      tone: "ink2",
    });

    const downloading = makeStatus({
      download: {
        active: true,
        mrpName: "wxjwq.mrp",
        title: "仙剑问情",
        currentFile: "wxjwq.mrp",
        completedFiles: 1,
        totalFiles: 2,
        resolution: "240×320",
        message: "下载 仙剑问情 (1/2): wxjwq.mrp",
        error: null,
      },
    });
    expect(mopoGameTag(missingGame, downloading)).toEqual({ text: "下载 1/2", tone: "accent" });
    expect(mopoGameHint(missingGame, downloading, "240x320")).toEqual({
      text: "下载 仙剑问情 (1/2): wxjwq.mrp",
      tone: "accent",
    });
  });
});
