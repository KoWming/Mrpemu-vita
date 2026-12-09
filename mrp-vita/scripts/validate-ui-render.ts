/** Real PocketJS Rust/WASM renderer + compiled production Solid bundle (V34).
 * Explicit bridge fixture supplies deterministic native states, never pixels.
 * bun mrp-vita/scripts/validate-ui-render.ts [--wasm=/path/pocketjs_wasm.wasm] [--catalog=/path/catalog.json] [--out=/path/evidence]
 * Build UI first with bun mrp-vita/scripts/build-ui.ts.
 */
import { mkdirSync } from "node:fs";
import { resolve } from "node:path";
import { createHash } from "node:crypto";
import { createWasmUi } from "../../pocketjs/hosts/web/wasm-ops.js";
import { encodePNG } from "../../pocketjs/tools/png.ts";
import { BTN } from "../../pocketjs/contracts/spec/spec.ts";
import type { Command, EmulatorSettings, Game, HostState, StoreQueryResult } from "../ui/src/contract.ts";

const root = resolve(import.meta.dir, "../..");
const wasmPath = process.argv.find(v => v.startsWith("--wasm="))?.slice(7)
  ?? resolve(root, ".work-data/legacy-tmp/mrp-vita-ui-wasm-target/wasm32-unknown-unknown/release/pocketjs_wasm.wasm");
const out = resolve(root, process.argv.find(v => v.startsWith("--out="))?.slice(6)
  ?? ".work-data/tmp/v34-wasm-check");
mkdirSync(out, { recursive: true });

const ui = await createWasmUi(await Bun.file(wasmPath).arrayBuffer(), { rasterDensity: 2 });
const g = globalThis as any;

let host: HostState = { phase: "idle", gameId: null, error: null };
const catalogPath = process.argv.find(v => v.startsWith("--catalog="))?.slice(10);
let games: Game[] = catalogPath
  ? await Bun.file(catalogPath).json()
  : [
      "泡泡堂", "俄罗斯方块", "仙剑奇侠传", "超级玛丽", "斗地主",
      "魂斗罗", "贪吃蛇", "中国象棋", "雷电", "冒险岛",
    ].map((title, i) => ({
      id: `game-${i + 1}.mrp`,
      title,
      metadata: {
        appId: 1000 + i,
        version: 42,
        vendor: "测试供应商",
        description: "这是一段用于验证 V34 应用详情与封面流展示的描述。".repeat(3),
        fileName: `sample-${i + 1}.mrp`,
        fileSize: 123456 + i * 2048,
      },
    }));

const storeItems = [
  { id: "store-1", title: "傲世奇侠传", vendor: "斯凯", filename: "ao-shi.mrp", sizeText: "482.0 KB", screen: "240x320", description: "经典仙侠角色扮演 MRP 应用。", downloadUrl: "https://example.com/1.mrp" },
  { id: "store-2", title: "泡泡堂", vendor: "冒泡", filename: "sample-1.mrp", sizeText: "120.6 KB", screen: "240x320", description: "已安装测试条目，用于验证“打开”幽灵按钮平滑圆弧。", downloadUrl: "https://example.com/2.mrp" },
  { id: "store-3", title: "雷霆战机", vendor: "飞流", filename: "ltzj.mrp", sizeText: "215.2 KB", screen: "240x320", description: "竖屏飞行射击经典作品。", downloadUrl: "https://example.com/3.mrp" },
  { id: "store-4", title: "三国群英传", vendor: "斯凯", filename: "sgqyz.mrp", sizeText: "368.4 KB", screen: "240x320", description: "策略战棋三国名作。", downloadUrl: "https://example.com/4.mrp" },
  { id: "store-5", title: "口袋妖怪红", vendor: "冒泡", filename: "kdyg.mrp", sizeText: "512.0 KB", screen: "240x320", description: "经典掌机冒险移植。", downloadUrl: "https://example.com/5.mrp" },
  { id: "store-6", title: "合金弹头", vendor: "飞流", filename: "hjdt.mrp", sizeText: "409.5 KB", screen: "240x320", description: "横版动作射击经典。", downloadUrl: "https://example.com/6.mrp" },
  { id: "store-7", title: "热血足球", vendor: "斯凯", filename: "rxzq.mrp", sizeText: "256.8 KB", screen: "240x320", description: "经典像素足球对战。", downloadUrl: "https://example.com/7.mrp" },
  { id: "store-8", title: "暗黑破坏神", vendor: "冒泡", filename: "ahphs.mrp", sizeText: "498.2 KB", screen: "240x320", description: "地牢刷宝动作冒险。", downloadUrl: "https://example.com/8.mrp" },
  { id: "store-9", title: "幻想三国志", vendor: "斯凯", filename: "hxsgz.mrp", sizeText: "421.1 KB", screen: "240x320", description: "第二页验证条目一。", downloadUrl: "https://example.com/9.mrp" },
  { id: "store-10", title: "轩辕剑外传", vendor: "冒泡", filename: "xyjwz.mrp", sizeText: "465.3 KB", screen: "240x320", description: "第二页验证条目二。", downloadUrl: "https://example.com/10.mrp" },
  { id: "store-11", title: "炎龙骑士团", vendor: "飞流", filename: "ylqst.mrp", sizeText: "390.0 KB", screen: "240x320", description: "第二页验证条目三。", downloadUrl: "https://example.com/11.mrp" },
  { id: "store-12", title: "最终幻想外传", vendor: "斯凯", filename: "zzhx.mrp", sizeText: "530.7 KB", screen: "240x320", description: "列表末项验证条目。", downloadUrl: "https://example.com/12.mrp" },
];

