import { createSignal, For, Show, type JSX } from "solid-js";
import { Text, View } from "@pocketjs/framework/components";
import { createGesture } from "@pocketjs/framework/gesture";
import type { EmulatorSettings } from "./contract.ts";
import { UiIcon } from "./Icons.tsx";
import { MenuIcon } from "./MenuIcon.tsx";
import { V34Canvas, V34Footer, V34SubHeader, V34Switch } from "./UiChrome.tsx";
import { canonicalGallerySort, GALLERY_SORT_OPTIONS } from "./gallery-sort.ts";
import { canonicalScreenFilter, SCREEN_FILTER_OPTIONS, stepScreenFilter } from "./screen-filter.ts";
import { canonicalThemeId, getTheme, type ThemeColors } from "./theme.ts";

function SegControl<T extends string | number>(props: {
  options: readonly { label: string; value: T }[];
  current: T;
  onSelect: (val: T) => void;
  theme: ThemeColors;
}) {
  return (
    <View
      class="flex-row items-center gap-[2]"
      style={{ radius: 7, paddingT: 2, paddingB: 2, paddingL: 2, paddingR: 2, bgColor: props.theme.wellBg }}
    >
      <For each={props.options}>
        {opt => {
          const active = () => props.current === opt.value;
          const activeBg = () => (props.theme.isDark ? props.theme.accent : props.theme.btnBg);
          const activeText = () => (props.theme.isDark ? "#ffffff" : props.theme.ink);
          return (
            <View
              focusable
              onPress={() => props.onSelect(opt.value)}
              class="items-center justify-center"
              style={{
                height: 17,
                paddingL: props.options.length >= 5 ? 6 : 7,
                paddingR: props.options.length >= 5 ? 6 : 7,
                radius: 5,
                bgColor: active() ? activeBg() : "#00000000",
              }}
            >
              <Text class="text-xs" style={{ textColor: active() ? activeText() : props.theme.ink2 }}>
                {opt.label}
              </Text>
            </View>
          );
        }}
      </For>
    </View>
  );
}

export const DEFAULT_SETTINGS: EmulatorSettings = {
  soundEnabled: true,
  soundVolume: 100,
  audioPlayer: "tinysynth",
  theme: "obsidian",
  resolution: "auto",
  zoom: "auto",
  rotation: 0,
  filter: "none",
  showFps: false,
  pureWings: false,
  speed: "1",
  heapSize: 8192,
  jit: true,
  keypadSide: "normal",
  btnCross: 18,
  btnCircle: 20,
  btnSquare: 17,
  btnTriangle: 5,
  btnShoulders: "1_3",
  gallerySort: "default",
  recentGames: [],
};

function readStoredSettings(): EmulatorSettings {
  if (globalThis.mrp?.getSettings) {
    try {
      const s = globalThis.mrp.getSettings();
      if (s && typeof s === "object") return { ...DEFAULT_SETTINGS, ...s };
    } catch {}
  }
  return { ...DEFAULT_SETTINGS };
}

export interface SettingsViewProps {
  settings?: EmulatorSettings;
  onSave?: (settings: EmulatorSettings) => void;
  onClose: () => void;
  onFrame?: (cb: (buttons: number) => void) => void;
}

function getCrossLabel(val: number): string {
  switch (val) {
    case 18: return "右软键 (返回)";
    case 20: return "确认键 (中键)";
    case 5: return "数字 5 (攻击)";
    case 17: return "左软键 (菜单)";
    case 1: return "数字 1";
    case 3: return "数字 3";
    case 10: return "星号 (*)";
    case 11: return "井号 (#)";
    default: return `按键 ${val}`;
  }
}

function getCircleLabel(val: number): string {
  switch (val) {
    case 20: return "确认键 (中键)";
    case 18: return "右软键 (返回)";
    case 5: return "数字 5 (攻击)";
    case 17: return "左软键 (菜单)";
    case 1: return "数字 1";
    case 3: return "数字 3";
    case 10: return "星号 (*)";
    case 11: return "井号 (#)";
    default: return `按键 ${val}`;
  }
}

function getSquareLabel(val: number): string {
  switch (val) {
    case 17: return "左软键 (菜单)";
    case 5: return "数字 5 (攻击)";
    case 1: return "数字 1";
    case 20: return "确认键 (中键)";
    case 18: return "右软键 (返回)";
    case 3: return "数字 3";
    case 10: return "星号 (*)";
    case 11: return "井号 (#)";
    default: return `按键 ${val}`;
  }
}

