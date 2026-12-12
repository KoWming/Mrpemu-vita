# Mrpemu-vita 《冒泡 MRP 模拟器》 — PS Vita 原生中文移植版

<p align="center">
  <img src="docs/screenshots/livearea.png" width="820" alt="Mrpemu-vita PS Vita LiveArea 启动门页预览" />
</p>

<p align="center">
  <a href="https://github.com/KoWming/Mrpemu-vita/actions/workflows/release.yml"><img src="https://github.com/KoWming/Mrpemu-vita/actions/workflows/release.yml/badge.svg" alt="Build & Release PS Vita VPK" /></a>
  <a href="https://github.com/KoWming/Mrpemu-vita/releases/latest"><img src="https://img.shields.io/github/v/release/KoWming/Mrpemu-vita?label=Latest%20VPK&color=007ec6&fallback=v01.30" alt="Latest VPK" /></a>
  <img src="https://img.shields.io/badge/Platform-PS%20Vita%20(HENkaku%20%2F%20Vita3K)-007ec6?logo=playstationvita&logoColor=white" alt="Platform" />
  <img src="https://img.shields.io/badge/Title%20ID-MRPVITA01-2ea44f" alt="Title ID" />
  <br />
  <img src="https://img.shields.io/badge/%E5%8E%9F%E7%94%9F%E5%88%86%E8%BE%A8%E7%8E%87-960%C3%97544-007ec6" alt="原生分辨率 960×544" />
  <img src="https://img.shields.io/badge/%E6%B8%B2%E6%9F%93%E5%90%8E%E7%AB%AF-vita2d%20%2F%20SceGxm-007ec6" alt="渲染后端 vita2d / SceGxm" />
  <img src="https://img.shields.io/badge/%E6%A0%B8%E5%BF%83%E5%BC%95%E6%93%8E-SkyMRP%20%2B%20Cortex--A9%20JIT-0969da" alt="核心引擎 SkyMRP + Cortex-A9 JIT" />
  <img src="https://img.shields.io/badge/UI%20%E5%BC%95%E6%93%8E-PocketJS%20%2F%20QuickJS-e05d44" alt="UI 引擎 PocketJS / QuickJS" />
</p>

本项目为国产功能机经典 **Mythroad / SkyEngine（斯凯冒泡 `.mrp` 平台）** 模拟器的 PlayStation Vita 原生中文移植版。项目基于 Rust 原生宿主运行时（`skymrp-emu` 虚拟机内核 + `ARM Cortex-A9` 跨指令集原生 JIT + `vita2d` / `SceGxm` 硬件 `RGB565` 渲染管线 + `PocketJS` / `QuickJS` 预烘焙中文字形图集 UI + `48 kHz` 异步多复音音频引擎），实现了 PS Vita 掌机原生高分屏流畅运行、完整实体按键与触屏侧翼双模操控以及即装即玩体验。

## 移植与合规声明

> [!IMPORTANT]
> 1. **AI 辅助移植说明**：本项目从桌面/通用端向 PlayStation Vita 平台的架构移植、Cortex-A9 原生跨指令集 JIT 编译器、三核异步音视频管线、触控侧翼 UI 适配、音频合成器重构及自动化测试工作流均由 **AI 辅助开发完成**，并结合人工真机实测与工程复核持续迭代。
> 2. **不包含游戏资源本体**：**本代码仓库及 GitHub Releases 自动构建发布的 `.vpk` 安装包内均不包含任何 `.mrp` 游戏或应用本体，亦不捆绑第三方 Mythroad 系统点阵字库（`gb12.uc2` / `gb16.uc2`）**。请用户按下方说明部署运行数据包或自备合法 `.mrp` 文件。

---

## 界面与实机运行截图

以下截图均为 `960×544` PS Vita 原生物理分辨率下的真实 UI 渲染与模拟器运行画面：