let mockSettings: EmulatorSettings = {
  backend: "skymrp",
  language: "zh",
  soundEnabled: true,
  soundVolume: 80,
  audioPlayer: "tinysynth",
  theme: "ceramic",
  resolution: "240x320",
  zoom: "auto",
  rotation: 0,
  filter: "linear",
  showFps: true,
  pureWings: false,
  speed: "1x",
  heapSize: 4096,
  jit: true,
  keypadSide: "normal",
  btnCross: 18,
  btnCircle: 20,
  btnSquare: 17,
  btnTriangle: 5,
  btnShoulders: "1_3",
  gallerySort: "default",
  recentGames: ["sample-6.mrp", "sample-2.mrp"],
};

let pureKeys = false;
let wingPressMask = 0;
const commands: Command[] = [];
let catalogReads = 0;
let stateReads = 0;

function makeBridge() {
  return {
    apiVersion: 1,
    listGames: () => {
      catalogReads++;
      return games.map(game => ({ ...game }));
    },
    getState: () => {
      stateReads++;
      return { ...host };
    },
    command: (command: Command) => {
      commands.push(command);
      return { ...host };
    },
    getSettings: () => ({ ...mockSettings }),
    saveSettings: (s: EmulatorSettings) => {
      mockSettings = { ...s };
      return { ok: true };
    },
    getPureKeys: () => pureKeys,
    setPureKeys: (open: boolean) => {
      pureKeys = open;
      return pureKeys;
    },
    getWingPressMask: () => wingPressMask,
    getFps: () => 60,
    fetchStore: ({ source, page = 1, pageSize = 8 }: { source: string; search?: string; page?: number; pageSize?: number }): StoreQueryResult => ({
      source,
      items: storeItems.slice((page - 1) * pageSize, page * pageSize),
      total: storeItems.length,
      page,
      pageSize,
      totalPages: Math.max(1, Math.ceil(storeItems.length / pageSize)),
    }),
    downloadGame: () => ({ ok: true, fileName: "dl.mrp" }),
    deleteGame: () => ({ ok: true }),
    renameGame: () => ({ ok: true }),
    testAudio: () => ({ ok: true }),
  };
}

g.mrp = makeBridge();
g.ui = ui.ops;
g.__pak = await Bun.file(resolve(root, "mrp-vita/.pocket-build/ui/mrp-vita-ui.pak")).arrayBuffer();
const js = await Bun.file(resolve(root, "mrp-vita/.pocket-build/ui/mrp-vita-ui.js")).text();
(0, eval)(js);
if (typeof g.frame !== "function") throw new Error("production bundle did not mount");

const step = (mask = 0) => { g.frame(mask); ui.tick(); };
const tree = (id = 1): any => {
  const n = ui.inspectNode(id);
  if (!n) return null;
  return { id, ...n, children: n.children.map(tree) };
};
const flat = (n: any): any[] => (n ? [n, ...n.children.flatMap(flat)] : []);
const assert = (ok: unknown, message: string) => { if (!ok) throw new Error(message); };
const findText = (text: string) => flat(tree()).find(n => n.text === text);
const findTextIncludes = (part: string) => flat(tree()).find(n => typeof n.text === "string" && n.text.includes(part));
const focusedText = () => flat(tree(ui.focused())).map(n => n.text).filter(Boolean).join(" ");

type Box = { x: number; y: number; w: number; h: number };
const viewport: Box = { x: 0, y: 0, w: 480, h: 272 };

const nodeBox = (id: number): Box | null => {
  ui.ops.debugInspect(id);
  try {
    ui.render();
    const xy = ui.ops.debugRectXY();
    const wh = ui.ops.debugRectWH();
    if (xy === -1 || wh === -1) return null;
    return { x: (xy << 16) >> 16, y: xy >> 16, w: wh & 65535, h: wh >>> 16 };
  } finally {
    ui.ops.debugInspect(0);
  }
};