function getTriangleLabel(val: number): string {
  switch (val) {
    case 5: return "数字 5 (攻击)";
    case 18: return "右软键 (返回)";
    case 17: return "左软键 (菜单)";
    case 20: return "确认键 (中键)";
    case 10: return "星号 (*)";
    case 11: return "井号 (#)";
    case 1: return "数字 1";
    case 3: return "数字 3";
    default: return `按键 ${val}`;
  }
}

function getShouldersLabel(val: string): string {
  switch (val) {
    case "softkeys": return "左软键 / 右软键";
    case "star_hash": return "* 键 / # 键";
    case "4_6": return "4 键 / 6 键";
    default: return "1 键 / 3 键";
  }
}

interface DropdownItem { value: number | string; label: string }
interface DropdownConfig {
  field: "btnCross" | "btnCircle" | "btnSquare" | "btnTriangle" | "btnShoulders";
  title: string;
  options: DropdownItem[];
}

const DROPDOWNS: Record<string, DropdownConfig> = {
  btnCross: {
    field: "btnCross",
    title: "实体 × 键映射",
    options: [
      { value: 18, label: "右软键 (返回·默认)" },
      { value: 20, label: "确认键 (中键)" },
      { value: 5, label: "数字 5 (攻击)" },
      { value: 17, label: "左软键 (菜单)" },
      { value: 1, label: "数字 1" },
      { value: 3, label: "数字 3" },
      { value: 10, label: "星号 (*)" },
      { value: 11, label: "井号 (#)" },
    ],
  },
  btnCircle: {
    field: "btnCircle",
    title: "实体 ○ 键映射",
    options: [
      { value: 20, label: "确认键 (中键·默认)" },
      { value: 18, label: "右软键 (返回)" },
      { value: 5, label: "数字 5 (攻击)" },
      { value: 17, label: "左软键 (菜单)" },
      { value: 1, label: "数字 1" },
      { value: 3, label: "数字 3" },
      { value: 10, label: "星号 (*)" },
      { value: 11, label: "井号 (#)" },
    ],
  },
  btnSquare: {
    field: "btnSquare",
    title: "实体 □ 键映射",
    options: [
      { value: 17, label: "左软键 (菜单·默认)" },
      { value: 5, label: "数字 5 (攻击)" },
      { value: 1, label: "数字 1" },
      { value: 20, label: "确认键 (中键)" },
      { value: 18, label: "右软键 (返回)" },
      { value: 3, label: "数字 3" },
      { value: 10, label: "星号 (*)" },
      { value: 11, label: "井号 (#)" },
    ],
  },
  btnTriangle: {
    field: "btnTriangle",
    title: "实体 △ 键映射",
    options: [
      { value: 5, label: "数字 5 (攻击·默认)" },
      { value: 18, label: "右软键 (返回)" },
      { value: 17, label: "左软键 (菜单)" },
      { value: 20, label: "确认键 (中键)" },
      { value: 10, label: "星号 (*)" },
      { value: 11, label: "井号 (#)" },
      { value: 1, label: "数字 1" },
      { value: 3, label: "数字 3" },
    ],
  },
  btnShoulders: {
    field: "btnShoulders",
    title: "实体 L / R 肩键映射",
    options: [
      { value: "1_3", label: "1 键 / 3 键 (默认)" },
      { value: "softkeys", label: "左软键 / 右软键" },
      { value: "star_hash", label: "* 键 / # 键" },
      { value: "4_6", label: "4 键 / 6 键" },
    ],
  },
};

const VISIBLE_ROWS = 5;

