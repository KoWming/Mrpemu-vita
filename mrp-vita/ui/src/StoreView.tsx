import { createEffect, createMemo, createSignal, For, Index, Show } from "solid-js";
import { Text, View } from "@pocketjs/framework/components";
import { onFrame } from "@pocketjs/framework/lifecycle";
import { createGesture } from "@pocketjs/framework/gesture";
import { createMenuRepeater } from "./menu-input.ts";
import type { Game, StoreItem } from "./contract.ts";
import { fitText, formatFileSize, wrapText } from "./presentation.ts";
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
import { ListScrollbar, V34Canvas, V34Footer, V34SubHeader } from "./UiChrome.tsx";
import { UiIcon } from "./Icons.tsx";
import { getTheme } from "./theme.ts";

const STORE_PAGE_SIZE = LIST_VISIBLE_ROWS;

function pad2(n: number): string {
  return n < 10 ? `0${n}` : `${n}`;
}

export function StoreView(props: {
  games: Game[];
  buttons: number;
  theme?: string;
  onClose: () => void;
  onLaunch: (gameId: string) => void;
  onRefreshLocal: () => void;
}) {
  const [activeTab, setActiveTab] = createSignal<number>(0); // 0: vmrp, 1: gddhy, 2: flymrp, 3: local
  const [onlineTotal, setOnlineTotal] = createSignal<number>(0);
  const [onlineLoaded, setOnlineLoaded] = createSignal<boolean>(false);
  const [onlineTop, setOnlineTop] = createSignal<number>(0);
  const [onlineCur, setOnlineCur] = createSignal<number>(0);
  const [onlineVersion, setOnlineVersion] = createSignal<number>(0);
  const [localTop, setLocalTop] = createSignal<number>(0);
  const [localIndex, setLocalIndex] = createSignal<number>(0);
  const [scrubbing, setScrubbing] = createSignal<boolean>(false);
  const [loading, setLoading] = createSignal<boolean>(false);
  const [statusMsg, setStatusMsg] = createSignal<string>("");
  const [deleteId, setDeleteId] = createSignal<string | null>(null);
  const [renameId, setRenameId] = createSignal<string | null>(null);
  const [renameInput, setRenameInput] = createSignal<string>("");
  const [downloadProgress, setDownloadProgress] = createSignal<number | null>(null);
  const th = () => getTheme(props.theme);

  const onlinePageCache = new Map<number, StoreItem[]>();
  const storeMomentum = createListMomentum();

  const sources = [
    { id: "vmrp", name: "VMRP" },
    { id: "gddhy", name: "GDDHY" },
    { id: "flymrp", name: "FLYMRP" },
    { id: "local", name: "本地" },
  ];

  const localWindowTop = createMemo(() => clampListWindow(localIndex(), localTop(), props.games.length, STORE_PAGE_SIZE));
  const localPage = () => Math.floor(localIndex() / STORE_PAGE_SIZE) + 1;
  const totalLocalPages = () => Math.max(1, Math.ceil(props.games.length / STORE_PAGE_SIZE));
  const visibleLocalGames = createMemo(() => {
    const start = localWindowTop();
    return props.games.slice(start, start + STORE_PAGE_SIZE);
  });

  const onlinePage = () => Math.floor(onlineCur() / STORE_PAGE_SIZE) + 1;
  const totalOnlinePages = () => Math.max(1, Math.ceil(onlineTotal() / STORE_PAGE_SIZE));

  function ensureOnlinePage(source: string, page: number): boolean {
    if (onlinePageCache.has(page)) return true;
    if (!globalThis.mrp?.fetchStore) return false;
    try {
      const res = globalThis.mrp.fetchStore({ source, page, pageSize: STORE_PAGE_SIZE });
      onlinePageCache.set(res.page, res.items || []);
      setOnlineTotal(res.total);
      setOnlineLoaded(true);
      setOnlineVersion(v => v + 1);
      return true;
    } catch (e: unknown) {
      setStatusMsg(`获取失败: ${e}`);
      return false;
    }
  }

  function ensureOnlineWindow(source: string, top: number) {
    const total = onlineTotal();
    if (total <= 0) return;
    const p1 = Math.floor(top / STORE_PAGE_SIZE) + 1;
    const endIdx = Math.min(total - 1, top + STORE_PAGE_SIZE - 1);
    const p2 = Math.floor(endIdx / STORE_PAGE_SIZE) + 1;
    ensureOnlinePage(source, p1);
    if (p2 !== p1) ensureOnlinePage(source, p2);
  }

  function loadStore(source: string, page = 1, resetCache = true) {
    storeMomentum.stop();
    if (!globalThis.mrp?.fetchStore) {
      setOnlineLoaded(false);
      setOnlineTotal(0);
      setStatusMsg("当前环境不支持在线商店");
      return;
    }
    if (resetCache) onlinePageCache.clear();
    setLoading(true);
    setStatusMsg("正在获取...");
    try {
      const res = globalThis.mrp.fetchStore({ source, page, pageSize: STORE_PAGE_SIZE });
      onlinePageCache.set(res.page, res.items || []);
      setOnlineTotal(res.total);
      setOnlineLoaded(true);
      const start = Math.max(0, (res.page - 1) * STORE_PAGE_SIZE);
      const nextTop = Math.min(start, Math.max(0, res.total - STORE_PAGE_SIZE));
      const nextCur = res.total > 0 ? Math.min(res.total - 1, start) : 0;
      setOnlineTop(nextTop);
      setOnlineCur(nextCur);
      setOnlineVersion(v => v + 1);
      ensureOnlineWindow(source, nextTop);
      setStatusMsg("");
    } catch (e: unknown) {
      setOnlineLoaded(false);
      setOnlineTotal(0);
      setStatusMsg(`获取失败: ${e}`);
    } finally {
      setLoading(false);
    }
  }

  createEffect(() => {
    const tab = activeTab();
    storeMomentum.stop();
    setScrubbing(false);
    if (tab < 3) {
      loadStore(sources[tab].id, 1, true);
    } else {
      props.onRefreshLocal();
      setLocalTop(0);
      setLocalIndex(0);
      setStatusMsg("");
    }
  });

  const visibleOnlineItems = createMemo<StoreItem[]>(() => {
    onlineVersion();
    const total = onlineTotal();
    if (total <= 0) return [];
    const top = onlineTop();
    const out: StoreItem[] = [];
    const end = Math.min(total, top + STORE_PAGE_SIZE);
    for (let idx = top; idx < end; idx++) {
      const p = Math.floor(idx / STORE_PAGE_SIZE) + 1;
      const pageItems = onlinePageCache.get(p);
      const item = pageItems?.[idx % STORE_PAGE_SIZE];
      if (item) out.push(item);
    }
    return out;
  });

  const currentOnlineItem = createMemo<StoreItem | undefined>(() => {
    const list = visibleOnlineItems();
    if (!list.length) return undefined;
    const rel = onlineCur() - onlineTop();
    return list[Math.max(0, Math.min(rel, list.length - 1))];
  });

  const currentLocalGame = createMemo<Game | undefined>(() => {
    const list = props.games;
    if (!list.length) return undefined;
    return list[Math.max(0, Math.min(localIndex(), list.length - 1))];
  });

  const installedIndex = createMemo(() => {
    const byFile = new Map<string, Game>();
    const byTitle = new Map<string, Game>();
    for (const g of props.games) {
      const fn = (g.metadata?.fileName || g.id).trim().toLowerCase();
      if (fn) {
        const slash = Math.max(fn.lastIndexOf("/"), fn.lastIndexOf("\\"));
        const base = slash >= 0 ? fn.slice(slash + 1) : fn;
        if (!byFile.has(base)) byFile.set(base, g);
        if (base.endsWith(".mrp")) {
          const stem = base.slice(0, -4);
          if (!byFile.has(stem)) byFile.set(stem, g);
        }
      }
      const title = g.title.trim().toLowerCase();
      if (title && !byTitle.has(title)) byTitle.set(title, g);
    }
    return { byFile, byTitle };
  });

  const isInstalled = (item: StoreItem): Game | undefined => {
    if (!props.games.length) return undefined;
    const { byFile, byTitle } = installedIndex();
    const itemFn = item.filename.trim().toLowerCase();
    if (itemFn) {
      const hit = byFile.get(itemFn) ?? (itemFn.endsWith(".mrp") ? byFile.get(itemFn.slice(0, -4)) : undefined);
      if (hit) return hit;
    }
    const itemTitle = item.title.trim().toLowerCase();
    return itemTitle ? byTitle.get(itemTitle) : undefined;
  };

  const currentInstalledGame = createMemo<Game | undefined>(() => {
    const item = currentOnlineItem();
    return item ? isInstalled(item) : undefined;
  });

  function downloadCurrent() {
    const item = currentOnlineItem();
    const downloadFn = globalThis.mrp?.downloadGame;
    if (!item || downloadProgress() !== null || !downloadFn) return;
    try {
      setDownloadProgress(20);
      setStatusMsg(`正在下载 ${fitText(item.title, 12)}...`);
      setTimeout(() => {
        setDownloadProgress(65);
        setTimeout(() => {
          try {
            const res = downloadFn({ url: item.downloadUrl, filename: item.filename });
            if (res && res.ok) {
              setDownloadProgress(100);
              setStatusMsg("下载完成，已加入游戏库");
              props.onRefreshLocal();
              setTimeout(() => setDownloadProgress(null), 1500);
            } else {
              setDownloadProgress(null);
              setStatusMsg("下载失败");
            }
          } catch (e: unknown) {
            setDownloadProgress(null);
            setStatusMsg(`下载出错: ${e}`);
          }
        }, 50);
      }, 50);
    } catch (e: unknown) {
      setDownloadProgress(null);
      setStatusMsg(`下载出错: ${e}`);
    }
  }

  function doDelete(id: string) {
    if (!globalThis.mrp?.deleteGame) return;
    try {
      globalThis.mrp.deleteGame({ id });
      setDeleteId(null);
      props.onRefreshLocal();
      setStatusMsg("已删除游戏");
    } catch (e: unknown) {
      setStatusMsg(`删除失败: ${e}`);
    }
  }

  function doRename() {
    const id = renameId();
    const newName = renameInput().trim();
    if (!id || !newName || !globalThis.mrp?.renameGame) return;
    try {
      globalThis.mrp.renameGame({ id, newName });
      setRenameId(null);
      props.onRefreshLocal();
      setStatusMsg("重命名成功");
    } catch (e: unknown) {
      setStatusMsg(`重命名失败: ${e}`);
    }
  }

  function setOnlinePos(nextTop: number, nextCur: number) {
    const total = onlineTotal();
    if (total <= 0) return;
    const clampedCur = Math.max(0, Math.min(total - 1, nextCur));
    const clampedTop = clampListWindow(clampedCur, nextTop, total, STORE_PAGE_SIZE);
    setOnlineTop(clampedTop);
    setOnlineCur(clampedCur);
    ensureOnlineWindow(sources[activeTab()].id, clampedTop);
  }

  function scrollStoreBy(delta: number) {
    if (!delta) return;
    if (activeTab() < 3) {
      const total = onlineTotal();
      if (total <= 0) return;
      const { top, index } = shiftListWindow(onlineTop(), onlineCur(), delta, total, STORE_PAGE_SIZE);
      setOnlinePos(top, index);
    } else {
      const total = props.games.length;
      if (total <= 0) return;
      const { top, index } = shiftListWindow(localWindowTop(), localIndex(), delta, total, STORE_PAGE_SIZE);
      setLocalTop(top);
      setLocalIndex(index);
    }
  }

  function scrubStoreY(y: number) {
    if (activeTab() < 3) {
      const total = onlineTotal();
      if (total <= 0) return;
      const thumbH = calcScrollThumb(LIST_TRACK_HEIGHT, total, STORE_PAGE_SIZE);
      const { top, index } = scrubListToY(y, LIST_TRACK_TOP_Y, LIST_TRACK_HEIGHT, thumbH, total, STORE_PAGE_SIZE);
      setOnlinePos(top, index);
    } else {
      const total = props.games.length;
      if (total <= 0) return;
      const thumbH = calcScrollThumb(LIST_TRACK_HEIGHT, total, STORE_PAGE_SIZE);
      const { top, index } = scrubListToY(y, LIST_TRACK_TOP_Y, LIST_TRACK_HEIGHT, thumbH, total, STORE_PAGE_SIZE);
      setLocalTop(top);
      setLocalIndex(index);
    }
  }

  function stepPage(delta: -1 | 1) {
    storeMomentum.stop();
    if (activeTab() < 3) {
      const total = onlineTotal();
      if (total <= 0) return;
      const nextPage = Math.max(1, Math.min(totalOnlinePages(), onlinePage() + delta));
      const targetIdx = Math.min(total - 1, (nextPage - 1) * STORE_PAGE_SIZE);
      const targetTop = Math.min(targetIdx, Math.max(0, total - STORE_PAGE_SIZE));
      setOnlinePos(targetTop, targetIdx);
    } else {
      const total = props.games.length;
      if (total <= 0) return;
      const nextPage = Math.max(1, Math.min(totalLocalPages(), localPage() + delta));
      const targetIdx = Math.min(total - 1, (nextPage - 1) * STORE_PAGE_SIZE);
      const targetTop = Math.min(targetIdx, Math.max(0, total - STORE_PAGE_SIZE));
      setLocalTop(targetTop);
      setLocalIndex(targetIdx);
    }
  }

  let dragRemainder = 0;
  // Natural touch swipe on the left list body: swipe UP -> scroll DOWN, swipe DOWN -> scroll UP
  createGesture({
    region: { rect: () => (!deleteId() && !renameId() ? { x: 16, y: 38, w: 249, h: 192 } : null) },
    axis: "y",
    panSlop: 6,
    onDown: () => { storeMomentum.stop(); },
    onPanStart: () => {
      storeMomentum.stop();
      dragRemainder = 0;
    },
    onPanMove: contact => {
      dragRemainder += contact.fdy;
      const { steps, remainder } = scrollSwipeSteps(dragRemainder, LIST_SWIPE_STEP_PX);
      dragRemainder = remainder;
      if (steps !== 0) scrollStoreBy(steps);
    },
    onPanEnd: contact => {
      dragRemainder = 0;
      const total = activeTab() < 3 ? onlineTotal() : props.games.length;
      storeMomentum.kick(contact.vy, total);
    },
    onCancel: () => {
      dragRemainder = 0;
      storeMomentum.stop();
    },
  });

  // Right-side scrollbar direct-jump & drag scrubbing
  createGesture({
    region: { rect: () => (!deleteId() && !renameId() ? { x: 265, y: 38, w: 18, h: 192 } : null) },
    axis: "y",
    panSlop: 1,
    onDown: contact => {
      storeMomentum.stop();
      setScrubbing(true);
      scrubStoreY(contact.y);
    },
    onPanMove: contact => { scrubStoreY(contact.y); },
    onTap: contact => {
      scrubStoreY(contact.y);
      setScrubbing(false);
    },
    onUp: () => { setScrubbing(false); },
    onPanEnd: () => { setScrubbing(false); },
    onCancel: () => { setScrubbing(false); },
  });

  const repeater = createMenuRepeater();
  let prevButtons = 0;
  onFrame(buttons => {
    const actions = repeater(buttons);
    const pressed = buttons & ~prevButtons;
    prevButtons = buttons;
    if (actions === 0 && pressed === 0) {
      if (!deleteId() && !renameId() && storeMomentum.active) {
        const delta = storeMomentum.step();
        if (delta !== 0) scrollStoreBy(delta);
      }
      return;
    }
    storeMomentum.stop();

    if (pressed & 0x0100) { setActiveTab((activeTab() + 3) % 4); return; }
    if (pressed & 0x0200) { setActiveTab((activeTab() + 1) % 4); return; }
    if (pressed & 0x4000) {
      if (deleteId()) { setDeleteId(null); return; }
      if (renameId()) { setRenameId(null); return; }
      props.onClose();
      return;
    }
    if (pressed & 0x8000) {
      if (activeTab() === 3) {
        const game = currentLocalGame();
        if (game) {
          setRenameId(game.id);
          setRenameInput(game.metadata?.fileName || game.title);
        }
      } else {
        setActiveTab(3);
      }
      return;
    }
    if (pressed & 0x1000) {
      if (activeTab() === 3) {
        const game = currentLocalGame();
        if (game) setDeleteId(game.id);
      } else {
        loadStore(sources[activeTab()].id, onlinePage(), true);
      }
      return;
    }
    if (actions & 0x0010) {
      if (activeTab() < 3) {
        if (onlineCur() > 0) setOnlinePos(onlineTop(), onlineCur() - 1);
      } else if (localIndex() > 0) {
        const nextIdx = localIndex() - 1;
        setLocalIndex(nextIdx);
        setLocalTop(clampListWindow(nextIdx, localWindowTop(), props.games.length, STORE_PAGE_SIZE));
      }
      return;
    }
    if (actions & 0x0040) {
      if (activeTab() < 3) {
        if (onlineCur() < onlineTotal() - 1) setOnlinePos(onlineTop(), onlineCur() + 1);
      } else if (localIndex() < props.games.length - 1) {
        const nextIdx = localIndex() + 1;
        setLocalIndex(nextIdx);
        setLocalTop(clampListWindow(nextIdx, localWindowTop(), props.games.length, STORE_PAGE_SIZE));
      }
      return;
    }
    if (actions & 0x0080) { stepPage(-1); return; }
    if (actions & 0x0020) { stepPage(1); return; }
    if (pressed & 0x2000 || pressed & 0x0008) {
      if (deleteId()) { doDelete(deleteId()!); return; }
      if (renameId()) { doRename(); return; }
      if (activeTab() < 3) {
        const installed = currentInstalledGame();
        if (installed) props.onLaunch(installed.id);
        else downloadCurrent();
      } else {
        const game = currentLocalGame();
        if (game) props.onLaunch(game.id);
      }
    }
  });

  const curOnline = () => currentOnlineItem();
  const curLocal = () => currentLocalGame();
  const globalOnlineIdx = () => onlineCur();

  const detailAction = () => {
    if (activeTab() < 3) {
      const installed = currentInstalledGame();
      if (installed) props.onLaunch(installed.id);
      else downloadCurrent();
    } else {
      const g = curLocal();
      if (g) props.onLaunch(g.id);
    }
  };

  return (
    <V34Canvas theme={th()}>
      <V34SubHeader
        theme={th()}
        backLabel="游戏库"
        onBack={props.onClose}
        center={
          <View class="flex-row items-center gap-[2]" style={{ radius: 7, paddingT: 2, paddingB: 2, paddingL: 2, paddingR: 2, bgColor: th().wellBg }}>
            <For each={sources}>
              {(src, i) => {
                const active = () => activeTab() === i();
                const activeBg = () => (th().isDark ? th().accent : th().btnBg);
                const activeInk = () => (th().isDark ? "#ffffff" : th().ink);
                return (
                  <View
                    focusable
                    onPress={() => setActiveTab(i())}
                    class="items-center justify-center"
                    style={{ height: 17, paddingL: 7, paddingR: 7, radius: 5, bgColor: active() ? activeBg() : "#00000000" }}
                  >
                    <Text class="text-2xs" style={{ textColor: active() ? activeInk() : th().ink2 }}>
                      {src.name}
                    </Text>
                  </View>
                );
              }}
            </For>
          </View>
        }
        right={
          <Text class="text-xs" style={{ textColor: th().ink3 }}>
            {activeTab() < 3
              ? onlineLoaded() ? `${onlineTotal()} 款` : "加载中"
              : `${props.games.length} 款`}
          </Text>
        }
      />

      {/* V34 商店双栏（左 8 行列表 + 右侧滚动条 + 右 176px 详情卡） */}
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
            bgColor: th().cardBg,
            borderWidth: 1,
            borderColor: th().cardBorder,
          }}
        >
          <Show when={activeTab() < 3}>
            <Show
              when={!loading() && visibleOnlineItems().length > 0}
              fallback={
                <View class="flex-1 items-center justify-center">
                  <Text class="text-xs" style={{ textColor: th().ink3 }}>{loading() ? "正在加载列表..." : statusMsg() || "暂无数据"}</Text>
                </View>
              }
            >
              <Index each={visibleOnlineItems()}>
                {(item, j) => {
                  const realIdx = () => onlineTop() + j;
                  const focused = () => onlineCur() === realIdx();
                  const prevFocused = () => onlineCur() === realIdx() - 1;
                  const installed = () => !!isInstalled(item());
                  const numWidth = () => (onlineTotal() >= 100 ? 24 : 16);
                  return (
                    <View
                      focusable
                      onPress={() => {
                        if (focused()) detailAction();
                        else setOnlinePos(onlineTop(), realIdx());
                      }}
                      class="relative flex-row items-center gap-[6]"
                      style={{
                        width: 242,
                        height: 22,
                        paddingL: 12,
                        paddingR: 6,
                        radius: 5,
                        bgColor: focused() ? th().accentSoft : "#00000000",
                      }}
                    >
                      <Show when={j > 0 && !focused() && !prevFocused()}>
                        <View class="absolute" style={{ insetL: 8, insetT: 0, width: 226, height: 1, bgColor: th().hairline }} />
                      </Show>
                      <Show when={focused()}>
                        <View class="absolute" style={{ insetL: 4, insetT: 9, width: 4, height: 4, radius: 999, bgColor: th().accent }} />
                      </Show>
                      <Text class="text-2xs" style={{ width: numWidth(), textColor: focused() ? th().accent : th().ink3 }}>{pad2(realIdx() + 1)}</Text>
                      <View class="flex-1 overflow-hidden">
                        <Text class="text-xs" style={{ textColor: focused() ? th().accent : th().ink }}>{fitText(item().title, 19)}</Text>
                      </View>
                      <Text class="text-2xs" style={{ textColor: installed() ? th().ok : th().ink3 }}>
                        {installed() ? "已安装" : item().sizeText}
                      </Text>
                    </View>
                  );
                }}
              </Index>
            </Show>
          </Show>

          <Show when={activeTab() === 3}>
            <Show
              when={visibleLocalGames().length > 0}
              fallback={
                <View class="flex-1 items-center justify-center">
                  <Text class="text-xs" style={{ textColor: th().ink3 }}>本地暂无游戏</Text>
                </View>
              }
            >
              <Index each={visibleLocalGames()}>
                {(game, j) => {
                  const realIdx = () => localWindowTop() + j;
                  const focused = () => localIndex() === realIdx();
                  const prevFocused = () => localIndex() === realIdx() - 1;
                  const numWidth = () => (props.games.length >= 100 ? 24 : 16);
                  return (
                    <View
                      focusable
                      onPress={() => {
                        if (focused()) props.onLaunch(game().id);
                        else {
                          setLocalIndex(realIdx());
                          setLocalTop(clampListWindow(realIdx(), localWindowTop(), props.games.length, STORE_PAGE_SIZE));
                        }
                      }}
                      class="relative flex-row items-center gap-[6]"
                      style={{
                        width: 242,
                        height: 22,
                        paddingL: 12,
                        paddingR: 6,
                        radius: 5,
                        bgColor: focused() ? th().accentSoft : "#00000000",
                      }}
                    >
                      <Show when={j > 0 && !focused() && !prevFocused()}>
                        <View class="absolute" style={{ insetL: 8, insetT: 0, width: 226, height: 1, bgColor: th().hairline }} />
                      </Show>
                      <Show when={focused()}>
                        <View class="absolute" style={{ insetL: 4, insetT: 9, width: 4, height: 4, radius: 999, bgColor: th().accent }} />
                      </Show>
                      <Text class="text-2xs" style={{ width: numWidth(), textColor: focused() ? th().accent : th().ink3 }}>{pad2(realIdx() + 1)}</Text>
                      <View class="flex-1 overflow-hidden">
                        <Text class="text-xs" style={{ textColor: focused() ? th().accent : th().ink }}>{fitText(game().title, 19)}</Text>
                      </View>
                      <Text class="text-2xs" style={{ textColor: th().ink3 }}>
                        {game().metadata?.fileSize ? formatFileSize(game().metadata!.fileSize) : ""}
                      </Text>
                    </View>
                  );
                }}
              </Index>
            </Show>
          </Show>

          <ListScrollbar
            theme={th()}
            total={activeTab() < 3 ? onlineTotal() : props.games.length}
            top={activeTab() < 3 ? onlineTop() : localWindowTop()}
            active={scrubbing()}
          />
        </View>

        {/* 右侧 176px 详情卡 */}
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
            bgColor: th().cardBg,
            borderWidth: 1,
            borderColor: th().cardBorder,
          }}
        >
          <Show when={activeTab() < 3}>
            <Show when={curOnline()} fallback={<Text class="text-xs" style={{ textColor: th().ink3 }}>未选择游戏</Text>}>
              {item => {
                const installed = () => !!currentInstalledGame();
                const pct = () => downloadProgress();
                return (
                  <View class="flex-1 flex-col justify-between" style={{ width: 152 }}>
                    <View class="flex-col">
                      <Text class="text-xs" style={{ textColor: th().ink3 }}>
                        {`${sources[activeTab()].name} · 第 ${pad2(globalOnlineIdx() + 1)} 款`}
                      </Text>
                      <View class="flex-col overflow-hidden" style={{ marginT: 6, height: 32 }}>
                        <For each={wrapText(item().title, 22).slice(0, 2)}>
                          {line => <Text class="text-xs" style={{ textColor: th().ink }}>{line}</Text>}
                        </For>
                      </View>
                      <Text class="text-xs" style={{ marginT: 4, textColor: th().ink2 }}>
                        {`${item().sizeText} · ${installed() ? "已安装" : "未安装"}`}
                      </Text>
                      <View style={{ marginT: 8, width: 152, height: 1, bgColor: th().hairline }} />
                      <View class="flex-col overflow-hidden" style={{ marginT: 6, height: 48 }}>
                        <For each={wrapText(
                          pct() !== null
                            ? `正在下载 ${pct()}%，完成后自动加入游戏库。`
                            : installed()
                            ? "已安装，可直接点击打开运行。"
                            : item().description || "获取后下载到 mythroad 目录。",
                          22,
                        ).slice(0, 3)}>
                          {line => <Text class="text-xs" style={{ textColor: th().ink2 }}>{line}</Text>}
                        </For>
                      </View>
                    </View>
                    <View
                      focusable={pct() === null}
                      onPress={() => { if (pct() === null) detailAction(); }}
                      class="items-center justify-center"
                      style={{
                        width: 152,
                        height: 24,
                        radius: 999,
                        bgColor: installed() ? th().cardBg : th().accent,
                        borderWidth: installed() ? 1 : 0,
                        borderColor: installed() ? th().accent : "#00000000",
                      }}
                    >
                      <Text class="text-xs" style={{ textColor: installed() ? th().accent : "#ffffff" }}>
                        {pct() !== null ? `${pct()}%` : installed() ? "打开" : "获取"}
                      </Text>
                    </View>
                  </View>
                );
              }}
            </Show>
          </Show>

          <Show when={activeTab() === 3}>
            <Show when={curLocal()} fallback={<Text class="text-xs" style={{ textColor: th().ink3 }}>暂无本地游戏</Text>}>
              {game => (
                <View class="flex-1 flex-col justify-between" style={{ width: 152 }}>
                  <View class="flex-col">
                    <Text class="text-xs" style={{ textColor: th().ink3 }}>
                      {`本地 · 第 ${pad2(localIndex() + 1)} 款`}
                    </Text>
                    <View class="flex-col overflow-hidden" style={{ marginT: 6, height: 32 }}>
                      <For each={wrapText(game().title, 22).slice(0, 2)}>
                        {line => <Text class="text-xs" style={{ textColor: th().ink }}>{line}</Text>}
                      </For>
                    </View>
                    <Text class="text-xs" style={{ marginT: 4, textColor: th().ink2 }}>
                      {(() => { const sz = game().metadata?.fileSize; return sz ? formatFileSize(sz) : "本地文件"; })()}
                    </Text>
                    <View style={{ marginT: 8, width: 152, height: 1, bgColor: th().hairline }} />
                    <View class="flex-col overflow-hidden" style={{ marginT: 6, height: 36 }}>
                      <For each={wrapText((() => { const v = game().metadata?.vendor; return v ? `厂商：${v}` : game().id; })(), 22).slice(0, 2)}>
                        {line => <Text class="text-xs" style={{ textColor: th().ink2 }}>{line}</Text>}
                      </For>
                    </View>
                  </View>
                  <View class="flex-col gap-[5]">
                    <View class="flex-row gap-[6]" style={{ width: 152 }}>
                      <View
                        focusable
                        onPress={() => { setRenameId(game().id); setRenameInput(game().metadata?.fileName || game().title); }}
                        class="flex-1 items-center justify-center border"
                        style={{ height: 20, radius: 999, bgColor: th().btnBg, borderColor: th().cardBorder }}
                      >
                        <Text class="text-xs" style={{ textColor: th().ink2 }}>重命名</Text>
                      </View>
                      <View
                        focusable
                        onPress={() => setDeleteId(game().id)}
                        class="flex-1 items-center justify-center border"
                        style={{ height: 20, radius: 999, bgColor: th().btnBg, borderColor: th().cardBorder }}
                      >
                        <Text class="text-xs" style={{ textColor: th().accent }}>删除</Text>
                      </View>
                    </View>
                    <View
                      focusable
                      onPress={() => props.onLaunch(game().id)}
                      class="items-center justify-center"
                      style={{ width: 152, height: 24, radius: 999, bgColor: th().accent }}
                    >
                      <Text class="text-xs" style={{ textColor: "#ffffff" }}>运行</Text>
                    </View>
                  </View>
                </View>
              )}
            </Show>
          </Show>
        </View>
      </View>

      {/* 底部翻页信息条 */}
      <View class="absolute flex-row items-center justify-between" style={{ insetL: 16, insetT: 233, width: 448, height: 13 }}>
        <Text class="text-xs" style={{ textColor: th().ink3 }}>
          {statusMsg() || (activeTab() < 3 ? `本地已安装 ${props.games.length} 款` : `本地共 ${props.games.length} 款游戏`)}
        </Text>
        <View class="flex-row items-center gap-[6]">
          <View focusable onPress={() => stepPage(-1)} class="items-center justify-center" style={{ width: 14, height: 13 }}>
            <UiIcon kind="ico-left" theme={th().id} box={10} />
          </View>
          <Text class="text-xs" style={{ textColor: th().ink3 }}>
            {activeTab() < 3
              ? `第 ${onlinePage()} / ${totalOnlinePages()} 页`
              : `第 ${localPage()} / ${totalLocalPages()} 页`}
          </Text>
          <View focusable onPress={() => stepPage(1)} class="items-center justify-center" style={{ width: 14, height: 13 }}>
            <UiIcon kind="ico-right" theme={th().id} box={10} />
          </View>
        </View>
      </View>

      <V34Footer
        theme={th()}
        left={[
          { icon: "direction", label: "选择" },
          { icon: "cross", label: activeTab() === 3 ? "运行" : currentInstalledGame() ? "启动" : "获取", onPress: detailAction },
        ]}
        right={[
          { icon: "shoulder", label: "切源", onPress: () => setActiveTab((activeTab() + 1) % 4) },
          {
            icon: "triangle",
            label: activeTab() === 3 ? "删除" : "刷新",
            onPress: () => {
              if (activeTab() === 3) {
                const g = curLocal();
                if (g) setDeleteId(g.id);
              } else {
                loadStore(sources[activeTab()].id, onlinePage(), true);
              }
            },
          },
          { icon: "circle", label: "返回", onPress: props.onClose },
        ]}
      />

      {/* 删除确认弹窗 */}
      <Show when={deleteId()}>
        <View
          class="absolute inset-0 items-center justify-center"
          style={{ width: 480, height: 272, bgColor: th().overlay }}
          focusable
          onPress={() => setDeleteId(null)}
        >
          <View
            class="flex-col p-4 justify-between shadow-lg"
            style={{ width: 276, height: 124, radius: 14, bgColor: th().cardFocusBg, borderWidth: 1, borderColor: th().cardBorder }}
          >
            <View class="flex-col gap-[4]">
              <Text class="text-xs" style={{ textColor: th().ink }}>确认删除该游戏文件？</Text>
              <Text class="text-xs" style={{ textColor: th().ink2 }}>此操作将永久移除文件，不可恢复。</Text>
            </View>
            <View class="flex-row gap-[8]" style={{ width: 244 }}>
              <View
                focusable
                onPress={() => setDeleteId(null)}
                class="flex-1 items-center justify-center border"
                style={{ height: 24, radius: 999, bgColor: th().btnBg, borderColor: th().cardBorder }}
              >
                <Text class="text-xs" style={{ textColor: th().ink }}>取消</Text>
              </View>
              <View
                focusable
                onPress={() => doDelete(deleteId()!)}
                class="flex-1 items-center justify-center"
                style={{ height: 24, radius: 999, bgColor: th().accent }}
              >
                <Text class="text-xs" style={{ textColor: "#ffffff" }}>确认删除</Text>
              </View>
            </View>
          </View>
        </View>
      </Show>

      {/* 重命名弹窗 */}
      <Show when={renameId()}>
        <View
          class="absolute inset-0 items-center justify-center"
          style={{ width: 480, height: 272, bgColor: th().overlay }}
          focusable
          onPress={() => setRenameId(null)}
        >
          <View
            class="flex-col p-4 justify-between shadow-lg"
            style={{ width: 296, height: 130, radius: 14, bgColor: th().cardFocusBg, borderWidth: 1, borderColor: th().cardBorder }}
          >
            <View class="flex-col gap-[6]">
              <Text class="text-xs" style={{ textColor: th().ink }}>修改文件名 (需包含 .mrp)</Text>
              <View class="px-2 py-1" style={{ radius: 6, bgColor: th().wellBg, borderWidth: 1, borderColor: th().cardBorder }}>
                <Text class="text-xs" style={{ textColor: th().accent }}>{renameInput()}</Text>
              </View>
            </View>
            <View class="flex-row gap-[8]" style={{ width: 264 }}>
              <View
                focusable
                onPress={() => setRenameId(null)}
                class="flex-1 items-center justify-center border"
                style={{ height: 24, radius: 999, bgColor: th().btnBg, borderColor: th().cardBorder }}
              >
                <Text class="text-xs" style={{ textColor: th().ink }}>取消</Text>
              </View>
              <View
                focusable
                onPress={doRename}
                class="flex-1 items-center justify-center"
                style={{ height: 24, radius: 999, bgColor: th().accent }}
              >
                <Text class="text-xs" style={{ textColor: "#ffffff" }}>确认修改</Text>
              </View>
            </View>
          </View>
        </View>
      </Show>
    </V34Canvas>
  );
}