const within = (a: Box | null, b: Box) =>
  !!a && a.w > 0 && a.h > 0 && a.x >= b.x && a.y >= b.y && a.x + a.w <= b.x + b.w && a.y + a.h <= b.y + b.h;

const touchPoint = (x: number, y: number) => {
  const px = Math.max(0, Math.min(479, Math.round(x)));
  const py = Math.max(0, Math.min(271, Math.round(y)));
  const packed = ((py << 9) | px) >>> 0;
  g.frame(0, 0, [packed]);
  ui.tick();
  g.frame(0, 0, []);
  ui.tick();
  step();
};

const touchSwipe = (x: number, y0: number, y1: number, frames = 8) => {
  const px = Math.max(0, Math.min(479, Math.round(x)));
  for (let i = 0; i <= frames; i++) {
    const py = Math.max(0, Math.min(271, Math.round(y0 + ((y1 - y0) * i) / frames)));
    const packed = ((py << 9) | px) >>> 0;
    g.frame(0, 0, [packed]);
    ui.tick();
  }
  g.frame(0, 0, []);
  ui.tick();
  step();
};

const touchText = (text: string) => {
  const nodes = flat(tree());
  const candidates = nodes.filter(n => n.text === text);
  assert(candidates.length > 0, `missing touch target text: ${text}`);
  let box: Box | null = null;
  for (const n of candidates) {
    const parent = nodes.find(item => item.children.some((child: any) => child.id === n.id));
    const candBox = nodeBox(parent?.id ?? n.id) ?? nodeBox(n.id);
    if (candBox && candBox.w > 0 && candBox.h > 0) {
      box = candBox;
      break;
    }
  }
  assert(box && box.w > 0 && box.h > 0, `text target has invalid box: ${text}`);
  const px = Math.floor(box!.x + box!.w / 2);
  const py = Math.floor(box!.y + box!.h / 2);
  const packed = ((py << 9) | px) >>> 0;
  g.frame(0, 0, [packed]);
  ui.tick();
  g.frame(0, 0, []);
  ui.tick();
  step();
};

const evidence: any[] = [];
async function capture(name: string) {
  step();
  const pixels = ui.renderPremultiplied ? ui.renderPremultiplied(1).slice() : ui.render().slice();
  await Bun.write(resolve(out, name + ".png"), encodePNG(pixels, 480, 272));
  const snapshot = tree();
  await Bun.write(resolve(out, name + ".json"), JSON.stringify(snapshot, null, 2));
  evidence.push({ name, phase: host.phase, focus: focusedText(), sha256: createHash("sha256").update(pixels).digest("hex") });
  return pixels;
}

async function capture2x(name: string) {
  step();
  const pixels = ui.renderPremultiplied ? ui.renderPremultiplied(2).slice() : ui.render().slice();
  const scale = ui.renderPremultiplied ? 2 : 1;
  await Bun.write(resolve(out, name + ".png"), encodePNG(pixels, 480 * scale, 272 * scale));
  return pixels;
}

function assertFlatCanvasStrip(name: string, pixels: Uint8Array, expectedRgb: [number, number, number]) {
  for (let y = 40; y <= 230; y += 5) {
    const o = (y * 480 + 4) * 4;
    const dr = Math.abs(pixels[o] - expectedRgb[0]);
    const dg = Math.abs(pixels[o + 1] - expectedRgb[1]);
    const db = Math.abs(pixels[o + 2] - expectedRgb[2]);
    assert(dr <= 2 && dg <= 2 && db <= 2,
      `${name}: non-flat canvas at (4,${y}) got rgb(${pixels[o]},${pixels[o + 1]},${pixels[o + 2]}), expected rgb(${expectedRgb.join(",")})`);
  }
}

const press = (mask: number) => { step(mask); step(); };

function assertAllVisibleTextInsideViewport(name: string) {
  const nodes = flat(tree());
  const parents = new Map<number, any>();
  for (const node of nodes) for (const child of node.children) parents.set(child.id, node);
  for (const node of nodes) {
    if (!node.text) continue;
    const hostNode = parents.get(node.id)?.type === 1 ? parents.get(node.id) : node;
    const bx = nodeBox(hostNode.id);
    if (!bx || bx.w === 0 || bx.h === 0) continue;
    assert(within(bx, viewport) || bx.x < 0 || bx.x + bx.w > 480
      ? within(bx, { x: -40, y: 0, w: 560, h: 272 })
      : within(bx, viewport),
      `${name}: text "${node.text}" out of bounds: ${JSON.stringify(bx)}`);
  }
}