export function SettingsView(props: SettingsViewProps) {
  const [activeTab, setActiveTab] = createSignal(0); // 0: 声音, 1: 画面, 2: 性能, 3: 按键
  const [selectedRow, setSelectedRow] = createSignal(0);
  const [tab1Scroll, setTab1Scroll] = createSignal(0);
  const [tab3Scroll, setTab3Scroll] = createSignal(0);
  const [activeDropdown, setActiveDropdown] = createSignal<DropdownConfig | null>(null);
  const [settings, setSettings] = createSignal<EmulatorSettings>(props.settings || readStoredSettings());
  const [savedHint, setSavedHint] = createSignal("");
  const th = () => getTheme(settings().theme);

  function save(newSettings?: EmulatorSettings) {
    const s = newSettings || settings();
    setSettings(s);
    props.onSave?.(s);
    if (globalThis.mrp?.saveSettings) {
      try {
        globalThis.mrp.saveSettings(s);
        setSavedHint("已保存");
        setTimeout(() => setSavedHint(""), 1200);
      } catch (e) {
        setSavedHint(`失败: ${e}`);
      }
    }
  }

  function applyField<K extends keyof EmulatorSettings>(key: K, value: EmulatorSettings[K]) {
    const s = { ...settings(), [key]: value };
    save(s);
    if (key === "soundVolume" || (key === "soundEnabled" && value === true)) playTestSound();
  }

  function playTestSound(autoEnable = false) {
    let reenabled = false;
    if (autoEnable && !settings().soundEnabled) {
      save({ ...settings(), soundEnabled: true });
      reenabled = true;
    }
    if (globalThis.mrp?.testAudio) {
      globalThis.mrp.testAudio();
      setSavedHint(reenabled ? "已开启声音 · 试听中" : "试听中...");
      setTimeout(() => setSavedHint(""), 1400);
    }
  }

  function resetToDefaults() {
    save({ ...DEFAULT_SETTINGS, recentGames: settings().recentGames ?? [] });
    setSavedHint("已恢复默认");
    setTimeout(() => setSavedHint(""), 1200);
  }

  function clearRecentGames() {
    const current = settings().recentGames ?? [];
    if (current.length === 0) return;
    save({ ...settings(), recentGames: [] });
    setSavedHint("已清空最近记录");
    setTimeout(() => setSavedHint(""), 1200);
  }

  const maxRowsForTab = (tab: number) => (tab === 0 ? 4 : tab === 1 ? 7 : tab === 2 ? 3 : tab === 3 ? 6 : 2);

  function updateSelectedRow(row: number) {
    setSelectedRow(row);
    if (activeTab() === 1) {
      if (row < tab1Scroll()) setTab1Scroll(row);
      else if (row >= tab1Scroll() + VISIBLE_ROWS) setTab1Scroll(row - VISIBLE_ROWS + 1);
    } else if (activeTab() === 3) {
      if (row < tab3Scroll()) setTab3Scroll(row);
      else if (row >= tab3Scroll() + VISIBLE_ROWS) setTab3Scroll(row - VISIBLE_ROWS + 1);
    }
  }

  const isTabScrollable = () => (activeTab() === 1 || activeTab() === 3) && !activeDropdown();
  const maxScroll = () => Math.max(0, maxRowsForTab(activeTab()) - VISIBLE_ROWS);
  const getTabScroll = () => (activeTab() === 1 ? tab1Scroll() : tab3Scroll());
  const setTabScroll = (val: number) => {
    const clamped = Math.max(0, Math.min(maxScroll(), val));
    if (activeTab() === 1) setTab1Scroll(clamped);
    else if (activeTab() === 3) setTab3Scroll(clamped);
    if (selectedRow() < clamped) setSelectedRow(clamped);
    else if (selectedRow() >= clamped + VISIBLE_ROWS) setSelectedRow(clamped + VISIBLE_ROWS - 1);
  };

  let dragRemainder = 0;
  createGesture({
    region: { rect: () => (isTabScrollable() ? { x: 112, y: 42, w: 352, h: 194 } : null) },
    axis: "y",
    onPanStart: () => { dragRemainder = 0; },
    onPanMove: contact => {
      if (!isTabScrollable()) return;
      dragRemainder += contact.fdy;
      const steps = Math.trunc(dragRemainder / 32);
      if (!steps) return;
      dragRemainder -= steps * 32;
      setTabScroll(getTabScroll() - steps);
    },
    onPanEnd: () => { dragRemainder = 0; },
    onCancel: () => { dragRemainder = 0; },
  });

  const cats = ["声音", "画面", "性能", "按键", "画廊"];
  const openTime = Date.now();
  // Seed prevButtons on the first frame so buttons still held while opening
  // Settings never fire a phantom press on Row 0 (声音输出).
  let prevButtons = -1;
  if (props.onFrame) {
    props.onFrame(buttons => {
      if (prevButtons < 0) {
        prevButtons = buttons;
        return;
      }
      const pressed = buttons & ~prevButtons;
      prevButtons = buttons;
      if (!pressed) return;

      if (activeDropdown()) {
        if (pressed & 0x4000 || pressed & 0x2000) setActiveDropdown(null);
        return;
      }
      if (pressed & 0x0100) {
        setActiveTab((activeTab() + cats.length - 1) % cats.length);
        setSelectedRow(0); setTab1Scroll(0); setTab3Scroll(0);
        return;
      }
      if (pressed & 0x0200) {
        setActiveTab((activeTab() + 1) % cats.length);
        setSelectedRow(0); setTab1Scroll(0); setTab3Scroll(0);
        return;
      }
      if (pressed & 0x4000) {
        if (Date.now() - openTime < 300) return;
        save();
        props.onClose();
        return;
      }
      if (pressed & 0x1000) {
        if (Date.now() - openTime < 300) return;
        resetToDefaults();
        return;
      }
      if (pressed & 0x0010) {
        updateSelectedRow(Math.max(0, selectedRow() - 1));
        return;
      }
      if (pressed & 0x0040) {
        updateSelectedRow(Math.min(maxRowsForTab(activeTab()) - 1, selectedRow() + 1));
        return;
      }
      if (pressed & 0x0080) { stepSetting(activeTab(), selectedRow(), -1); return; }
      if (pressed & 0x0020) { stepSetting(activeTab(), selectedRow(), 1); return; }
      if (pressed & 0x2000 || pressed & 0x0008) {
        if (Date.now() - openTime < 250) return;
        if (activeTab() === 3) {
          if (selectedRow() === 0) {
            applyField("keypadSide", settings().keypadSide === "normal" ? "reverse" : "normal");
          } else if (selectedRow() === 1) setActiveDropdown(DROPDOWNS.btnCross);
          else if (selectedRow() === 2) setActiveDropdown(DROPDOWNS.btnCircle);
          else if (selectedRow() === 3) setActiveDropdown(DROPDOWNS.btnSquare);
          else if (selectedRow() === 4) setActiveDropdown(DROPDOWNS.btnTriangle);
          else if (selectedRow() === 5) setActiveDropdown(DROPDOWNS.btnShoulders);
        } else {
          stepSetting(activeTab(), selectedRow(), 1);
        }
      }
    });
  }

  function stepSetting(tab: number, row: number, dir: number) {
    const s = { ...settings() };
    if (tab === 0) {
      if (row === 0) s.soundEnabled = !s.soundEnabled;
      else if (row === 1) {
        const vols = [100, 80, 50, 0];
        const i = vols.indexOf(s.soundVolume);
        s.soundVolume = vols[((i >= 0 ? i : 0) + dir + vols.length) % vols.length];
      } else if (row === 2) {
        s.audioPlayer = s.audioPlayer === "tinysynth" ? "simple" : "tinysynth";
      } else if (row === 3) {
        playTestSound(true);
        return;
      }
    } else if (tab === 1) {
      if (row === 0) {
        const themes = ["ceramic", "silky", "obsidian"] as const;
        const cur = canonicalThemeId(s.theme);
        const i = themes.indexOf(cur);
        s.theme = themes[(i + dir + themes.length) % themes.length];
      } else if (row === 1) {
        s.pureWings = !s.pureWings;
      } else if (row === 2) {
        s.filter = stepScreenFilter(s.filter, dir);
      } else if (row === 3) {
        const zooms = ["auto", "1", "fit"];
        const i = zooms.indexOf(s.zoom);
        s.zoom = zooms[((i >= 0 ? i : 0) + dir + zooms.length) % zooms.length];
      } else if (row === 4) {
        s.showFps = !s.showFps;
      } else if (row === 5) {
        s.rotation = (s.rotation + dir + 4) % 4;
      } else if (row === 6) {
        const res = ["auto", "240x320", "320x240", "320x480", "176x220"];
        const i = res.indexOf(s.resolution);
        s.resolution = res[((i >= 0 ? i : 0) + dir + res.length) % res.length];
      }
    } else if (tab === 2) {
      if (row === 0) s.jit = s.jit === false;
      else if (row === 1) {
        const speeds = ["0.5", "1", "1.5", "2"];
        const i = speeds.indexOf(s.speed);
        s.speed = speeds[((i >= 0 ? i : 1) + dir + speeds.length) % speeds.length];
      } else if (row === 2) {
        const heaps = [4096, 8192, 16384];
        const i = heaps.indexOf(s.heapSize);
        s.heapSize = heaps[((i >= 0 ? i : 1) + dir + heaps.length) % heaps.length];
      }
    } else if (tab === 3) {
      if (row === 0) {
        s.keypadSide = s.keypadSide === "normal" ? "reverse" : "normal";
      } else if (row === 1) {
        const opts = [18, 20, 5, 17, 1, 3, 10, 11];
        s.btnCross = opts[(Math.max(0, opts.indexOf(s.btnCross)) + dir + opts.length) % opts.length];
      } else if (row === 2) {
        const opts = [20, 18, 5, 17, 1, 3, 10, 11];
        s.btnCircle = opts[(Math.max(0, opts.indexOf(s.btnCircle)) + dir + opts.length) % opts.length];
      } else if (row === 3) {
        const opts = [17, 5, 1, 20, 18, 3, 10, 11];
        s.btnSquare = opts[(Math.max(0, opts.indexOf(s.btnSquare)) + dir + opts.length) % opts.length];
      } else if (row === 4) {
        const opts = [5, 18, 17, 20, 10, 11, 1, 3];
        s.btnTriangle = opts[(Math.max(0, opts.indexOf(s.btnTriangle)) + dir + opts.length) % opts.length];
      } else if (row === 5) {
        const opts = ["1_3", "softkeys", "star_hash", "4_6"];
        s.btnShoulders = opts[(Math.max(0, opts.indexOf(s.btnShoulders)) + dir + opts.length) % opts.length];
      }
    } else if (tab === 4) {
      if (row === 0) {
        const cur = canonicalGallerySort(s.gallerySort);
        const i = GALLERY_SORT_OPTIONS.findIndex(o => o.value === cur);
        s.gallerySort = GALLERY_SORT_OPTIONS[((i >= 0 ? i : 0) + dir + GALLERY_SORT_OPTIONS.length) % GALLERY_SORT_OPTIONS.length].value;
      } else if (row === 1) {
        clearRecentGames();
        return;
      }
    }
    save(s);
    if (tab === 0 && row === 1) playTestSound();
  }

  const SetRow = (rowProps: { idx: number; label: string; last?: boolean; children: JSX.Element }) => {
    const active = () => selectedRow() === rowProps.idx;
    return (
      <View class="flex-col" style={{ width: 324, height: 37 }}>
        <View class="flex-col justify-center" style={{ width: 324, height: 36 }}>
          <View
            class="flex-row items-center justify-between"
            style={{
              width: 324,
              height: 26,
              paddingL: 6,
              paddingR: 6,
              radius: 6,
              bgColor: active() ? th().accentSoft : "#00000000",
            }}
          >
            <Text class="text-xs" style={{ textColor: active() ? th().accent : th().ink }}>
              {rowProps.label}
            </Text>
            <View>{rowProps.children}</View>
          </View>
        </View>
        <Show when={!rowProps.last}>
          <View style={{ width: 324, height: 1, bgColor: th().hairline }} />
        </Show>
      </View>
    );
  };

  const tab0Rows: (() => JSX.Element)[] = [
    () => (
      <SetRow idx={0} label="声音输出">
        <View class="flex-row items-center gap-[6]">
          <Text class="text-2xs" style={{ textColor: settings().soundEnabled ? th().ok : th().ink3 }}>
            {settings().soundEnabled ? "已开启" : "已关闭"}
          </Text>
          <V34Switch theme={th()} value={settings().soundEnabled} onToggle={() => { setSelectedRow(0); applyField("soundEnabled", !settings().soundEnabled); }} />
        </View>
      </SetRow>
    ),
    () => (
      <SetRow idx={1} label="主音量">
        <SegControl
          theme={th()}
          current={settings().soundVolume}
          onSelect={v => { setSelectedRow(1); applyField("soundVolume", v); }}
          options={[{ label: "50%", value: 50 }, { label: "80%", value: 80 }, { label: "100%", value: 100 }, { label: "静音", value: 0 }]}
        />
      </SetRow>
    ),
    () => (
      <SetRow idx={2} label="合成引擎">
        <SegControl
          theme={th()}
          current={settings().audioPlayer}
          onSelect={v => { setSelectedRow(2); applyField("audioPlayer", v); }}
          options={[{ label: "TinySynth", value: "tinysynth" }, { label: "轻量方波", value: "simple" }]}
        />
      </SetRow>
    ),
    () => (
      <SetRow idx={3} label="试听测试" last>
        <View
          focusable
          onPress={() => { setSelectedRow(3); playTestSound(true); }}
          class="flex-row items-center justify-center border gap-[3]"
          style={{ height: 22, paddingL: 10, paddingR: 12, radius: 999, bgColor: th().btnBg, borderColor: th().cardBorder }}
        >
          <UiIcon kind="ico-note" theme={th().id} box={12} />
          <Text class="text-xs" style={{ textColor: th().ink }}>试听</Text>
        </View>
      </SetRow>
    ),
  ];

  const tab1Rows: ((last: boolean) => JSX.Element)[] = [
    last => (
      <SetRow idx={0} label="视觉材质" last={last}>
        <SegControl
          theme={th()}
          current={canonicalThemeId(settings().theme)}
          onSelect={v => { setSelectedRow(0); applyField("theme", v); }}
          options={[{ label: "瓷白", value: "ceramic" }, { label: "柔雾", value: "silky" }, { label: "曜石", value: "obsidian" }]}
        />
      </SetRow>
    ),
    last => (
      <SetRow idx={1} label="运行侧翼" last={last}>
        <SegControl
          theme={th()}
          current={settings().pureWings ? "pure" : "full"}
          onSelect={v => { setSelectedRow(1); applyField("pureWings", v === "pure"); }}
          options={[{ label: "完整", value: "full" }, { label: "纯净黑边", value: "pure" }]}
        />
      </SetRow>
    ),
    last => (
      <SetRow idx={2} label="画面滤镜" last={last}>
        <SegControl
          theme={th()}
          current={canonicalScreenFilter(settings().filter)}
          onSelect={v => { setSelectedRow(2); applyField("filter", v); }}
          options={SCREEN_FILTER_OPTIONS}
        />
      </SetRow>
    ),
    last => (
      <SetRow idx={3} label="画面缩放" last={last}>
        <SegControl
          theme={th()}
          current={settings().zoom}
          onSelect={v => { setSelectedRow(3); applyField("zoom", v); }}
          options={[{ label: "自适应", value: "auto" }, { label: "1×", value: "1" }, { label: "填充", value: "fit" }]}
        />
      </SetRow>
    ),
    last => (
      <SetRow idx={4} label="显示 FPS" last={last}>
        <V34Switch theme={th()} value={settings().showFps} onToggle={() => { setSelectedRow(4); applyField("showFps", !settings().showFps); }} />
      </SetRow>
    ),
    last => (
      <SetRow idx={5} label="屏幕旋转" last={last}>
        <SegControl
          theme={th()}
          current={settings().rotation}
          onSelect={v => { setSelectedRow(5); applyField("rotation", v); }}
          options={[{ label: "0°", value: 0 }, { label: "90°", value: 1 }, { label: "180°", value: 2 }, { label: "270°", value: 3 }]}
        />
      </SetRow>
    ),
    last => (
      <SetRow idx={6} label="原始尺寸" last={last}>
        <SegControl
          theme={th()}
          current={settings().resolution}
          onSelect={v => { setSelectedRow(6); applyField("resolution", v); }}
          options={[{ label: "自动", value: "auto" }, { label: "240×320", value: "240x320" }, { label: "320×240", value: "320x240" }, { label: "320×480", value: "320x480" }]}
        />
      </SetRow>
    ),
  ];

  const tab2Rows: (() => JSX.Element)[] = [
    () => (
      <SetRow idx={0} label="ARM JIT 加速">
        <V34Switch theme={th()} value={settings().jit !== false} onToggle={() => { setSelectedRow(0); applyField("jit", settings().jit === false); }} />
      </SetRow>
    ),
    () => (
      <SetRow idx={1} label="运行倍速">
        <SegControl
          theme={th()}
          current={settings().speed}
          onSelect={v => { setSelectedRow(1); applyField("speed", v); }}
          options={[{ label: "0.5×", value: "0.5" }, { label: "1.0×", value: "1" }, { label: "1.5×", value: "1.5" }, { label: "2.0×", value: "2" }]}
        />
      </SetRow>
    ),
    () => (
      <SetRow idx={2} label="内存堆大小" last>
        <SegControl
          theme={th()}
          current={settings().heapSize}
          onSelect={v => { setSelectedRow(2); applyField("heapSize", v); }}
          options={[{ label: "4M", value: 4096 }, { label: "8M", value: 8192 }, { label: "16M", value: 16384 }]}
        />
      </SetRow>
    ),
  ];

  const DropdownPill = (p: { label: string; icon?: "cross" | "circle" | "square" | "triangle" | "shoulder"; onOpen: () => void }) => (
    <View
      focusable
      onPress={p.onOpen}
      class="flex-row items-center gap-[5]"
      style={{ height: 22, paddingL: 8, paddingR: 8, radius: 6, bgColor: th().wellBg, borderWidth: 1, borderColor: th().cardBorder }}
    >
      <Show when={p.icon}><MenuIcon name={p.icon!} /></Show>
      <Text class="text-xs" style={{ textColor: th().ink2 }}>{p.label}</Text>
    </View>
  );

  const tab3Rows: ((last: boolean) => JSX.Element)[] = [
    last => (
      <SetRow idx={0} label="侧翼左右反转" last={last}>
        <V34Switch theme={th()} value={settings().keypadSide === "reverse"} onToggle={() => { setSelectedRow(0); applyField("keypadSide", settings().keypadSide === "normal" ? "reverse" : "normal"); }} />
      </SetRow>
    ),
    last => (
      <SetRow idx={1} label="实体 × 键映射" last={last}>
        <DropdownPill icon="cross" label={getCrossLabel(settings().btnCross)} onOpen={() => { setSelectedRow(1); setActiveDropdown(DROPDOWNS.btnCross); }} />
      </SetRow>
    ),
    last => (
      <SetRow idx={2} label="实体 ○ 键映射" last={last}>
        <DropdownPill icon="circle" label={getCircleLabel(settings().btnCircle)} onOpen={() => { setSelectedRow(2); setActiveDropdown(DROPDOWNS.btnCircle); }} />
      </SetRow>
    ),
    last => (
      <SetRow idx={3} label="实体 □ 键映射" last={last}>
        <DropdownPill icon="square" label={getSquareLabel(settings().btnSquare)} onOpen={() => { setSelectedRow(3); setActiveDropdown(DROPDOWNS.btnSquare); }} />
      </SetRow>
    ),
    last => (
      <SetRow idx={4} label="实体 △ 键映射" last={last}>
        <DropdownPill icon="triangle" label={getTriangleLabel(settings().btnTriangle)} onOpen={() => { setSelectedRow(4); setActiveDropdown(DROPDOWNS.btnTriangle); }} />
      </SetRow>
    ),
    last => (
      <SetRow idx={5} label="L / R 肩键" last={last}>
        <DropdownPill icon="shoulder" label={getShouldersLabel(settings().btnShoulders)} onOpen={() => { setSelectedRow(5); setActiveDropdown(DROPDOWNS.btnShoulders); }} />
      </SetRow>
    ),
  ];

  const tab4Rows: (() => JSX.Element)[] = [
    () => (
      <SetRow idx={0} label="筛选显示">
        <SegControl
          theme={th()}
          options={GALLERY_SORT_OPTIONS}
          current={canonicalGallerySort(settings().gallerySort)}
          onSelect={v => { setSelectedRow(0); applyField("gallerySort", v); }}
        />
      </SetRow>
    ),
    () => {
      const count = () => (settings().recentGames ?? []).length;
      return (
        <SetRow idx={1} label="最近游玩记录" last>
          <View class="flex-row items-center gap-[8]">
            <Text class="text-xs" style={{ textColor: th().ink3 }}>
              {count() > 0 ? `已记录 ${count()} 款` : "暂无记录"}
            </Text>
            <Show when={count() > 0}>
              <View
                focusable
                onPress={() => { setSelectedRow(1); clearRecentGames(); }}
                class="items-center justify-center"
                style={{
                  height: 18,
                  paddingL: 9,
                  paddingR: 9,
                  radius: 999,
                  bgColor: th().accentTileBg,
                  borderWidth: 1,
                  borderColor: th().accent,
                }}
              >
                <Text class="text-2xs text-center" style={{ textColor: th().accent }}>清空</Text>
              </View>
            </Show>
          </View>
        </SetRow>
      );
    },
  ];

  return (
    <V34Canvas theme={th()}>
      <V34SubHeader
        theme={th()}
        backLabel="游戏库"
        onBack={() => { save(); props.onClose(); }}
        title="系统设置"
        right={<Text class="text-xs" style={{ textColor: th().ok }}>{savedHint() || "自动保存"}</Text>}
      />

      {/* V34 左侧分类导航 + 右侧卡片 */}
      <View class="absolute flex-row gap-[14]" style={{ insetL: 16, insetT: 42, width: 448, height: 194 }}>
        <View class="flex-col gap-[4]" style={{ width: 82, paddingT: 2 }}>
          <For each={cats}>
            {(name, i) => {
              const active = () => activeTab() === i();
              return (
                <View
                  focusable
                  onPress={() => { setActiveTab(i()); setSelectedRow(0); setTab1Scroll(0); setTab3Scroll(0); }}
                  class={active() ? "flex-row items-center shadow" : "flex-row items-center"}
                  style={{
                    width: 82,
                    height: 28,
                    paddingL: 11,
                    paddingR: 11,
                    radius: 8,
                    bgColor: active() ? th().btnBg : "#00000000",
                    borderWidth: 1,
                    borderColor: active() ? th().cardBorder : "#00000000",
                  }}
                >
                  <Text class="text-xs" style={{ textColor: active() ? th().ink : th().ink3 }}>
                    {name}
                  </Text>
                </View>
              );
            }}
          </For>
        </View>

        <View
          class="flex-1 flex-col shadow-md"
          style={{
            height: 194,
            paddingT: 4,
            paddingB: 4,
            paddingL: 14,
            paddingR: 14,
            radius: 11,
            bgColor: th().cardBg,
            borderWidth: 1,
            borderColor: th().cardBorder,
          }}
        >
          <Show when={activeTab() === 0}>
            <For each={tab0Rows}>{renderRow => renderRow()}</For>
          </Show>
          <Show when={activeTab() === 1}>
            <For each={tab1Rows.slice(tab1Scroll(), tab1Scroll() + VISIBLE_ROWS)}>
              {(renderRow, i) => renderRow(i() === VISIBLE_ROWS - 1 || tab1Scroll() + i() === tab1Rows.length - 1)}
            </For>
          </Show>
          <Show when={activeTab() === 2}>
            <For each={tab2Rows}>{renderRow => renderRow()}</For>
          </Show>
          <Show when={activeTab() === 3}>
            <For each={tab3Rows.slice(tab3Scroll(), tab3Scroll() + VISIBLE_ROWS)}>
              {(renderRow, i) => renderRow(i() === VISIBLE_ROWS - 1 || tab3Scroll() + i() === tab3Rows.length - 1)}
            </For>
          </Show>
          <Show when={activeTab() === 4}>
            <For each={tab4Rows}>{renderRow => renderRow()}</For>
          </Show>
        </View>
      </View>

      <V34Footer
        theme={th()}
        left={[
          { icon: "direction", label: "调节" },
          { icon: "shoulder", label: "分类" },
        ]}
        right={[
          { icon: "triangle", label: "恢复默认", onPress: resetToDefaults },
          { icon: "circle", label: "返回", onPress: () => { save(); props.onClose(); } },
        ]}
      />

      {/* 下拉映射选择弹窗 */}
      <Show when={activeDropdown()}>
        {info => (
          <View
            class="absolute inset-0 items-center justify-center"
            style={{ width: 480, height: 272, bgColor: th().overlay }}
            focusable
            onPress={() => setActiveDropdown(null)}
          >
            <View
              class="flex-col p-3 gap-[8] shadow-lg"
              style={{ width: 316, radius: 14, bgColor: th().cardFocusBg, borderWidth: 1, borderColor: th().cardBorder }}
            >
              <View class="flex-row justify-between items-center" style={{ width: 290 }}>
                <Text class="text-xs" style={{ textColor: th().ink }}>{info().title}</Text>
                <View
                  focusable
                  onPress={() => setActiveDropdown(null)}
                  class="items-center justify-center border"
                  style={{ height: 20, paddingL: 8, paddingR: 8, radius: 999, bgColor: th().btnBg, borderColor: th().cardBorder }}
                >
                  <Text class="text-xs" style={{ textColor: th().ink2 }}>关闭</Text>
                </View>
              </View>
              <View style={{ width: 290, height: 1, bgColor: th().hairline }} />
              <View class="flex-row flex-wrap gap-[6]" style={{ width: 290 }}>
                <For each={info().options}>
                  {opt => {
                    const isSelected = () => opt.value === settings()[info().field];
                    return (
                      <View
                        focusable
                        onPress={() => { applyField(info().field, opt.value as any); setActiveDropdown(null); }}
                        class="flex-row items-center justify-between px-2"
                        style={{
                          width: 142,
                          height: 24,
                          radius: 6,
                          bgColor: isSelected() ? th().accentTileBg : th().wellBg,
                          borderWidth: 1,
                          borderColor: isSelected() ? th().accent : "#00000000",
                        }}
                      >
                        <Text class="text-xs" style={{ textColor: isSelected() ? th().accent : th().ink }}>
                          {opt.label}
                        </Text>
                      </View>
                    );
                  }}
                </For>
              </View>
            </View>
          </View>
        )}
      </Show>
    </V34Canvas>
  );
}