| 01. 3D 环形画廊首页 | 02. 游戏库列表与详情页面 |
| :---: | :---: |
| ![3D环形画廊首页](docs/screenshots/01-gallery.png) | ![游戏库页面](docs/screenshots/02-library.png) |
| **03. 内置三源在线检索商店** | **04. 系统设置（音频 / 画面 / JIT / 按键）** |
| ![在线商店页面](docs/screenshots/03-store.png) | ![系统设置页面](docs/screenshots/04-settings.png) |
| **05. 游戏实机运行（含左右触控侧翼键盘）** | **06. 运行中快捷暂停菜单** |
| ![游戏实机运行界面](docs/screenshots/05-gameplay-running.png) | ![游戏暂停菜单](docs/screenshots/06-gameplay-paused.png) |

---

## 核心特性

- **ARM Cortex-A9 原生跨指令集 JIT 加速**：
  - 内置针对 PS Vita `SceKernel` JIT 共享可执行内存页机制定制的受限原生编译器，支持 **ARM32 与 Thumb 跨指令集（`BLX` / `BX`）单次突发直接链接执行**，搭配二级查表解释器无缝回退，兼顾高帧率与指令级兼容性。
- **PS Vita 三核硬件亲和度流水线**：
  - **Core 0**：`60 FPS` 原生 `960×544` UI 渲染与硬件 `RGB565`（`SceGxm` 零软件颜色转换）单场景纹理合成。
  - **Core 1**：独立 `mrp-core` 客体虚拟机线程，支持自动申请标准满频 `444 MHz ARM / 222 MHz Bus`。
  - **Core 2**：`48 kHz` 双缓冲硬件音频输出线程（`sceAudioOut`）与后台异步 MIDI/WAV 解码线程，音频合成零阻塞游戏帧。
- **定制多复音 MIDI 与多格式音频引擎**：
  - 支持 SMF Format 0/1 全局节奏映射、GM 第 10 通道专用打击乐合成、`CC7/CC11` 通道混音平衡、最长 `90s` 完整 BGM 缓存、`RIFF WAVE`（`8/16/24/32-bit PCM`、`IMA-ADPCM`、`MS-ADPCM`、`G.711 A-law/µ-law`）与透明 `gzip` 音频解包，内置消咔哒淡出与平滑软限幅器。
- **官方冒泡网游独立专区与 1:1 运行机制还原**：
  - 完整适配冒泡社区 HTTP + ESB 登录协议与 `mr_platEx` 官方扩展 ABI，支持在独立「冒泡网游」专区直连官服拉取 8 款经典冒泡网游（默认 `240×320`，可选 `320×480`）并自动补齐依赖包至 `mythroad/gwy/`，与普通单机画廊/游戏库互不干扰。
  - 网游会话自动隔离 `2 MiB` 堆空间与实时时钟，普通单机游戏仍走 JIT 原生快速时间桩零损耗；账号、密码、用户 ID 与昵称全部通过独立密钥 AEAD 加密保存至 `mopo_account.json`。
- **内置智能 T9 九宫格中文输入法**：
  - 内置离线 T9 拼音引擎，支持多音节连拼、简拼与词语联想，覆盖 `拼 / abc / ABC / 123` 四模式、实时闪烁光标与长按退格快删；游戏内聊天与冒泡登录输入直接复用内置九宫格键盘，无需拉起系统弹窗。
- **五款官方风格画面滤镜**：
  - 提供 **无 / 高清 / 液晶 / 复古 / 质感** 五种显示滤镜，支持在「系统设置」及「游戏已暂停」快捷弹窗中即时切换；「无」滤镜启用零拷贝帧缓存直通上传，「液晶」滤镜采用 1:1 物理视口 3×3 RGB 子像素点阵渲染。
- **高分屏 UI 与全功能掌机交互**：
  - 提供**白瓷（Ceramic）/ 柔雾（Silky）/ 曜石（Obsidian）**三套视觉主题、环形画廊与列表双视图、`A-Z` 拼音首字母快速索引。
  - 中央游戏视口支持直接触屏点击/滑动，左右两侧提供功能机实体键直觉映射与多点触控虚拟九宫格侧翼键盘（支持一键纯净黑边与左右手反转）。