function assertAllImagesUnstretched(name: string) {
  const nodes = flat(tree());
  let count = 0;
  for (const node of nodes) {
    if (node.type !== 2) continue;
    const bx = nodeBox(node.id);
    if (!bx || bx.w === 0 || bx.h === 0) continue;
    count++;
    const valid = (bx.w === 16 && bx.h === 16) || (bx.w === 32 && bx.h === 16);
    assert(valid, `${name}: Image node ${node.id} was stretched/squished to ${bx.w}x${bx.h} (expected 16x16 or 32x16)`);
  }
  assert(count > 0, `${name}: expected at least one rendered Image node`);
}

// 1. Ceramic Gallery (ring carousel)
step();
await capture("01-gallery-ceramic");
await capture2x("01-gallery-ceramic-2x");
assert(findText("Mrpemu") || findText("Mrpemu-vita"), "header must display Mrpemu title");
assert(findText("游戏库") && findText("索引") && findText("商店") && findText("设置"), "gallery Dock must render 4 discs");
assert(findText("泡泡堂"), "first hero card title must be 泡泡堂");
assert(findText("01 / 10"), "gallery counter must show 01 / 10");
assert(findText("10") && findText("09") && findText("08"), "ring gallery at first game must display descending last games (10, 09, 08) on the left");
assert(findText("冒险岛") && findText("雷电"), "ring gallery left side cards must render trailing game titles");
assertAllVisibleTextInsideViewport("01-gallery-ceramic");
assertAllImagesUnstretched("01-gallery-ceramic");

press(BTN.LEFT);
assert(findText("10 / 10"), "BTN.LEFT from first game must wrap to last game (10 / 10)");
assert(findText("01") && findText("02") && findText("03"), "last game's right side must wrap to the first games");
await capture2x("01b-gallery-last-2x");
touchText("泡泡堂");
assert(findText("01 / 10"), "touching the wrapped first card must select the first game");
touchText("冒险岛");
assert(findText("10 / 10"), "touching the wrapped last card must select the last game");
press(BTN.RIGHT);
assert(findText("01 / 10"), "BTN.RIGHT from last game must wrap back to first game (01 / 10)");
press(BTN.LTRIGGER);
assert(findText("06 / 10"), "L trigger from first game must wrap -5 to 06 / 10");
press(BTN.RTRIGGER);
assert(findText("01 / 10"), "R trigger from 06 / 10 must wrap +5 back to 01 / 10");

press(BTN.RIGHT);
assert(findText("02 / 10"), "BTN.RIGHT in Gallery must select second hero card");
for (let i = 0; i < 120; i++) step();
assert(commands.length === 0, "idle/navigation must never enqueue start");
press(BTN.LEFT);
assert(findText("01 / 10"), "BTN.LEFT in Gallery must return to first hero card");

// 1b. Gallery Up/Down focus switch to bottom Dock, Left/Right select, Cross(CIRCLE=confirm) enter
press(BTN.DOWN);
step();
assert(findText("进入"), "BTN.DOWN in Gallery must focus bottom dock and update footer to 进入");
await capture2x("01b-gallery-dock-grid-focus-2x");
press(BTN.RIGHT); // 索引
press(BTN.RIGHT); // 商店
press(BTN.RIGHT); // 设置
step();
await capture2x("01c-gallery-dock-settings-focus-2x");
press(BTN.CIRCLE); // physical Cross = confirm -> enters Settings!
step();
assert(findText("系统设置") && findText("画廊"), "Pressing confirm on focused 设置 dock item must open Settings with 画廊 tab");
touchText("画廊");
step();
assert(findText("筛选显示") && findText("最近游玩") && findText("名称顺序") && findText("名称逆序"), "画廊 settings tab must show all 4 sort modes");
await capture2x("01d-settings-gallery-tab-2x");
touchText("最近游玩");
step();
assert(mockSettings.gallerySort === "recent", `touching 最近游玩 must save recent sort, got ${mockSettings.gallerySort}`);
touchText("游戏库"); // return to Gallery
step();
assert(findText("魂斗罗"), "最近游玩 sort must place sample-6.mrp (魂斗罗) first in Gallery");
press(BTN.UP); // return focus to cards
step();
assert(findText("启动"), "BTN.UP in Gallery must return focus from dock back to game cards");
// Reset gallerySort back to default so subsequent checks see original sample order
touchText("设置");
step();
touchText("画廊");
step();
touchText("默认");
step();
assert(mockSettings.gallerySort === "default", `touching 默认 must restore default sort, got ${mockSettings.gallerySort}`);
touchText("游戏库");
step();
press(BTN.UP);
step();
assert(findText("泡泡堂") && findText("01 / 10"), "restoring 默认 sort must return 泡泡堂 to 01 / 10");

