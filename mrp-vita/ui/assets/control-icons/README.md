# 当前 PocketJS UI 的按钮图标

## 原图及产物

- [source.png](<source.png>)：用户提供的 2175×480 RGB 原图，原样复制；SHA256 `ae1411f763d7cc6e0a94a0f0c01e78208954e411bb75e2d1dbb7c54aec11ca6d`。灰白棋盘格已经烘焙进 RGB，并非透明通道。生成器校验摘要，不修改该文件。
- [manifest.json](<manifest.json>)：17 张图的原图裁切坐标，以及现行 UI 使用的 10 类控件的逻辑画布/内容尺寸。
- [transparent-master.png](<transparent-master.png>)：保持原图 2175×480 排列、真正 RGBA 透明的母版。
- [generated.json](<generated.json>)：母版、全分辨率切图和运行时资源的确定性 alpha/居中统计。
- `fullres/`：17 张原分辨率 RGBA 切图，命名沿用历史资源映射，但不依赖历史临时文件。
- 运行时输出位于 [src/icons](<../../src/icons/>)：`circle/cross/triangle/square/l/r/start/select/play/dpad` 各有 1x、`@2x` 两套资源。现行 [MenuIcon.tsx](<../../src/MenuIcon.tsx>) 的路径不变；[Icons.tsx](<../../src/Icons.tsx>) 的 dock/wing 等非对应功能图标不变。画布仍为 16×16，Start/Select 为 32×16；Vita 构建选择 2x。界面布局、间距、字体和交互不变。

## 可复现生成与验收

从项目根目录执行，使用已经安装的 Pillow / NumPy / SciPy；不下载依赖，不读写 `/tmp`，不依赖旧 v24 HTML 或 `.work-data/tmp/` 中的图标脚本：

```bash
source ./env.sh
python3 mrp-vita/scripts/generate-control-icons.py
python3 mrp-vita/scripts/check-control-icons.py
bun mrp-vita/scripts/build-ui.ts
python3 mrp-vita/scripts/check-control-icons.py --pak mrp-vita/.pocket-build/ui/mrp-vita-ui.pak
```

抠除只把**从图像边界连通的中性亮色**判作背景，因此闭合轮廓内的白色 Circle、Cross、Start/Select 和 Play 内部不会被抠除。2 像素 trimap 边缘带使用局部前景/背景色线估算 alpha，并用未受底色混入的轮廓 RGB 去掉白/灰 matte；不透明内部像素逐字节保留，不全图模糊。下采样在预乘 alpha 空间完成，外缘用无振铃 Hamming 覆盖率，内部 RGB 用 Lanczos 保留细小白色笔画。Play 的低 alpha RGB 从薄黑外框取色，避免误取白色中心形成白边。

检查器验收：源图摘要不变、17 个独立主体、母版超过 60% 透明、部分覆盖率边缘、17 张切图与母版一致、白色闭合图案保留、20 张运行时图可重现、alpha≥50% 包围框居中误差≤0.5物理像素、原生 2x 四边完全透明、低 alpha 边缘无白 matte；指定 PAK 时还会逐字节核对其 10 个图标为本次 2x RGBA 资产。

## 交付与预览

生成器同时导出 [透明交付母版](<../../../dist/control-icons-transparent-2175x480.png>)，是真正 RGBA，不包含棋盘格。`--preview` 额外导出 [背景抠除对比图](<../../../dist/control-icons-background-removal-comparison.png>)，该文件的棋盘格/深浅底仅作观察，不是运行时资产。可选 `--before-dir <快照目录>` 加入替换前/后运行时资源对比，不指定时不依赖验证快照。此次交付使用 `--preview --before-dir .work-data/validation/hires-icons-20261202/before`，旧缓存均保留。

该集合由用户提供；项目不额外声明其为 Sony 授权或 CC0 素材。验证范围为资产结构/像素及当前 PocketJS 构建，未据此宣称 Vita 实机已验收。