- **完备的客体文件系统与 `c:/` 磁盘沙箱**：
  - 完整实现 Mythroad 相对路径、`dsm_gm` 包切换与跨盘符 `c:/` 持久化目录（自动隔离映射至 `mythroad/.disk/c_root`），保障多模块加载类大型 RPG 稳定运行。
- **内置三源在线目录浏览与下载**：
  - 内置离线压缩索引秒开，支持通过 PS Vita 原生 `libcurl + OpenSSL` 直连检索并下载公开归档资源至本地目录。

---

## PS Vita 安装与运行说明

### 1. 安装 VPK
1. 前往本仓库 [Releases](../../releases) 页面下载最新带版本号的安装包（如 `Mrpemu-vita-v01.30.vpk`）。
2. 将 `.vpk` 传输至已变革（HENkaku / Enso）的 PS Vita，使用 **VitaShell** 安装后桌面即出现 **Mrpemu** 气泡。

### 2. 部署 `data.zip` 运行数据包（必读）

- **运行数据包下载（夸克网盘）**：[https://pan.quark.cn/s/fe6704247c69?pwd=du5E](https://pan.quark.cn/s/fe6704247c69?pwd=du5E)（提取码：`du5E`）
- **一键部署方式**：下载后，**将 `data.zip` 数据文件解压至 `ux0:` 根目录下覆盖 `/data` 目录即可**（即自动就位 `ux0:/data/Mrpemu/...`）。

手动整理或新增游戏时的完整目录结构如下：

```text
ux0:/data/Mrpemu/
├── config.json                  # 自动生成的模拟器配置文件
├── mopo_account.json            # 加密保存的冒泡网游登录凭证（可选）
├── logs/                        # 运行诊断与性能日志目录
└── mythroad/                    # 游戏与客体系统根目录
    ├── system/
    │   ├── gb12.uc2             # 12px Unicode 点阵字库
    │   └── gb16.uc2             # 16px Unicode 点阵字库（绝大多数游戏渲染中文必需）
    ├── gwy/                     # 冒泡网游专属目录（通过「冒泡网游」专区自动下载管理）
    ├── .disk/
    │   └── c_root/              # 自动生成的客体 c:/ 盘持久化沙箱目录
    └── <你的游戏>.mrp           # 普通单机 .mrp 应用放在此目录下（也可在内置在线商店直接下载）
```

> [!NOTE]
> 部分功能机原生 `.mrp` 游戏依赖 `/mythroad/system/gb16.uc2`（`2,097,152` 字节）与 `gb12.uc2`（`1,179,630` 字节）渲染游戏内中文字体。解压覆盖上述 `data.zip` 后即可直接正常显示；若手动配置时遇到游戏内文字空白，请检查这两个字库是否位于 `ux0:/data/Mrpemu/mythroad/system/`。模拟器自身的菜单界面字库已内置于 VPK，不受此影响。

### 3. 按键映射与快捷操作

#### 大厅菜单界面
- **方向键 / 左摇杆**：切换卡片或列表项
- **`L` / `R` 肩键**：快速翻页（画廊快翻 5 项 / 列表整页翻页）
- **`×`（交叉键） / `START`**：确认 / 启动选中游戏
- **`○`（圆圈键）**：返回上一级
- **`△`（三角键）**：在「3D 环形画廊」与「紧凑列表」视图间切换
- **`□`（方块键）**：打开 `A-Z` 拼音首字母快速定位面板
- **`SELECT`**：快速进入系统设置

#### 游戏运行界面（可在「设置 -> 按键」自定义）
- **十字键 / 左摇杆**：功能机方向键（上 / 下 / 左 / 右）
- **`×` / `○` / `□` / `△`**：默认映射功能机 `确认(OK)` / `右软键(返回)` / `左软键(菜单)` / `数字键 5`（均可在设置中自由改键）
- **`L` / `R` 肩键**：默认映射数字键 `1` / `3`（可切换 `4/6`、`7/9`、`* / #`）
- **中央屏幕触控**：直接映射为功能机屏幕精准触摸点击与拖动
- **左右侧翼触控**：完整虚拟左/右软键、方向盘及 `0~9 / * / #` 九宫格数字键盘，支持点击底部按钮开启**纯净黑边**或**左右侧翼对调**；游戏唤起文字输入框时自动切换为内置智能 T9 拼音九宫格输入
- **`SELECT` 或左上角「菜单」**：暂停游戏并呼出快捷设置浮层（支持即时切换 **无 / 高清 / 液晶 / 复古 / 质感** 画面滤镜）
- **`L + R + △`（组合键）**：实时切换画面纹理滤镜（`像素点采样` / `双线性平滑`）
- **`L + R + □`（组合键）**：实时切换画面缩放模式（`等比适应` / `1x 整数像素` / `全屏铺满`）

---

## 仓库目录结构

```text
Mrpemu-vita/
├── .github/workflows/
│   ├── ci.yml                   # PR / 分支推送持续集成（无 ROM 审计 + 全量主机测试 + UI 校验）
│   └── release.yml              # 版本更新自动交叉编译并发布 Mrpemu-vita-v<VERSION>.vpk
├── docs/
│   └── screenshots/             # README 展示用 960×544 真实 UI 与模拟器运行截图
├── mrp-vita/                    # PS Vita 宿主工程主体
│   ├── src/                     # 会话管理、帧邮箱、画面滤镜、冒泡协议与加密存储、48kHz 音频合成/混音、配置与商店
│   ├── bridge/                  # QuickJS 原生桥接层（globalThis.mrp）与 .qbc 字节码编译器
│   ├── ui/                      # Solid + PocketJS 编写的 960×544 中文图形界面与内置图标/字体资产
│   ├── vita/                    # PS Vita 原生二进制入口（SceGxm 合成、SceAudioOut、线程亲和度）
│   ├── data/                    # CA 根证书束与离线商店目录元数据索引（不含任何 .mrp 本体）
│   ├── scripts/                 # UI 构建、Vita 编译、LiveArea 生成、VPK 打包与结构安全校验脚本
│   └── tests/                   # 宿主会话、音频重采样、触控与交互自动化测试
├── skymrp-emu/                  # 深度定制的 Mythroad / SkyEngine 核心库（ARM32 解释器 + Cortex-A9 JIT + T9 拼音与网络栈）
├── pocketjs/                    # PocketJS 界面编译工具链与 PS Vita / Web(WASM) 渲染宿主
├── env.sh                       # 跨环境构建辅助脚本（支持本地隔离工具链与标准 CI 环境）
├── VERSION                      # 单一版本源（PS Vita APP_VER 格式 XX.YY，如 01.20）
├── LICENSE                      # MPL-2.0 许可证全文
└── README.md                    # 项目说明文档
```

---

## 本地开发构建与自动发版工作流

### 环境依赖
- **Linux (`x86_64`)**
- **Rust**：`stable` 工具链 + `nightly`（含 `rust-src` 组件，用于 `-Z build-std=std,panic_abort` 编译 Vita 目标）
- **VitaSDK**：已安装至 `/usr/local/vitasdk` 或 `$HOME/vitasdk`（设置 `VITASDK` 环境变量即可）
- **Bun**（`>= 1.2`）与 **Python 3**（含 `Pillow` 库，用于生成 8-bit 索引调色板 LiveArea 图标与门页）

### 构建步骤

```bash
# 1. 安装前端与 PocketJS 编译器依赖
(cd pocketjs && bun install --production --ignore-scripts)
(cd mrp-vita/ui && bun install --ignore-scripts)

# 2. 运行全量主机单元测试、QuickJS 桥测试与 panic=abort 探针校验
bash mrp-vita/scripts/check.sh

# 3. 编译 UI、交叉编译 Vita Release 原生程序并打包校验 VPK
# 输出路径默认自动读取 VERSION 生成：mrp-vita/dist/Mrpemu-vita-v<VERSION>.vpk
bash mrp-vita/scripts/build-vpk.sh
```

### GitHub Actions 自动构建与版本发布机制
仓库内置完整的 GitHub Actions 自动化流水线：
1. **日常提交检查 ([`.github/workflows/ci.yml`](.github/workflows/ci.yml))**：每次 `push` 或 `pull_request` 自动审计仓库不含任何 `.mrp` / `.vpk` 文件，并运行全套 Rust 核心、宿主与 UI 测试。
2. **版本提交自动发版 ([`.github/workflows/release.yml`](.github/workflows/release.yml))**：
   - 当修改根目录 [`VERSION`](VERSION) 文件（例如由 `01.20` 更新为 `01.21`）并提交推送到 `main` / `master` 分支，**或**直接推送 `v*` 标签（如 `git tag v01.21 && git push origin v01.21`），工作流会自动触发。
   - 自动拉取并缓存 VitaSDK 与 Rust 工具链，完成构建及 [verify-vpk.py](mrp-vita/scripts/verify-vpk.py) 结构与无游戏资源核验后，自动创建对应版本的 GitHub Release，并上传带版本号命名的 **`Mrpemu-vita-v<版本号>.vpk`** 安装包与 `.sha256` 校验文件。

---

## 上游项目与开源致谢

本项目基于以下优秀开源项目移植与构建，特此向各上游项目作者与社区致谢：

| 模块 / 组件 | 上游仓库地址 | 开源许可 | 在本项目中的用途与移植说明 |
| :--- | :--- | :---: | :--- |
| **SkyMRP Emulator** | [https://github.com/open-mythroad/skymrp-emu](https://github.com/open-mythroad/skymrp-emu) | `MPL-2.0` | 核心 Mythroad / SkyEngine 虚拟机、内存管理、文件系统、图形与 C/Lua 运行时基础（基于提交 `8054d91` 深度定制嵌入式宿主、JIT、音频桥接与 `dsm` 扩展接口） |
| **PocketJS** | [https://github.com/pocket-nexus/pocketjs](https://github.com/pocket-nexus/pocketjs) | `MIT` | 嵌入式 QuickJS + Solid 响应式 UI 编译链与 PS Vita 原生 `vita2d`/`SceGxm` 渲染宿主（基于提交 `66caf4e` 定制 `2x` 高清字库分页、图集打包与 `.qbc` 字节码快启） |
| **arm32_cpu** | [https://github.com/dlunch/arm32_cpu](https://github.com/dlunch/arm32_cpu) | `MIT` | ARMv5TE / Thumb 解释器基础实现（项目内修复有符号半字乘法译码并新增 ARM/Thumb 高速分级查表译码器） |
| **lunify** | [https://github.com/vE5li/lunify](https://github.com/vE5li/lunify) | `MIT` | Lua 5.1 字节码跨平台格式转换（适配 Mythroad 客体 Lua 字节码加载） |
| **quickjs-rs** | [https://github.com/pocket-nexus/quickjs-rs](https://github.com/pocket-nexus/quickjs-rs) | `MIT` | Rust QuickJS 引擎绑定与宿主桥接层 |
| **VitaSDK** | [https://github.com/vitasdk](https://github.com/vitasdk) / [https://vitasdk.org](https://vitasdk.org) | 开源工具链 | PS Vita 交叉编译器（`arm-vita-eabi-gcc`）、`vita2d`、系统库桩与 `.vpk` 打包工具链 |
| **MRP 社区参考** | [https://github.com/zengming00/vmrp](https://github.com/zengming00/vmrp) | 社区致谢 | Mythroad 历史平台接口行为参考与公开索引生态支持 |

---

## 开源许可与免责声明

- 本项目新增宿主、桥接、音频引擎及移植改造代码遵循 **Mozilla Public License 2.0 ([MPL-2.0](LICENSE))** 发布。
- `skymrp-emu/` 遵循 `MPL-2.0`；`pocketjs/`、`arm32_cpu`、`lunify` 遵循 `MIT`；打包产物随附完整第三方开源许可声明目录（`licenses/`）。
- 本项目仅供复古移动软件技术研究、掌机系统开发学习与个人合法备份运行使用，与杭州斯凯网络科技有限公司（Sky-mobi）及索尼互动娱乐（SIE）无任何关联。