// 2. A-Z Index Modal + top-right 清除索引 button (Gallery + Grid)
press(BTN.SQUARE);
await capture("02-az-ceramic");
assert(findText("定位") && findText("关闭"), "Square must open A-Z Index modal");
touchText("P");
step();
assert(!findText("关闭"), "selecting a letter must close A-Z Index modal");
assert(findText("清除索引"), "filtered Gallery must show 清除索引 pill button");
assert(findText("01 / 1"), "filtering by P must narrow sample list to 泡泡堂 (01 / 1)");
await capture2x("02b-az-filtered-gallery-2x");
press(BTN.TRIANGLE);
step();
assert(findText("清除索引") && findText("1 款游戏"), "filtered Grid must show 清除索引 pill button alongside count");
await capture2x("02c-az-filtered-grid-2x");
touchText("清除索引");
step();
assert(!findText("清除索引") && findText("10 款游戏"), "touching 清除索引 must clear the A-Z filter");
press(BTN.CROSS);
step();
assert(findText("01 / 10"), "returning to Gallery after clearing filter must show full catalog");

// 3. Grid View (scrollbar + natural swipe scroll + D-pad + L/R)
press(BTN.TRIANGLE);
await capture("03-grid-ceramic");
await capture2x("03-grid-ceramic-2x");
assert(findText("画廊") && findText("启动"), "Triangle must toggle Grid view");
assert(findText("泡泡堂") && findText("中国象棋"), "8-row Grid sheet must show items 1..8");
assertAllImagesUnstretched("03-grid-ceramic");
// Swipe UP on Grid list body -> scrolls list DOWN toward later items (雷电 / 冒险岛)
touchSwipe(120, 196, 120, 10);
assert(findText("冒险岛"), "Swiping UP in Grid must scroll list DOWN to reveal 冒险岛");
// Swipe DOWN on Grid list body -> scrolls list UP back toward 泡泡堂
touchSwipe(120, 120, 196, 10);
assert(findText("泡泡堂"), "Swiping DOWN in Grid must scroll list UP back to 泡泡堂");
// Scrub right-side scrollbar to bottom -> jumps directly to last item 冒险岛
touchPoint(272, 212);
assert(findText("冒险岛"), "Scrubbing Grid scrollbar bottom must jump directly to 冒险岛");
await capture2x("03b-grid-scrolled-2x");
// Scrub right-side scrollbar back to top -> jumps directly back to 泡泡堂
touchPoint(272, 50);
assert(findText("泡泡堂"), "Scrubbing Grid scrollbar top must jump directly back to 泡泡堂");
press(BTN.DOWN);
assert(findText("俄罗斯方块"), "BTN.DOWN in Grid must select second row");
press(BTN.RTRIGGER);
assert(findText("冒险岛"), "R trigger in Grid must jump to page 2 showing 冒险岛");
press(BTN.LTRIGGER);
assert(findText("泡泡堂"), "L trigger in Grid must return to page 1");
press(BTN.CROSS);
assert(findText("游戏库") && findText("商店"), "Cross in Grid must return to Gallery");

// 4. Store View (scrollbar + natural swipe across pages + uninstalled "获取" & installed "打开")
touchText("商店");
step();
await capture("04-store-ceramic");
await capture2x("04-store-ceramic-2x");
assert(findText("在线资源") || findTextIncludes("商店") || findText("傲世奇侠传"), "Store view must render");
assertAllImagesUnstretched("04-store-ceramic");
// Swipe UP on Store list body -> scrolls list DOWN across page boundary to page 2 items
touchSwipe(120, 200, 96, 12);
assert(findText("最终幻想外传") || findText("炎龙骑士团") || findText("幻想三国志"), "Swiping UP in Store must scroll list DOWN across pages");
// Scrub Store scrollbar bottom -> jumps to last item 最终幻想外传
touchPoint(272, 212);
assert(findText("最终幻想外传"), "Scrubbing Store scrollbar bottom must jump to last item 最终幻想外传");
await capture2x("04c-store-scrolled-2x");
// Scrub Store scrollbar back to top -> jumps back to 傲世奇侠传
touchPoint(272, 50);
assert(findText("傲世奇侠传"), "Scrubbing Store scrollbar top must return to 傲世奇侠传");
press(BTN.DOWN);
await capture("04b-store-installed-ceramic");
await capture2x("04b-store-installed-ceramic-2x");
assert(findText("打开"), "Installed store item must show ghost 打开 button");
touchText("游戏库");
step();
assert(findText("索引") && findText("商店"), "Store Back button must return to Gallery");

// 5. Settings View -> switch theme Ceramic -> Silky -> Obsidian (regression check for flat matte themes)
press(BTN.SELECT);
step();
await capture("05-settings-ceramic");
assert(findText("声音") || findText("系统设置") || findText("声音输出"), "Select must open Settings");
assertAllImagesUnstretched("05-settings-ceramic");
{
  const nodes = flat(tree());
  const label = findText("声音输出");
  assert(label, "Settings must show 声音输出");
  const textParent = nodes.find(n => n.children.some((c: any) => c.id === label.id));
  const rowHighlight = nodes.find(n => n.children.some((c: any) => c.id === (textParent?.id ?? label.id)));
  const rbx = rowHighlight ? nodeBox(rowHighlight.id) : null;
  assert(rbx && rbx.h === 26, `Settings selected row highlight must be compact 26px tall, got ${JSON.stringify(rbx)}`);
}
touchText("画面");
step();
await capture("06-settings-display");
assert(findText("视觉材质") && findText("柔雾") && findText("曜石"), "Display settings tab must show theme choices");
assert(findText("画面滤镜") && findText("高清") && findText("液晶") && findText("复古") && findText("质感"), "Display settings tab must show all 5 official filter choices");
touchText("液晶");
step();
assert(mockSettings.filter === "lcd", `touching 液晶 in Display settings must save lcd filter, got ${mockSettings.filter}`);
touchText("无");
step();
assert(mockSettings.filter === "none", `touching 无 in Display settings must save none filter, got ${mockSettings.filter}`);
touchText("柔雾");
step();
assert(mockSettings.theme === "silky", `touching 柔雾 must save silky theme, got ${mockSettings.theme}`);
const silkySettingsPx = await capture("06b-settings-silky");
await capture2x("06b-settings-silky-2x");
assertFlatCanvasStrip("06b-settings-silky", silkySettingsPx, [0xe8, 0xee, 0xf5]);
touchText("曜石");
step();
assert(mockSettings.theme === "obsidian", `touching 曜石 must save obsidian theme, got ${mockSettings.theme}`);
const obsidianSettingsPx = await capture("06c-settings-obsidian");
await capture2x("06c-settings-obsidian-2x");
assertFlatCanvasStrip("06c-settings-obsidian", obsidianSettingsPx, [0x11, 0x13, 0x18]);
touchText("游戏库");
step();

// 6. Obsidian Gallery + Grid
await capture("07-gallery-obsidian");
assertAllImagesUnstretched("07-gallery-obsidian");
press(BTN.TRIANGLE);
await capture("08-grid-obsidian");
press(BTN.CROSS);

// 7. Loading & Running (Transparent center viewport + Pure Wings)
const startCount = commands.length;
touchText("泡泡堂");
press(BTN.START);
assert(commands.length === startCount + 1 && commands.at(-1)?.type === "start", "Start button must enqueue launch");
host = { phase: "loading", gameId: games[0].id, error: null };
await capture("09-loading");
assert(findText("正在启动游戏"), "Loading phase must display loading dialog");

host = { ...host, phase: "running" };
const runningNormal = await capture("10-running-normal");
assertAllImagesUnstretched("10-running-normal");
assert(ui.focused() === 0, "Running phase must have no UI focus");
const catalogBeforeRun = catalogReads;
const readsBefore = stateReads;
for (let i = 0; i < 600; i++) step();
assert(catalogReads === catalogBeforeRun, `Unchanged binding must not re-read catalog while running (${catalogReads} vs ${catalogBeforeRun})`);
assert(stateReads === readsBefore + 600, "600 running frames must poll host state every frame");
for (let y = 0; y < 272; y++) {
  for (let x = 138; x < 342; x++) {
    assert(runningNormal[(y * 480 + x) * 4 + 3] === 0, `Center game viewport opaque at (${x},${y})`);
  }
}
const cmdBefore = commands.length;
touchText("5");
assert(commands.length === cmdBefore, "Touching running virtual keypad must never dispatch UI command");

// Verify Key 5 tactile bar uses the active theme accent color (#ef5343 in Obsidian, #d93829 in Ceramic)
// and side-wing touch press feedback visibly changes pressed keys without breaking center viewport transparency.
{
  const ox = 393 + 17; // key 5 center dot X (insetL 393 + 15 + 2)
  const oy = 99 + 31;  // key 5 dot Y (insetT 99 + 31)
  const o = (oy * 480 + ox) * 4;
  assert(
    Math.abs(runningNormal[o] - 0xef) <= 3 && Math.abs(runningNormal[o + 1] - 0x53) <= 3 && Math.abs(runningNormal[o + 2] - 0x43) <= 3,
    `Obsidian key 5 dot must match theme accent #ef5343, got rgb(${runningNormal[o]},${runningNormal[o + 1]},${runningNormal[o + 2]})`,
  );
}
mockSettings.theme = "ceramic";
Bun.sleepSync(135);
const runningCeramic = await capture("10-running-ceramic");
await capture2x("10-running-ceramic-2x");
{
  const ox = 393 + 17;
  const oy = 99 + 31;
  const o = (oy * 480 + ox) * 4;
  assert(
    Math.abs(runningCeramic[o] - 0xd9) <= 3 && Math.abs(runningCeramic[o + 1] - 0x38) <= 3 && Math.abs(runningCeramic[o + 2] - 0x29) <= 3,
    `Ceramic key 5 dot must match theme accent #d93829, got rgb(${runningCeramic[o]},${runningCeramic[o + 1]},${runningCeramic[o + 2]})`,
  );
}
wingPressMask = (1 << 5) | (1 << 17) | (1 << 12) | (1 << 20) | (1 << 24);
const runningPressed = await capture("10b-running-pressed-ceramic");
await capture2x("10b-running-pressed-ceramic-2x");
{
  // Verify key 5 background shifted from white (#ffffff) to ceramic wingKeyActiveBg (#f8e2df)
  const o5 = ((99 + 5) * 480 + (393 + 5)) * 4;
  assert(
    Math.abs(runningPressed[o5] - 0xf8) <= 4 && Math.abs(runningPressed[o5 + 1] - 0xe2) <= 4 && Math.abs(runningPressed[o5 + 2] - 0xdf) <= 4,
    `Pressed key 5 must show ceramic active tint #f8e2df, got rgb(${runningPressed[o5]},${runningPressed[o5 + 1]},${runningPressed[o5 + 2]})`,
  );
  // Verify left softkey background shifted to ceramic active tint
  const os = ((61 + 5) * 480 + (10 + 5)) * 4;
  assert(
    Math.abs(runningPressed[os] - 0xf8) <= 4 && Math.abs(runningPressed[os + 1] - 0xe2) <= 4 && Math.abs(runningPressed[os + 2] - 0xdf) <= 4,
    `Pressed left softkey must show ceramic active tint #f8e2df, got rgb(${runningPressed[os]},${runningPressed[os + 1]},${runningPressed[os + 2]})`,
  );
}
wingPressMask = 0;
mockSettings.theme = "silky";
Bun.sleepSync(135);
const runningSilky = await capture("10c-running-silky");
await capture2x("10c-running-silky-2x");
{
  const ox = 393 + 17;
  const oy = 99 + 31;
  const o = (oy * 480 + ox) * 4;
  assert(
    Math.abs(runningSilky[o] - 0x1d) <= 3 && Math.abs(runningSilky[o + 1] - 0x63) <= 3 && Math.abs(runningSilky[o + 2] - 0xdc) <= 3,
    `Silky key 5 dot must match theme accent #1d63dc, got rgb(${runningSilky[o]},${runningSilky[o + 1]},${runningSilky[o + 2]})`,
  );
}
// A rapid multi-key press must also be visible in the blue theme. The native
// input/highlight timing is checked by wing_feedback's unit tests; this fixture
// checks the production UI's paint and the reversed keypad's actual positions.
wingPressMask = (1 << 5) | (1 << 14) | (1 << 25);
const silkyPressed = await capture("10d-running-pressed-silky");
{
  const o = ((99 + 5) * 480 + (393 + 5)) * 4;
  assert(Math.abs(silkyPressed[o] - 0xdb) <= 4 && Math.abs(silkyPressed[o + 1] - 0xe7) <= 4 && Math.abs(silkyPressed[o + 2] - 0xfa) <= 4,
    "Silky pressed keypad must use its own blue active tint");
}
wingPressMask = 0;
mockSettings.keypadSide = "reverse";
Bun.sleepSync(135);
const silkyReversed = await capture("10e-running-reversed-silky");
await capture2x("10e-running-reversed-silky-2x");
{
  const o = ((99 + 31) * 480 + (393 - 342 + 17)) * 4;
  assert(Math.abs(silkyReversed[o] - 0x1d) <= 3 && Math.abs(silkyReversed[o + 1] - 0x63) <= 3 && Math.abs(silkyReversed[o + 2] - 0xdc) <= 3,
    "Reversing the keypad must move key 5's accent dot with the key");
}
mockSettings.keypadSide = "normal";
mockSettings.theme = "obsidian";
Bun.sleepSync(135);

// Sync Pure Black Wings
mockSettings.pureWings = true;
pureKeys = false;
Bun.sleepSync(135);
const runningPure = await capture("11-running-pure-wings");
for (let y = 0; y < 272; y++) {
  for (let x = 138; x < 342; x++) {
    assert(runningPure[(y * 480 + x) * 4 + 3] === 0, `Pure wings center viewport opaque at (${x},${y})`);
  }
}
assert(findText("唤出按键"), "Pure Black Wings mode must show 唤出按键 button");

pureKeys = true;
Bun.sleepSync(135);
const runningPureKeys = await capture("12-running-pure-keys");
for (let y = 0; y < 272; y++) {
  for (let x = 138; x < 342; x++) {
    assert(runningPureKeys[(y * 480 + x) * 4 + 3] === 0, `Pure keys center viewport opaque at (${x},${y})`);
  }
}
assert(findText("收起按键") && findText("5"), "Pure keys mode must show keys and 收起按键 button");
wingPressMask = (1 << 5) | (1 << 14) | (1 << 25);
const purePressed = await capture("12b-running-pure-pressed");
await capture2x("12b-running-pure-pressed-2x");
{
  const o = ((99 + 5) * 480 + (393 + 5)) * 4;
  assert(Math.abs(purePressed[o] - 0x28) <= 3 && Math.abs(purePressed[o + 1] - 0x28) <= 3 && Math.abs(purePressed[o + 2] - 0x30) <= 3,
    "Pure wing keys must have their own visible pressed state");
  const dot = ((99 + 32) * 480 + (393 + 17)) * 4;
  assert(Math.abs(purePressed[dot] - 0xef) <= 3 && Math.abs(purePressed[dot + 1] - 0x53) <= 3 && Math.abs(purePressed[dot + 2] - 0x43) <= 3,
    "Key 5's dot must keep the selected theme accent even on a pure black wing");
}
wingPressMask = 0;
const pureReleased = await capture("12c-running-pure-released");
{
  const o = ((99 + 5) * 480 + (393 + 5)) * 4;
  assert(Math.abs(pureReleased[o] - 0x11) <= 3 && Math.abs(pureReleased[o + 1] - 0x11) <= 3 && Math.abs(pureReleased[o + 2] - 0x14) <= 3,
    "Releasing pure wing keys must restore their normal background");
}

// 8. Paused & Stop Confirm
host = { ...host, phase: "paused" };
await capture("13-paused");
assert(findText("游戏已暂停") && findText("纯净黑边") && findText("继续游戏") && findText("返回列表"),
  "Paused modal must render V34 quick toggles and resume/stop buttons");
assert(findText("滤镜") && findText("无") && findText("高清") && findText("液晶") && findText("复古") && findText("质感"),
  "Paused modal must render all 5 official filter pills");
touchText("复古");
step();
assert(mockSettings.filter === "retro", `touching 复古 in Paused modal must save retro filter, got ${mockSettings.filter}`);
press(BTN.RTRIGGER);
step();
assert(mockSettings.filter === "texture", `pressing R in Paused modal must step filter to texture, got ${mockSettings.filter}`);
press(BTN.LTRIGGER);
step();
assert(mockSettings.filter === "retro", `pressing L in Paused modal must step filter back to retro, got ${mockSettings.filter}`);
touchText("无");
step();
assert(mockSettings.filter === "none", `touching 无 in Paused modal must restore none filter, got ${mockSettings.filter}`);
step(BTN.CIRCLE);
step();
assert(commands.at(-1)?.type === "resume", "Confirm on Paused modal must enqueue resume");
assert(findText("继续游戏"), "Queued resume must remain paused until native phase changes");

host = { ...host, phase: "running" }; step();
host = { ...host, phase: "paused" }; step();
const stopBefore = commands.length;
touchText("返回列表");
await capture("14-stop-confirm");
assert(commands.length === stopBefore, "Opening Stop confirmation must not enqueue stop");
assert(findText("取消保留") && findText("确认结束"), "Stop confirmation must show 取消保留 and 确认结束");
press(BTN.CIRCLE);
assert(commands.length === stopBefore, "Default selection on Stop confirmation must cancel safely");
touchText("返回列表");
touchText("确认结束");
assert(commands.at(-1)?.type === "stop", "Confirming Stop must enqueue stop");

// 9. Silky theme Gallery, Error, Empty, Disconnected
mockSettings.theme = "silky";
mockSettings.pureWings = false;
host = { phase: "idle", gameId: null, error: null };
Bun.sleepSync(135);
step();
press(BTN.SELECT); step(); touchText("游戏库"); step();
await capture("15-gallery-silky");

host = { phase: "error", gameId: games[1].id, error: "文件读取失败" };
await capture("16-error");

host = { phase: "idle", gameId: null, error: null };
games = [];
const readsBeforeEmpty = catalogReads;
g.mrp = makeBridge();
await capture("17-empty");
assert(catalogReads === readsBeforeEmpty + 1, `New binding must re-read catalog once, got ${catalogReads}`);

g.mrp = undefined;
await capture("18-disconnected");

await Bun.write(resolve(out, "receipt.json"), JSON.stringify({
  renderer: "PocketJS Rust/WASM software renderer",
  bridge: "explicit V34 test fixture",
  bundleSha256: createHash("sha256").update(js).digest("hex"),
  evidence,
  commands,
  cacheCheck: { catalogReads, stateReads, stableRunningFrames: 600 },
}, null, 2));

console.log(`PASS: V34 real-render screenshots (${evidence.length} captures), transparent guest window [138,342), themes (ceramic/obsidian/silky), pure wings/keys, and paused toggles -> ${out}`);
