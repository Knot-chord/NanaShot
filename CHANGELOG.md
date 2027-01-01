# 更新日志

> **版本说明**：内部迭代 **12.7.0** 在本轮收口为 **NanaShot 首个公开发布版本 0.1.0**（2026-12-16）。本节按 0.1.0 记录；其后的 12.7.0 / 12.6.0 条目保留当时的内部版本号、旧产品名与旧内部标识，仅作历史。
> 历史条目中的 `docs/07 §…` 等旧章节引用已归档到 `docs/5-历史/旧版/`（正文已改写为归档路径）；现行文档入口见 [`docs/README.md`](docs/README.md)。
> **时效说明**：文中 2026-12-15/16 的双屏/跨屏实测均在副屏（TV 1920×1080 SDR）在线时完成；该副屏当前离线，本机当前仅主屏在线。这些双屏结论保留为历史实测。

## 0.1.17 — 椭圆/自由形统一进独立亮框快路径；DOM 尺寸标签只作回退兜底（2027-01-02）

> **状态**：已发布 GitHub Release `v0.1.17`（安装包未代码签名）。包含 0.1.16 的全部改动。

### 背景

- 0.1.14–0.1.16 的独立亮框只覆盖矩形：`selection_clip_eligible` 要求 `s.hole_mode == 0`，椭圆/自由形仍走 CSDim+PSMain（功能正确但拖拽更重），前端 `.size-label` 继续每帧更新全并集 WebView2。用户要求把形状统一，不要保留“慢但正确”的补丁式双路径。
- 自由形“可创建、内部拖动平移、无边框缩放”是既有产品语义（`edge_hint::supports_hint` 仅矩形/椭圆，对齐 Win11 自由形式）；本版不改该交互语义，只统一呈现路径与尺寸标签。

### 改动

- **`selection_clip_eligible` 去掉形状限制**：`s.sel_hole` 存在且 `sel.mode <= SHAPE_FREE`（free 需点列 ≥3）即走独立亮框窗口；Awake 纯选区编辑态的矩形/椭圆/自由形共用“主窗口压暗底静态 Present 一次 + 独立小亮框窗口”，不再按形状分派呈现路径。
- **亮框小窗口新增椭圆/自由形载体**：
  - `CompositionGeometricClip` 裁剪冻结帧：椭圆用 `CompositionEllipseGeometry`；自由形用 `CompositionPathGeometry`（复用 D2D 路径 → `CompositionPath` 的 `make_composition_path`）。形状外透明 → 透出主窗口压暗底。
  - 轮廓：`ShapeVisual` + `CompositionSpriteShape` 描边（颜色 `#f2f8ee` 同源、虚线 6 on / 6 off、线宽 3 → 悬停 4）；`StrokeDashArray` 按当前线宽换算保证实际虚线段恒 6px；椭圆半径 `+th/2`、自由形 `offset_closed_polygon(+th/2)`（内贴选区边界、向外扩，与矩形边环同口径）。
  - 只在形状/选区/hover 变化时重建几何（`RevealShapeSig`）；纯移动只改 `frame` / `shape_stroke` 的 Offset。hover 只认边/角 zone（`Inside`/`Outside` 不亮——修正过一版把 `zone != None` 当悬停的误判，否则轮廓会一直加粗变亮）。退出隐藏 `shape_visual`、清 `shape_sig`、矩形分支清裁剪。
  - 原生标签沿用 0.1.16 的 `render_label_bgra` + BGRA8 小 swapchain，三种形状共用（窗口 = 选区 bbox + 4px 边环 ∪ 标签矩形）。
- **前端 DOM 标签只作回退**：`hdr-layer-ready` payload 新增 `reveal`（= split && blur && reveal_window 均就绪，与 `clip` 分开）；`useHdrProbe` 新增 `hdrRevealAvailable`；OverlayWindow `.size-label` 改为 `v-if="!hdrRevealAvailable && sel.active && !confirmed"`（三形状统一由原生标签承担；WinRT/亮框创建失败的回退路径才渲染 DOM 标签）；会话复位与 `hdr-layer-unavailable` 都会重置该标志。
- **验收脚本 `scripts/verify-selection-edit.ps1` 扩展 `-Shape rect|ellipse|free`**：
  - 真实点击顶栏形状菜单（按 OverlayWindow `topBarStyle` / TopBar 布局与主屏 DPI 换算坐标），日志断言 `[shape] 区域选区形状偏好设置为 X`；
  - 三种形状：画选区 → 亮框出现 → 选区内拖动 (+120,+80) 且大小不变 → Esc 消失；
  - 矩形/椭圆额外断言：右边缘缩放 +120（左/上不变）、仅 1 次 `[gesture] begin SelectHole`、`[hint] zone=(Inside|Right)` 且 `shape=0/1` 与所选形状一致、S3 采样 > 0；
  - 自由形按既有语义不测边框缩放、不要求 S3 命中轮询（SKIP 不计失败）；全部无 ERROR。
- **回归守卫**：#62/#64 更新为新门控；新增 #65 锁定三形状统一（形状白名单、裁剪/轮廓、reveal payload、DOM 标签门控）。共 **75 条**。

### 验证

- **ddagrab 实拍**（FFmpeg 8.1.1 `ddagrab` = DXGI Desktop Duplication，raw `rgbaf16`，应用以 `NLS_NO_SELF_EXCLUDE=1` 启动；不是 GDI/WGC，原生层可抓）：
  - 椭圆 800×500：椭圆内原始亮帧/外压暗、沿椭圆虚线轮廓、原生标签 `800 × 500 px`；右边缘 +200 → 宽 1008、标签 `1000 × 500 px`；光标在右缘 vs 移开：描边 3→4px、颜色变亮（局部绿色像素 561→808，均亮 154→165）。
  - 自由形（约 744×569）：形状内亮/外压暗、虚线轮廓、原生标签 `744 × 569 px`；选区内拖动亮框窗口 +200,+100。
- **debug 实机（3840×2160 HDR，双适配器）**：椭圆会话 `[hint] zone=Right`、S3 采样 444、主层全会话 Present 4 帧（无新增）；`verify-selection-edit.ps1 -Shape rect|ellipse|free` 分别全过（free 2 项 SKIP）；会话无 ERROR。
- **`verify-all.ps1`**：vue-tsc / screen-ui / check-motion / check-known-defects **75** / clippy `-D warnings` / cargo test **296 passed / 26 ignored** / GPU smoke **26 passed** / build 全过。
- 安装版 0.1.17：silent 安装成功（`%LOCALAPPDATA%\NanaShot\NanaShot.exe` 28,012,032 B，FileVersion 0.1.17）；启动日志确认 `进程启动 v0.1.17`；安装后在安装版上依次跑 `verify-selection-edit.ps1 -Shape rect|ellipse|free` 全过（free 2 项 SKIP；脚本开头加“收口后热键重试一次”，因安装版在收口后 1–2 秒内会忽略下一次热键）；`settings.json` mtime 保持 2027-01-01 16:46（唯一差异为应用自动把 PotPlayer 加入窗口候选列表）。
- release 构建：`release-build.ps1` 成功（自定义协议指纹校验通过）。`NanaShot-Setup-0.1.17-x64.exe`（17,514,055 B）SHA256 `c5a7b7489338ff9d8525789aa722c6297af2a7a9b98f893521e400215a824a14`；便携主 exe（28,012,032 B）SHA256 `5751b333944d89e2ac220bc956745ddac5124027bc803d49fe7e4661422fa33c`；`NanaShot-0.1.17-windows-x64-portable.zip`（18,865,639 B）SHA256 `16c2f1eb8a84808edfd5ba960fba3929121da966095020be17a5ce19b266a7bb`。

### 仍未做 / 观察到的差异

- 椭圆/自由形整条轮廓高亮（旧 PSMain 只提亮命中带局部），轮廓虚线按路径描边（非 PSMain 距离场）——观感近似，未逐像素对拍；`ddagrab` 已做外观与标签实拍。
- 自由形仍不支持边框缩放（既有产品语义，`supports_hint` 仅矩形/椭圆）；不在本次统一范围内。
- 窗口 hover / 标注期 / 成品图淡入与放置过渡仍走 CSDim+PSMain（与独立亮框共用同一合成器/主窗口，属必要的过渡态）。
- 原生亮框不可用（WinRT 分层/亮框创建失败）时回退旧 PSMain + DOM 标签路径（保留兜底，非快路径）。

---

## 0.1.16 — 恢复拖拽中的实时尺寸标签（原生 D2D 小窗口）+ 实机交互验收脚本（2027-01-02）

> **状态**：已发布 GitHub Release `v0.1.16`（安装包未代码签名）。包含 0.1.15 的全部改动。

### 背景

- 0.1.14 为消除 DWM 整窗重合成，在拖拽/缩放期间隐藏了 DOM 尺寸标签，丢失了手动拖动时“看数取整”的意义（用户明确不接受）。本版把它**原生化**并随亮框小窗口走：矩形选区拖拽中实时显示 `W × H px`，同时仍不触碰全并集 WebView2 / 主窗口，DWM 整窗重合成不回来。
- 另：椭圆/自由形仍走 CSDim+PSMain 旧路径（功能正确但拖拽更重，且继续用 DOM 标签）——这是实现覆盖缺口，不是产品上有意的形状区别；本版先统一了交互命中（0.1.15）与尺寸读数，亮框快路径统一列为下一步（见限制 14）。

### 改动

- **原生尺寸标签（矩形，随亮框窗口）**：
  - `RevealWindow` 增加小 BGRA8 sRGB composition surface（上限 400×80 物理 px）与 `TitleRenderer::render_label_bgra`（D2D1 + DirectWrite）：按旧 DOM `.size-label` 同款胶囊（12px 微软雅黑 / 左右 8 上下 2 逻辑 px / 圆角 4 / 前景 #f2f8ee / 底 rgba(38,52,38,.78)，按所在屏 scale 缩放）。
  - D2D 靶为同尺寸 BGRA8 D3D 纹理，**必须含 `D3D11_BIND_SHADER_RESOURCE`**（只有 RENDER_TARGET 时 `CreateBitmapFromDxgiSurface` 返回 E_INVALIDARG——实测踩坑并已由守卫/注释固化）；D2D 画完 `CopyResource` 到标签 composition swapchain 背缓冲再 `Present(0)`。
  - 只在文本（尺寸数值）或所在屏缩放变化时重画；移动选区/仅悬停不重画。标签与亮框同属一个独立小 top-level 窗口（窗口矩形 = 选区+4px 边环 ∪ 标签矩形），按所在屏 `work_rect/scale` 定位（优先选区上方 8·k，放不下放到下方 6·k，左右钳制到工作区）。
  - `exit_reveal_selection` 隐藏标签；D2D 渲染失败只隐藏标签并 WARN 一次（不回退全并集 DOM，避免又把整窗拖慢）。
- **前端**：`.size-label` 现在仅椭圆/自由形显示（`sel.shape !== 'rect'`），且拖拽中保持实时；矩形由原生标签接管（DOM 标签不再渲染矩形）。
- **新增可重复实机交互验收脚本** `scripts/verify-selection-edit.ps1`：真实鼠标（合成）画 600×360 矩形 → 选区内拖动 (+120,+80) → 右边缘缩放 (+120,0) → Esc；断言亮框窗口矩形随动、日志仅 1 次 `[gesture] begin SelectHole`、出现 `[hint] zone=Inside/Right` 且 S3 采样 > 0、无 ERROR、Esc 后原生层消失；try/finally 必 Esc + 释放鼠标。默认不纳入 verify-all（需要真实桌面/合成器）。
- 回归守卫第 64 条（共 **74 条**）：原生标签函数/窗口字段/仅非矩形 DOM 标签。

### 验证

- debug 实机（Intel Arc 140T + 外接 AMD 4K；真实鼠标）：画 700×500 选区 → 亮框窗口 `(-2204,545) 708x559`（顶部原生标签条 51 物理 px = 39 高 + 16 间距 + 余量）→ 选区内拖动 (+200,+100) → `(-2004,645) 708x559` → 右边缘 +200 → `(-2204,545) 908x559`；`[hint] zone=Inside` / `Right`；S3 采样 > 0；主层 `Present=0`、无 D3D 重绘、无 ERROR。
- `verify-all.ps1`（0.1.16）：全过——vue-tsc / screen-ui / check-motion / check-known-defects **74** / clippy `-D warnings` / cargo test **296 passed / 26 ignored** / GPU smoke **26 passed** / build。
- `verify-selection-edit.ps1`（安装版 0.1.16 实机）：9 项全过——画选区 → 选区内拖动 (+120,+80) → 右边缘缩放 (+120) → Esc；亮框窗口矩形随动、仅 1 次 `SelectHole`、`[hint] zone=Inside/Right` 且 S3 采样 > 0、无 ERROR。
- release 构建：`release-build.ps1` 成功（NSIS 安装包 + 便携 zip，`custom-protocol` 指纹校验通过）。
  - `NanaShot-Setup-0.1.16-x64.exe`（17,521,075 B）SHA256 `d9da9bf6f34a0ebf1a351a3db69f6a828a3ad762a87b9e69f9ad1f26c2244ed0`
  - 便携主 exe（28,093,952 B）SHA256 `cc83b6c533d4b06d59b9820109ed2d3c2c9df504550a3dd2e8538113ae559e4b`
  - `NanaShot-0.1.16-windows-x64-portable.zip`（SHA256 见 GitHub Release 资产与 `发布产物/编译产物`）
- release 安装版：silent 安装 0.1.16 成功，`%LOCALAPPDATA%\NanaShot\NanaShot.exe` 版本 0.1.16；随后在该安装版上实机运行 `verify-selection-edit.ps1` 全过；设置文件未被安装器改动。

---

## 0.1.15 — 修复选区无法二次调整：Clip 快路径停掉了 S3 命中轮询（2026-01-02）

> **状态**：已发布 GitHub Release `v0.1.15`（安装包未代码签名）。包含 0.1.14 的全部改动。

### 根因：0.1.13 的 Clip 快路径跳过 `ensure_mask`，恰好关掉了前端 `hitSel` 依赖的 S3 命中轮询

- 现场日志（2027-01-01 23:49 会话）：overlay 正常显示，第一次画选区 `[gesture] begin SelectHole origin=(-1936,389)`（100 次采样/65 次洞变化）正常；随后尝试在选区内调整时没有移动/缩放（前端 `Dim` 不写 gesture 日志），最终只能另起一个 `SelectHole origin=(-866,390)`。会话末尾 `S3 悬停提示统计：采样 0 次…` 是关键证据。
- 代码链：Awake 矩形选区命中 `selection_clip_eligible` 后 `render_frame` 走 Clip 分支，`ensure_mask()` 不再执行 → `s.mask_rect` 保持 None → `selection_border_active()`（要求 `mask_rect.is_some()`）为 false → 主循环的 S3 `hint_on` / `poll_selection_hint` 判定全部关闭。而前端 `useSelection.ts::hitSel()` 对矩形/椭圆**只读**后端 `selection-zone` 事件（`hintZone`）→ 恒为 0 → `hitSel()` 恒返回 null → 在选区内部/边缘按下被当成“框外重画”，于是“无法二次调整”；同时悬停高亮与缩放光标也一并失效。0.1.13/0.1.14 都存在此回归（0.1.12 及之前 Awake 走 CSDim 路径，`ensure_mask` 正常）。
- 复盘：0.1.13/0.1.14 的“移动/缩放测试”当时实际触发的是新的 `[gesture] begin SelectHole`（被误判为通过），没有核对“选区真的移动/缩放了”；本次改为检查独立亮框窗口的 screen rect 与 hint zone。
- 说明：2027-01-01 23:58–23:59 排查时出现过的“黑屏”，是自动热键打开 overlay 后测试拖动干扰所致（已结束进程并重启），不是 0.1.14 的渲染缺陷。

### 根治（`hdr_layer.rs`）：把选区交互从渲染层状态中彻底解耦

- 结构问题：命中测试（交互层）通过 `selection_border_active()` 依赖 `mask_rect`——那是渲染层 `ensure_mask()` 的产物；Clip 快路径为省 CPU 跳过遮罩烘焙，交互层就跟着静默失效。这是把“交互状态”挂在“渲染副作用”上的根本错误，只补一个条件不足以防止下次别的快路径再踩。
- 修复：`selection_hint_active(s)` **只读选区事实源 `sel_hole`**（Awake + `sel_hole` 存在 + `supports_hint(sel.mode)` + 无成品图边框）；`poll_selection_hint` 也改为直接由 `sel_hole` 构造 `MaskSpec` 做命中（不读 `s.hole` 有效洞、不读 `mask_rect`、不依赖渲染快慢路径）。
- 主循环 `hint_on` 与循环内 poll 判定改用 `selection_hint_active(s)`；`selection_border_active` 仅保留给需要 mask 纹理的绘制路径（make_bg_cb 等）。
- 性能路径不变：Clip 模式仍不跑 `ensure_mask`/CSDim/Present；命中轮询每 8ms 只做 CPU 几何判定、仅 zone 变化时发事件。
- 回归守卫第 63 条（共 **73 条**）提取 `selection_hint_active` / `poll_selection_hint` 函数体，断言它们不出现 `mask_rect` 与 `s.hole`、且直接读 `sel_hole`——防止以后再把交互挂回渲染状态。

### 验证

- debug 实机（Intel Arc 140T，真实鼠标）：画选区 (-2200,600)→(-1500,1100) → 亮框窗口 `(-2204,596) 708x508`；再在选区内部拖动 (-1850,850)→(-1650,950)：亮框窗口移动为 `(-2004,696) 708x508`（+200,+100），日志 `[hint] zone=Inside cursor=SizeAll`，**未**产生新的 `SelectHole`，`S3 采样 259 次 / zone 变化 2 / zone 事件 3`，全程 `Present=0`（本次会话共 4 帧：进入亮框 1 帧 + 退出）、`bgSharp=否`、`dimCS=0px`、无重绘。
- 拖右边缘 (-1500,850)→(-1300,850)：亮框 `(-2204,596) 708x508 → 908x508`（宽度 +200，x 不变），`[hint] zone=Right cursor=SizeWE`，`S3 采样 252 次`，`Present` 同样不增。
- `verify-all.ps1`（0.1.15）：全过——vue-tsc / screen-ui / check-motion / check-known-defects **73** / clippy `-D warnings` / cargo test **296 passed / 26 ignored** / GPU smoke **26 passed** / build。
- release 构建：`release-build.ps1` 成功（NSIS 安装包 + 便携 zip，`custom-protocol` 指纹校验通过）。
  - `NanaShot-Setup-0.1.15-x64.exe`（17,501,495 B）SHA256 `b78c69a854501f5b741f80374f5f1e92e6403760e66ab87495c23ef8bb094d0c`
  - 便携主 exe（27,904,000 B）SHA256 `1e44f06e635eb95a93fb9720179cdf883602f293962dad154f5405b2bf773011`
  - `NanaShot-0.1.15-windows-x64-portable.zip`（SHA256 见 GitHub Release 资产与 `发布产物/编译产物`）
- release 安装版：silent 安装 0.1.15 成功，`%LOCALAPPDATA%\NanaShot\NanaShot.exe` 版本 0.1.15；启动日志确认 `进程启动 v0.1.15`；安装器未改动用户设置（`settings.json` mtime 保持 2027-01-01 16:46）。

---

## 0.1.14 — 根治拖拽卡顿的真正来源：DWM 整窗跨适配器重合成（2026-12-31）

> **状态**：已发布 GitHub Release `v0.1.14`（安装包未代码签名）。包含 0.1.13 的全部改动。本版替代 0.1.13 的呈现实现（0.1.13 只消除了应用侧重绘/Present，未消除 DWM 重合成）。

### 根因（GPU 引擎计数器实测）：应用已零重绘，但 DWM 把整幅并集窗口在两块卡上每帧重合成

- 用户实测 0.1.13 仍卡。用 `\\GPU Engine(*)\\Utilization Percentage` 按进程/引擎/GPU 采样（真实 9.4s 慢拖、`[gesture] end（采样 607 次，洞变化 301 次）`，应用 `Present=0`、`bgSharp=0`、`dimCS=0`）：
  - 0.1.13（整窗 `InsetClip`）：拖拽期间 **dwm.exe：AMD 3D = 42–44%**（静止基线 1%），AMD 总计 3D = 44–45%、copy 5–12%；NanaShot 主进程 GPU ≈0–2%，WebView2 ≈0。
  - 把亮区改成主窗口内的小 sprite（仍在 6720×2160 主窗口里）：**dwm AMD 3D 仍 44%** → DWM 只要主窗口视觉树有变化就整窗重合成，与脏区大小无关。
  - 同时，前端选区“尺寸标签”位于全并集 **WebView2 窗口（6720×2160）** 内，拖拽中每个 pointermove 都改其位置与 `W × H` 文本 → WebView2 每帧提交整窗新帧，DWM 同样整窗重合成。**只修 HDR 层（0.1.13）不足以去掉这笔开销**；之前只测了应用线程耗时（<1ms），漏掉了 DWM 侧整窗合成成本。
  - 结论：卡顿不是“应用画得慢”或调度差，而是**每帧让一个跨两块屏、6720×2160 的窗口变脏**，DWM 不得不在 Intel（落点屏）与 AMD（另一块屏）上各重合成一次整窗。

### 修复

- **HDR 层（`hdr_layer.rs`）**：Awake 矩形选区的亮框改为**独立小 top-level 窗口**（`RevealWindow`，类 `nahida_hdr_reveal`，owner=主 overlay，`WS_EX_TRANSPARENT|NOACTIVATE|NOREDIRECTIONBITMAP`，排除截屏）：
  - 自有 WinRT `DesktopWindowTarget`（同一 `Compositor`）；内含选区大小的 frame `SpriteVisual`（`CompositionSurfaceBrush`，`Stretch=None` + `Offset=-选区原点`，从冻结帧 1:1 采样）与四条虚线边（渐变 brush 相位对齐不变）。
  - 每帧只对一个“选区 + 4px 边框”大小的小窗口做 `SetWindowPos` 与少量属性更新；**主窗口压暗底的视觉树在拖动期间完全不改**，全屏亮帧只烘入 blur surface 一次。
  - 进入/退出 Clip、阶段切换、降级回退逻辑不变（失败回退 CSDim+PSMain）；新建/移动/缩放全部覆盖；仍不要求后端 gesture。
- **前端（`OverlayWindow.vue`）**：拖拽/缩放期间（`dragState !== 'none'`）隐藏 DOM `.size-label`，松开后与工具条一起恢复；消除 WebView2 每帧整窗提交。尺寸数值在拖拽中不再实时显示（见限制 14）。
- 回归守卫第 62 条更新（仍共 **72 条**）：断言独立亮框窗口 + `Stretch=None` 采样 + 无整窗 InsetClip + 前端拖拽期不更新尺寸标签。

### 验证（同一测量口径，真实鼠标拖动）

- 修复后 debug 实机（Intel Arc 140T，`[gesture] end（采样 607 次，洞变化 301 次）`，draglog 帧间隔 ~16ms、`Present=0.00ms×0`、`bgSharp=0.00ms(否)`、`dimCS=0.00ms(0px)`、遮罩重建=否）：
  - 拖拽期间：**dwm.exe AMD 3D = 1%**（与静止基线一致；修复前 42–44%）、Intel 3D = 4–6%、AMD 3D 总量 = 4%（基线）、NanaShot 主进程 GPU ≈0%（采样期间应用只多 1 帧 Present：进入亮框窗口时第 4 帧）。帧日志无尖峰；无 ERROR/WARN。
  - 结论：整窗跨适配器重合成消失；拖动 301 次洞变化全程 60Hz 更新、零应用重绘、零 Present。
- `verify-all.ps1`（0.1.14）：全过——vue-tsc / screen-ui / check-motion / check-known-defects **72** / clippy `-D warnings` / cargo test **296 passed / 26 ignored** / GPU smoke **26 passed** / build。
- release 构建：`release-build.ps1` 成功（NSIS 安装包 + 便携 zip，`custom-protocol` 指纹校验通过）。
  - `NanaShot-Setup-0.1.14-x64.exe`（17,497,440 B）SHA256 `18853f6ebce7b21f632eaa2f244ff1565bd6ba60bc27115aef3a5d7cdc2c6682`
  - 便携主 exe（27,904,000 B）SHA256 `7140c07ac6c0c46ae4c204f524b87e72dde6408699c5ffcfc11dc0eab459d948`
  - `NanaShot-0.1.14-windows-x64-portable.zip`（SHA256 见 GitHub Release 资产与 `发布产物/编译产物`）
- release 安装版：silent 安装 0.1.14 成功，`%LOCALAPPDATA%\NanaShot\NanaShot.exe` 版本 0.1.14；启动日志确认 `进程启动 v0.1.14`，进程运行正常；用户设置保持 0.1.13 时原值（测试前备份哈希一致）。

---

## 0.1.13 — 根治选区拖拽整屏重绘卡顿：矩形选区改回合成器 Clip 静态呈现（2026-12-31）

> **状态**：已发布 GitHub Release `v0.1.13`（安装包未代码签名）。包含 0.1.12 的全部改动。

### 根因：0.1.12 只换了显卡，没改“每帧全屏重画 + Present”的呈现模型

- 0.1.12 日志已确认 HDR 层落在 Intel Arc 140T（落点屏适配器），但 Awake 期每次选区 hole 变化仍由应用重算 CSDim 增量、`draw_bg_layer` 全并集重画（双屏并集 6720×2160）再 `Present`（flip model）。一次 12 秒真实慢速拖拽（日志 `[gesture] end（采样 1190 次，洞变化 312 次）`）≈ **312 次全屏重绘 + 312 次 Present**；同次 WGC 取帧 178ms、FP16 裁剪 40.6ms、保存 102.6ms、380ms 过渡均正常，无 WGC 错误、无 GPU TDR。卡顿与 A 卡占用高来自呈现模型，不是捕获或驱动。
- 同源历史：`docs/5-历史/旧版/已退役文档/02-底层重构设计.md` 与旧提交 `8007e4c` 的 P3 方案已给出正解——内容只 Present 一次、压暗用黑色层、洞用合成器 Clip 露出同一份静态内容，洞变化只改 `ClipRect`；D34 WinRT 迁移时旧 Clip 被删除，退回每帧重画，缺陷回归。
- 0.1.12 的“跟随落点屏适配器”修复继续保留（它修的是默认落在 AMD 的问题）；本版修的是即使只剩一张卡也存在的整屏重绘。

### 修复：矩形选区 Awake 统一走合成器 Clip（`hdr_layer.rs`）

- 启用条件（`selection_clip_eligible`）：Awake + 矩形选区 + 无成品图/过渡动画/压暗渐入/窗口 hover + WinRT 分层可用。**不再要求后端 gesture**，新建、移动、缩放（含前端 `Cmd::Dim` 驱动）全部覆盖；椭圆/自由形/窗口 hover/标注期仍走原 CSDim+PSMain 路径。
- 进入时静态呈现一次：`dim_tex` 全屏压暗（mask=None 只跑一次）→ `bg sharp` 画全压暗底、`blur surface` 复用为全亮内容（绑定 `src_srv`），洞用 WinRT `InsetClip` 裁出（`enter_reveal_selection`）；此后 hole 变化只改 clip 的四个 inset（`apply_reveal_visuals`）。
- 选区虚线边框也改为合成器属性：四条 `SpriteVisual` + `CompositionLinearGradientBrush`（`MappingMode::Absolute` + `ExtendMode::Wrap`，6px 实/6px 空 = 12px 周期，相位对齐选区左上角；几何外扩常量 `HOVER_WIDTH_PX`，四边角区无缺口）；悬停时该边 3→4px 并把实段线性色 ×1.25（只在该边 hover 翻转时提交颜色），角区命中按整条相邻边近似（PSMain 为角区局部高亮，差异见 `limitations.md` 第 14 条）。
- 退出（确认 / 切阶段 / 隐藏 / 条件失效）统一 `exit_reveal_selection`：摘掉 `SetClip`、隐藏虚线边、恢复 `dim_dirty/bg_sharp_dirty` 并置脏，下一帧由 CSDim+PSMain 重画精确画面；`Stage(Annotate)` 仍按既有流程重建 blur。
- 新增回归守卫第 62 条（共 **72 条**）。

### 验证

- 本机 debug 实机（Intel Arc 140T 落点屏适配器；`NLS_HDR_FRAMELOG=1 NLS_HDR_DRAGLOG=1`）：
  - 真实慢速拖拽：`[gesture] end（采样 188 次，洞变化 81 次）`，进入 Clip 路径只多 1 帧 Present（第 5 帧）；拖拽期间 `[draglog]` 每帧 0.04–1.02ms、`Present=0.00ms×0`、`bgSharp=0.00ms(否)`、`dimCS=0.00ms(0px)`、`遮罩重建=否`。
  - 拖拽结束后真实鼠标移动选区 + 边缘缩放（各 123 采样 / 51 洞变化），期间先悬停顶边再两段拖动：Present 日志行数 **26 → 26 → 26（零新增）**，`[draglog]` 同上。
  - Enter 确认（Clip 仍激活时）：`confirm capturing → capture.done → placing`，Result 纹理 200×100、compose 管线 200×100、P-4 时间线 380ms（动画期 Present=0）、`anim.done placing → marking`；Esc 正常退出；本次会话日志无 ERROR/WARN，总 Present 9 帧（起步 1–4、进入 Clip 第 5、确认/标注 6–9）。
  - 注：HDR 原生层无法用 GDI/WGC 截到画面验证像素，虚线边框/悬停提亮观感需用户实机肉眼确认（见 `limitations.md` 第 14 条）。
- `verify-all.ps1`（应用 0.1.13）：全过——vue-tsc / screen-ui / check-motion / check-known-defects **72** / clippy `-D warnings` / cargo test **296 passed / 26 ignored** / GPU smoke **26 passed** / build。
- release 构建：`release-build.ps1` 成功（NSIS 安装包 + 便携 zip，`custom-protocol` 指纹校验通过）。
  - `NanaShot-Setup-0.1.13-x64.exe`（17,499,252 B）SHA256 `54e97b4b4ef65b90f6ad66863f35ba9820c3ff785601753ff23c601bdbf224d9`
  - 便携主 exe（27,909,120 B）SHA256 `ffb58bfd5398a04b509e7fec53675186a5ff967914ecd24ff75c2c57b5678898`
  - `NanaShot-0.1.13-windows-x64-portable.zip`（SHA256 见 GitHub Release 资产与 `发布产物/编译产物`）
- release 安装版：silent 安装 0.1.13 成功（exit 0），`%LOCALAPPDATA%\NanaShot\NanaShot.exe` 版本 0.1.13（27,909,120 B；安装包内 exe 带 bundle type 标记，与便携主 exe 哈希不同，属既有上游行为）；启动日志确认 `进程启动 v0.1.13`，安装版进程运行正常。用户设置保持 0.1.12 时原值（测试前备份与当前 SHA256 一致）。

---

## 0.1.12 — 混合 GPU / 外接显卡多屏：HDR 原生层跟随落点屏适配器（2026-12-31）

> **状态**：已发布 GitHub Release `v0.1.12`（安装包未代码签名）。包含 0.1.11 的全部改动。

### 修复：外接 A 卡占用高、混合 GPU 多屏下操作巨卡

- **日志与现场**（2026-12-31 19:02–19:03）：
  - 当时有两块 HDR 屏：屏0 `(0,0) 3840×2160`（DISPLAY25 → **AMD Radeon RX 7800M** 外接 4K 主屏，SDR 白 80nits）+ 屏1 `(-2880,136) 2880×1800`（DISPLAY1 → **Intel Arc 140T** 内屏，白点 240nits）；overlay/HDR 原生层并集 **6720×2160**。
  - 用户在 Intel 内屏（Edge 全屏）按热键框选 12 秒；WGC 捕获设备选择正确（DISPLAY25→AMD、DISPLAY1→Intel），捕获 178ms、FP16 裁剪 PNG 40.6ms、保存 102.6ms、后端合成器过渡 380ms 均正常，无 WGC 错误、无系统 GPU TDR/崩溃事件。
  - **但原生 HDR 层 `build_context` 使用 `D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE)` → 系统默认适配器**。本机默认 D3D11 适配器探测为 **AMD Radeon RX 7800M**（LUID `0x066ab454`；外接 4K 屏为主屏）；因此即使截图发生在 Intel 内屏，整个 6720×2160 原生 HDR 层仍建在 A 卡上，拖拽时每次选区变化都在 A 卡上重绘全屏背景 + 跨适配器呈现 → 外接 A 卡占用高、操作巨卡。不是 AMD 驱动不兼容、也不是 WGC/DXGI 捕获失败。
- 修复（`hdr_layer.rs`）：
  - 新增 `find_output_adapter_for_rect`：标准 DXGI 枚举适配器/输出，按落点屏矩形解析所属适配器（跳过软件渲染适配器），不写死厂商。
  - `build_context` 优先在**落点屏所属适配器**上创建 D3D11 设备（`D3D_DRIVER_TYPE_UNKNOWN` + 指定 adapter）；创建失败才回退默认硬件适配器。
  - `present()/layer_thread()/run_layer()` 透传 `preferred_monitor: Option<Rect>`；`lib.rs` 把热键定格时的 `landing_mon`（光标/落点屏）传入 HDR 层。
  - 新增日志 `[hdr-layer] D3D11 设备就绪（落点屏所属适配器）：适配器「…」Vendor=… Device=… LUID=…`（回退时标记「默认硬件适配器（回退）」），便于确认 HDR 层实际落在哪张卡。
- 新增回归守卫第 61 条（共 **71 条**）及真实 DXGI 输出反查测试 `hdr_layer::adapter_affinity_tests::find_output_adapter_for_rect_matches_output_owner`（需真实显示器，默认 ignored；本机运行通过）。

### 验证

- 本机 `device_probe` 实测：默认 D3D11 适配器 = AMD Radeon RX 7800M；DXGI 适配器0 AMD（外接屏）/适配器1 Intel（内屏）；与日志中 WGC 分别选中 AMD/Intel 一致。
- `cargo test --lib adapter_affinity_tests::find_output_adapter_for_rect_matches_output_owner -- --ignored`：1 passed（每个 DXGI 输出反查其拥有适配器 LUID 一致）。
- 未再注入热键/鼠标输入（避免打断用户）；适配器选择在代码与 DXGI 测试层验证，实际占用变化需用户下一次框选后查看日志/任务管理器确认（日志将显示 HDR 层选中的适配器）。
- `verify-all.ps1`（应用 0.1.12）：全过——vue-tsc / screen-ui / check-motion / check-known-defects **71** / clippy `-D warnings` / cargo test **296 passed / 25 ignored** / GPU smoke **26 passed**（含真实 DXGI 输出反查适配器测试）/ build。
- release 构建：`release-build.ps1` 成功（NSIS 安装包 + 便携 zip，`custom-protocol` 指纹校验通过）。
  - `NanaShot-Setup-0.1.12-x64.exe`（17,509,957 B）SHA256 `6f84eaeb0ee8932bdc08c931df0598d25f3bc90f3d4c8048eb703e1372029449`
  - 便携主 exe SHA256 `dc82857574ad04b9b75c79171c01ede04ca29523e2ecb3d19dc6376234bb93b3`
  - `NanaShot-0.1.12-windows-x64-portable.zip`（SHA256 见 GitHub Release 资产与 `发布产物/编译产物`）
- release 安装版：silent 安装 0.1.12 成功，`%LOCALAPPDATA%\NanaShot\NanaShot.exe` 版本 0.1.12；启动日志确认 `进程启动 v0.1.12`，当前进程运行正常。
- 说明：为避免再次打断用户，本版未注入热键/鼠标输入；HDR 层实际适配器选择将在用户下一次框选时由日志 `[hdr-layer] D3D11 设备就绪（落点屏所属适配器）` 留痕，GPU 占用变化待实机确认。测试期间顺带清理了 5.8GB Cargo debug 增量缓存（D 盘当时仅剩 0.49GB，导致一次示例构建报磁盘空间不足）。

---

## 0.1.11 — 修复 LocalSend 等 GDI 粘贴端黑图（显式标准 CF_DIB + DIBV5 正高度）（2026-12-30）

> **状态**：已发布 GitHub Release `v0.1.11`（安装包未代码签名）。包含 0.1.10 的全部改动。

### 修复：LocalSend 粘贴/传输仍为黑图（0.1.10 只修了 CF_PNG）

- **补充根因（0.1.11）**：LocalSend 的 Windows `pasteboard_plugin.dll` 不读 CF_PNG，它调用 `IsClipboardFormatAvailable(CF_DIB=8)` → `GetClipboardData(CF_DIB)`；即使用 GDI 位图链（GetDIBits/CreateDIBitmap/GetObjectW）读取 `CF_DIB`。
  - 0.1.10 只把 `CF_PNG` 改为 8bit，DSH/Chromium 读 CF_PNG 已正常；但 NanaShot 当时只显式提供 CF_DIBV5，CF_DIB 是 Windows 从 CF_DIBV5 自动合成的：结果是 **40 字节 BITMAPINFOHEADER + 负高度（-h）+ 32bpp + BI_BITFIELDS（compression=3）**（带外部红绿蓝掩码），LocalSend 的解析器对这种合成 DIB 处理成黑图。
- 修复（`core/clipboard.rs::copy_inner`）：
  - **显式写入标准 CF_DIB**：`BITMAPINFOHEADER` 40 字节、**24-bit BGR、bottom-up 正高度、BI_RGB（compression=0）、无 alpha/无位域、行 4 字节对齐**——覆盖 LocalSend / 老 GDI 位图粘贴端。
  - **CF_DIBV5 也改为 bottom-up 正高度**（32bpp BGRA、BI_BITFIELDS、LCS_sRGB、alpha 掩码保留）；仍保留 CF_PNG（8-bit RGBA）。
  - 三个格式同时放送：CF_DIBV5 + CF_DIB + CF_PNG；CF_PNG 仍为 8bit（0.1.10 修复保留）。
- 说明：CF_DIB 显式提供 24bit BI_RGB 后，Windows 自动合成 CF_DIB 的行为被显式格式覆盖；不会再把 BI_BITFIELDS/负高度交给 LocalSend。

### 验证

- LocalSend 安装目录 `pasteboard_plugin.dll` 的导入/调用扫描确认它检查并读取 `CF_DIB=8`（`IsClipboardFormatAvailable` 前立即数 `b9 08 00 00 00`；随后 `GetClipboardData` 同样 8），不读 CF_PNG。
- 修复前剪贴板取证：`CF_DIBV5` 124 字节头 `w=981,h=-1040,32bpp,compression=3（BI_BITFIELDS）`；Windows 合成 `CF_DIB` 40 字节头 `w=981,h=-1040,32bpp,compression=3` + 3 个掩码；LocalSend 黑图与 0.1.10 的「DSH 好 / LocalSend 黑」现象一致。
- 修复后用实际 `core::clipboard::copy_bgra8`（合成 80×40 红→蓝渐变 BGRA）直接探测剪贴板：
  - `CF_DIB` 长度 9,640 B = 40 字节头 + 80×40×3 B（行距 240，无额外掩码）；头 `biSize=40, biWidth=80, biHeight=40（正/底向上）, biBitCount=24, biCompression=0（BI_RGB）`；
  - bottom-left 像素 BGR `[220,30,0]` = 顶部红行、top-left `[20,30,220]` = 底部蓝行（bottom-up 行序正确）；
  - 通过 GDI `GetClipboardData(CF_BITMAP) → GetObjectW → GetDIBits` 读回：`mean=115.35, min=80, max=149, blackPx=0`（非黑）；
  - CF_DIBV5 同步改为 bottom-up 正高度（代码级/BGRA 保留 alpha 掩码；未单独对其再跑粘贴端对照）。
- 新增回归守卫第 60 条（共 **70 条**）：显式 CF_DIB、24bit、BI_RGB、正高度、`SetClipboardData(CF_DIB)`、DIBV5 正高度；第 59 条保留 CF_PNG 8bit。
- `verify-all.ps1`（应用 0.1.11）：全过——vue-tsc / screen-ui / check-motion / check-known-defects **70** / clippy `-D warnings` / cargo test **296 passed / 25 ignored** / GPU smoke **25 passed** / build。
- release 构建：`release-build.ps1` 成功（NSIS 安装包 + 便携 zip，`custom-protocol` 指纹校验通过）。
  - `NanaShot-Setup-0.1.11-x64.exe`（17,511,479 B）SHA256 `0fc669950620bde9cc6d087e3a348da36148cee26762ddcaeb9f8f4116de0d64`
  - 便携主 exe SHA256 `44e39315256bd09be7a734bd1c5a500f7eb3bce60d4132166cbd354046f6c409`
  - `NanaShot-0.1.11-windows-x64-portable.zip`（SHA256 见 GitHub Release 资产与 `发布产物/编译产物`）
- release 安装版：silent 安装 0.1.11 成功，`%LOCALAPPDATA%\NanaShot\NanaShot.exe` 版本 0.1.11；启动日志确认 `进程启动 v0.1.11`，当前进程运行正常。剪贴板探测使用同一源码的 `core::clipboard::copy_bgra8` 直接调用验证（未注入热键/未打断用户操作）；release-build 校验通过。
- 用户设置保持原值（默认命名模板、保存目录默认、进入标记界面）。

---

## 0.1.10 — 修复复制结果粘贴黑屏（剪贴板 CF_PNG 固定 8bit）（2026-12-30）

> **状态**：已发布 GitHub Release `v0.1.10`（安装包未代码签名）。包含 0.1.9 的全部改动。

### 修复：复制到剪贴板后部分应用粘贴显示黑屏

- **根因**：默认 PNG 色深设置为 16bit；`copy_capture` 写入剪贴板 `CF_PNG` 时沿用了设置位深，直接放入 **16bit RGBA PNG**。Windows 剪贴板 `PNG` 是 SDR 8bit 互操作格式，部分粘贴端（聊天/办公/部分浏览器等）不能正确解码 16bit RGBA PNG，会显示成黑图或透明；同一份复制里的 `CF_DIBV5` 是 8bit，所以只认 DIB 的程序正常，stash 显示问题取决于应用优先取哪个格式。
- 修复：**剪贴板 `CF_PNG` 恒为 8bit**（`encode_prepared_png(&prep, 8)`），与 `CF_DIBV5` 同源；保存文件仍按 `pngDepth` 设置写 16bit PNG，互不影响。
- 同步日志/注释说明：剪贴板为 SDR 8bit 交换域，不再随 pngDepth 放 16bit 剪贴板 PNG。

### 验证

- 复现实测（修复前安装版 0.1.9）：复制后直接读取剪贴板 `CF_PNG`，IHDR 为 `bitdepth=16, colortype=6`（16bit RGBA）；`CF_DIBV5` 为 8bit。
- 修复后开发版真实复制实测：`CF_PNG` IHDR `bitdepth=8, colortype=6`；PNG 与 DIBV5 采样均值一致（均 26.92，alpha 全 255，非黑），与界面结果图逐像素均值一致（1000×700，mean=26.92，min=12，max=204，无全黑透明）。
- 回归守卫新增第 59 条（共 **69 条**）：剪贴板 CF_PNG 恒 8bit，且 copy 路径不再使用 `pngDepth` 编码剪贴板 PNG。
- `verify-all.ps1`（应用 0.1.10）：全过——vue-tsc / screen-ui / check-motion / check-known-defects **69** / clippy `-D warnings` / cargo test **296 passed / 25 ignored** / GPU smoke **25 passed** / build。
- release 构建：`release-build.ps1` 成功（NSIS 安装包 + 便携 zip，`custom-protocol` 指纹校验通过）。
  - `NanaShot-Setup-0.1.10-x64.exe`（17,509,147 B）SHA256 `f29be1a0d97030d98093d11de4ca64b55dfddacf54f4eb4bc97a9184de69ec6b`
  - 便携主 exe SHA256 `a7c287da89a380e12e1c214129b7be348605a0e8d1c5141c8db4f8df55e42b5f`
  - `NanaShot-0.1.10-windows-x64-portable.zip`（SHA256 见 GitHub Release 资产与 `发布产物/编译产物`）
- release 安装版：silent 安装 0.1.10 成功，`%LOCALAPPDATA%\NanaShot\NanaShot.exe` 版本 0.1.10；启动日志确认 `进程启动 v0.1.10`，当前进程运行正常。剪贴板修复在开发版实机核对（见上：`CF_PNG bitdepth=8`、PNG 与 DIBV5 同均值 26.92、无黑像素、alpha 全 255）；release 与该开发版为同一份修复代码（release-build 校验通过）。release 端复制按钮测试期间因用户正在操作 / 测试脚本误触快捷键而中止，未继续注入输入。
- 测试后用户设置已恢复原值（默认命名模板、保存目录默认、进入标记界面）。

---

## 0.1.9 — 选择确认后：进入标记界面 / 直接退出（2026-12-29）

> **状态**：已发布 GitHub Release `v0.1.9`（安装包未代码签名）。包含 0.1.8 的全部改动。

### 新增：设置页「选择确认后」两档模式

- 设置页 →「截图」：新增「选择确认后」分段开关，两项：
  - **进入标记界面**（默认）：保持现有行为——框选/窗口/全屏确认后进入过渡与标记界面。
  - **直接退出**：确认选区后不进入标记界面，而是按**当前默认保存设置**（保存目录、子目录/文件名模板、PNG/JXR/TIFF 格式与色彩处理设置、默认映射结论）保存成品图，然后直接关闭会话；就像在标记界面点完「保存」后自动关闭面板。
- 行为与边界：
  - 统一在 `confirmSelection` 的唯一确认入口生效，区域（矩形/椭圆/自由形）、窗口点击、全屏（顶部「全屏截图」或全屏模式 Enter）全部走同一路径。
  - 后端设置新增 `confirmDirectExit`（默认 `false`），旧配置文件缺省自动为 `false`，保持进入标记界面；设置页点击即落盘、即生效。
  - 直接退出复用标记界面「保存」的同一套默认链路：`region_resolve` 决定内容类型 → 按默认意图（HDR 内容全映射、纯 SDR 不映射、默认视图）生成 display plan → 无标注 `save_capture` → `dismiss_session`；输出文件名/目录/格式与默认保存一致。
  - **保存失败不丢图**：直接退出保存失败时提示「默认保存失败，已进入标记界面」并回退走现有标记流程，保留成品图供继续标注/重试保存。
  - 无标注元素；直接退出成功后不保留 Toast/面板，后台日志记录 `确认后直接退出：默认保存成功（…）→ 关闭会话`。
- 回归守卫新增第 58 条（共 **68 条**）：校验设置默认值、UI 两项文案、直接保存走默认 plan/无标注/dismiss、失败回退文案与逻辑。

### 验证

- 设置页实测：默认「进入标记界面」激活；点击「直接退出」立即切换并落盘 `confirmDirectExit=true`，点击回来恢复 `false`。
- 开发版真实输入实测（设置测试保存目录、文件名模板 `直接退出_{日期}_{时间}`）：
  - 区域：Shift+F1 → 真实鼠标框选 1000×700 → Enter → 未进入标记界面，保存 `direct-exit-test\直接退出_2026-12-29_173253.png`（280,517 B）并自动关闭会话；日志 `确认后直接退出：默认保存成功（PNG）→ 关闭会话`。
  - 全屏：顶部「全屏截图」→ 自动确认 → 保存 `全屏直出_2026-12-29_173408.png`（3,360,457 B，2880×1800 PNG）并关闭；日志 `[save] fullscreen ...` + `dismiss_session`。
  - 窗口：顶部「窗口截图」→ 真实鼠标点击目标窗口 → 保存 `窗口直出_2026-12-29_173423.png`（1,017,201 B，2346×1221 PNG）并关闭；日志 `[window] 点击确认` + `[save] window ...`。
- 默认模式回归：`confirmDirectExit=false` 时 Shift+F1 → 框选 → Enter 后正常进入 `capturing → placing → marking`（过渡 380ms），文件数不增加，不自动保存；标记界面保持。
- 失败回退实测：把保存目录指向已存在文件，直接退出保存报错后自动进入标记界面（`capturing → placing → marking`），错误日志 `默认保存失败 → 回退进入标记界面: 创建保存目录 ... 失败`；未丢图。
- `verify-all.ps1`（应用 0.1.9）：全过——vue-tsc / screen-ui / check-motion / check-known-defects **68** / clippy `-D warnings` / cargo test **296 passed / 25 ignored** / GPU smoke **25 passed** / build。
- release 构建：`release-build.ps1` 成功（NSIS 安装包 + 便携 zip，`custom-protocol` 指纹校验通过）。
  - `NanaShot-Setup-0.1.9-x64.exe`（17,512,406 B）SHA256 `77ee1bd9a2145b299b7b8cbddf0155a259642bc8b87f6640ea4f78d5f799981a`
  - 便携主 exe SHA256 `f359a127c5f719a154986663c7fa7dfa02a2d11bc843a24304ee6c0d30482c78`
  - `NanaShot-0.1.9-windows-x64-portable.zip`（SHA256 见 GitHub Release 资产与 `发布产物/编译产物`）
- **release 安装版实机**（silent 安装 0.1.9 → `%LOCALAPPDATA%\NanaShot\NanaShot.exe` 版本 0.1.9）：
  - 设置页 →「截图」：默认「进入标记界面」激活；真实点击「直接退出」立即切换并落盘 `confirmDirectExit=true`。
  - 区域直接退出：真实 Shift+F1 → 真实鼠标框选 1000×700 → Enter → 不进入标记，保存 `release-0.1.9-test\发布直出_2026-12-29_174213.png`（913,697 B）并自动关闭；日志 `confirm：ready → capturing` → `确认后直接退出：默认保存成功（PNG）→ 关闭会话`。
  - 全屏直接退出：真实 Shift+F1 → 点击顶栏「全屏截图」→ 自动确认 → 保存 `release-0.1.9-test\发布全屏_2026-12-29_174226.png`（5,340,427 B，2880×1800 PNG）并关闭；日志 `捕获模式切换为 fullscreen` + `[save] fullscreen ...` + `dismiss_session`。
  - 测试后设置已恢复默认（进入标记界面、默认命名模板、保存目录默认）。
- 测试后设置已恢复默认（进入标记界面）。

---

## 0.1.8 — 修复空闲鼠标闪烁与开机自启争用（2026-12-28）

> **状态**：已发布 GitHub Release `v0.1.8`（安装包未代码签名）。包含 0.1.7 的全部改动。

### 修复：日常空闲鼠标闪烁 / 常驻 GPU 负担

- **根因**：P1-b「降频预热」默认 `NLS_WGC_PREWARM_REFRESH_MS=3000`，空闲时每 3 秒执行一次 `CreateFreeThreaded → StartCapture → 取一帧 → 停流`。实测日志单日刷新 **2.5 万次**，并出现上千条「间歇刷新取帧超时（200ms，起流后无帧）」WARN（12-27 单日 1,743 条 / 12-26 WARN 日志 938 KB）。周期性的 WGC 起流/停流会让部分显卡驱动的硬件鼠标光标闪烁；同时持续占用 GPU/DWM，开机登录阶段也与其他启动程序争用资源。
- 修复：**默认关闭周期性 WGC 探针（`DEFAULT_PREWARM_REFRESH_MS = 0`）**。空闲 800ms 后停流，待机零 WGC 抓帧；首次热键按需起流重建（开发版实测约 10–30ms）。仍可用 `NLS_WGC_PREWARM_REFRESH_MS` 显式开启用于调试/对照。

### 修复：开机自启导致其他应用启动失败/缓慢

- **根因**：`--autostart` 登录自启路径此前与正常启动完全一样：立即创建 WGC 常驻会话并开始预热、overlay 就绪后预创建第二个 WebView2（设置窗），同时任务在登录后仅 10s 启动；登录高负载阶段与其他自启程序争 GPU/CPU/WebView2 初始化资源。
- 修复：
  - `--autostart` 路径**不创建 WGC 预热线程**（不建池、不探针、不预热着色器）；首次截图按需懒建（实测成功）。
  - `--autostart` 路径**不预建设置窗**（不创建第二个 WebView2）；设置窗仍按需惰性创建，首次打开设置可用。
  - 开机自启任务登录延迟默认 **PT10S → PT30S**；release 版启动时会在已提升权限且任务动作指向当前 exe 的前提下，自动迁移既有任务到 PT30S（debug/便携版不会改错任务）。
  - 结果：开发版 `--autostart` 实测 `setup 完成 404 ms`（修复前约 2.6–4.9s，另有 WGC 建池 562ms 与设置窗预创建），无 WGC 预热、无设置窗预创建；首次 Shift+F1 懒建 WGC 并保存成功。

### 验证

- 开发版实测：正常启动日志 `间歇刷新 N=0ms，空闲停流阈值=800ms`；持续运行后无周期性 60s 预热日志/无 WGC 取帧超时 WARN。
- 开发版 `--autostart` 实测：无 `WGC 常驻会话建池`、无 `预创建设置窗`；热键懒建 WGC 成功并保存 `autostart-light-test\屏幕截图_2026-12-28_080904.png`（203,486 B）。
- `verify-all.ps1`（应用 0.1.8）：全过——vue-tsc / screen-ui / check-motion / check-known-defects **67** / clippy `-D warnings` / cargo test **296 passed / 25 ignored** / GPU smoke **25 passed** / build。
- release 构建：`release-build.ps1` 成功（NSIS 安装包 + 便携 zip，`custom-protocol` 指纹校验通过）。
  - `NanaShot-Setup-0.1.8-x64.exe`（17,513,574 B）SHA256 `6e07b3aa37d7cc93a592cc551ca0facbec5cb61caa6a4e92b8aad00feb4da8f7`
  - 便携主 exe SHA256 `7069262faff67927b53a11d09c2cc0fc37e05194a090ebd7598c34fc3a23bfe8`
  - `NanaShot-0.1.8-windows-x64-portable.zip`（SHA256 见 GitHub Release 资产与 `发布产物/编译产物`）
- release 安装版（silent 安装 0.1.8 → `%LOCALAPPDATA%\NanaShot\NanaShot.exe` 版本 0.1.8）：
  - 实际 `schtasks /Run /TN NanaShotAutostart` 走 `--autostart`：日志 `setup 完成 402 ms`，无 WGC 常驻建池/无周期性预热/无设置窗预创建；随后日志确认 `[autostart] 既有计划任务已迁移：登录延迟 PT30S`，任务 XML 的 Delay 从 `PT10S` 变为 `PT30S`。
  - 正常启动（安装版）：`setup 完成 353 ms`、预创建设置窗正常；控制器日志 `间歇刷新 N=0ms，空闲停流阈值=800ms`；运行 10s 后无任何周期性 WGC 预热/取帧超时日志（不再每 3s 抓一帧）。
  - release 实机抓帧保存：真实 `Shift+F1` → 真实鼠标框选 1000×700 → Enter → 保存成功：`release-0.1.8-test\屏幕截图_2026-12-28_081810.png`（423,496 B），日志 `backend=Wgc`、`session cap_ms=45`。
- 测试后设置已恢复默认推荐值。

---

## 0.1.7 — 外接显卡 / 多 GPU 热插拔与 WGC 设备恢复（2026-12-22）

> **状态**：已发布 GitHub Release `v0.1.7`（安装包未代码签名）。包含 0.1.6 的全部改动。

### 修复：外接显卡 / 混合显卡下的黑屏

- **根因**：WGC 的 D3D11 设备此前按显示器长期缓存；外接显卡接入/移除或 Lightroom 等重 GPU 负载触发驱动重置后，设备被暂停（`0x887A0005`）或首次帧池分配 OOM（`0x8007000E`）。旧逻辑在预热线程里每 3 秒复用同一个坏设备，首次热键又直接降级 DXGI，表现为唤醒黑屏；日志里同时可见 LrC 上第一次失败、第二次热键重建成功。
- 现在标准 DXGI/WGC 路径统一处理（不依赖 AMD / Intel / NVIDIA 厂商专用逻辑）：
  - **显示适配器热插拔通知**：向 Windows 注册 `GUID_DEVINTERFACE_DISPLAY_ADAPTER` 设备接口通知；外接显卡接入/移除时立即清空全部 WGC 缓存（显示器会话、窗口会话、D3D 设备、捕获项）、刷新显示器拓扑；若正处于截图会话则收口旧会话（旧快照失效），下一热键重建；800ms 后再做一次稳定态刷新。
  - **设备健康检查**：缓存 D3D11 设备使用前调用 `GetDeviceRemovedReason`，失败即丢弃并重建。
  - **首建 / 预热失败清坏设备**：显示器会话首建起流失败、预热起流失败都立即失效对应设备/捕获项/会话，不再每 3 秒撞同一个 paused 设备。
  - **首次抓帧重建重试**：WGC 起流失败时清缓存、等待 120ms 后用新设备重试一次，仍失败才降级 DXGI；窗口捕获快速路径失败也清会话重试一次。
  - **输出适配器 LUID 校验**：缓存设备记录实际 DXGI 适配器 LUID；重建会话时重新解析显示器当前输出所属适配器，LUID 变化即重建（即使 HMONITOR/矩形未变）。
  - **通用适配器选择**：标准 DXGI 枚举、跳过软件渲染适配器；按输出设备名优先（`\\.\\DISPLAYn`）、矩形兜底匹配；在输出所属适配器上以 `D3D11_CREATE_DEVICE_BGRA_SUPPORT` 创建设备；失败回退系统默认硬件适配器；日志记录选中适配器名称、Vendor/Device ID、显存、LUID。
- 说明：本机主屏实际由 Intel Arc 140T 驱动，外接 AMD RX 7800M 主要负责 Lightroom 等计算；WGC 应跟随主屏输出所属适配器（Intel），而不是盲目选外接卡。

### 验证

- 用户实机连续插拔外接显卡：日志确认显示适配器移除/接入通知均到达，清缓存后每次 `Shift+F1` 均以 `backend=Wgc` 成功重建（Lightroom 前台也成功），未再降级 DXGI。
- 开发版故障注入（模拟首次抓帧设备失效）→ 清缓存重建 → 真实抓帧/保存成功，`backend=Wgc`；注入代码已移除。
- 最终开发版真实 `Shift+F1` → 框选 → Enter → 保存成功：`adapter-selection-test\屏幕截图_2026-12-22_201545.png`（214,540 B），日志显示选中主屏所属 Intel Arc 140T；适配器名称/Vendor/Device/显存/LUID 记录正常。
- `cargo test --lib`：296 passed / 25 ignored；clippy `-D warnings` 通过；回归守卫 **66 条**通过（包含 WGC 设备恢复、热插拔通知、缓存全失效与适配器选择守卫）。
- `verify-all.ps1`（应用 0.1.7）：全过——vue-tsc / screen-ui / check-motion / check-known-defects **66** / clippy `-D warnings` / cargo test **296 passed / 25 ignored** / GPU smoke **25 passed** / build。
- release 构建：`release-build.ps1` 成功（NSIS 安装包 + 便携 zip，`custom-protocol` 指纹校验通过）。
  - `NanaShot-Setup-0.1.7-x64.exe`（17,492,246 B）SHA256 `a63706f1dbdf93802d61a9e106dd423e703a5e0f70919a168522c4ce50fb942c`
  - 便携主 exe SHA256 `432a7091cd3ef6355678df605ebf1679fa9244a3e5f3faeb2c11e94511efd6b1`
  - `NanaShot-0.1.7-windows-x64-portable.zip`（SHA256 见 GitHub Release 资产与 `发布产物/编译产物`）
- release 安装版实机：silent 安装 0.1.7 → `%LOCALAPPDATA%\NanaShot\NanaShot.exe` 版本 0.1.7 → 启动 URL `http://tauri.localhost/`（未监听 1420）→ 日志确认显示适配器热插拔通知注册、D3D11 设备选中主屏所属 Intel Arc 140T（Vendor 0x8086 Device 0x7D51）→ 设置页模板 `屏幕截图_{日期}_{时间}`、预览 `屏幕截图_2026-12-22_203106.png`、无正则。
- release 安装版真实抓帧：Shift+F1 → 真实鼠标框选 1000×700 → Enter → 保存成功：`D:\dsh_data\readme-shots\fast\release-0.1.7-test\屏幕截图_2026-12-22_203122.png`（271,320 B），日志 `backend=Wgc`；测试后设置已恢复默认推荐值。

---

## 0.1.6 — 统一命名输入、实时预览与设置页整理（2026-12-17）

> **状态**：已发布 GitHub Release `v0.1.6`（安装包未代码签名）。包含 0.1.1–0.1.5 的全部修复与改动。

### 新增

- **统一的胶囊输入框**（文件名与分类规则共用 `TemplateEditor.vue`）：14 个内置变量（日期/时间/年月日时分秒/应用名/窗口标题/显示器名/屏幕/模式/序号）。点下方变量按钮插入胶囊；胶囊只显示键名，不带花括号。同一模板内每个内置变量只允许一次，已插入的变量按钮显示绿色选中高亮（不是灰显），删除胶囊后恢复可选。手动输入的英文花括号按普通文字保留（存储转义为 `{{`/`}}`，显示还原为 `{`/`}`），只有点按钮插入的才是变量。
- **文件名实时预览**：输入框正下方显示按当前模板渲染的文件名；后端 `preview_filename` 与真实保存共用同一渲染核心。示例上下文为 `chrome` / `哔哩哔哩 - 某个视频 - Google Chrome` / `区域`；模板变化短防抖刷新，不依赖失焦。
- **默认命名**：空模板或渲染结果为空时回退为 `屏幕截图_YYYY-MM-DD_HHMMSS`（不再带截图模式）；默认模板为 `屏幕截图_{日期}_{时间}`。`{模式}` 仍保留为可选变量。
- **运行权限 / 提权重启**：设置 → 系统新增运行权限卡片；普通权限可点「提权重启」，经 UAC 启动带 `--elevate-relaunch <旧PID>` 的新管理员实例，新实例等旧实例退出释放单实例互斥体后再启动；已是管理员按钮禁用；取消 UAC 时旧实例继续运行。
- **系统页归位**：开机自启从截图页移到系统页（系统：运行权限、开机自启、强制退出、日志）。
- **设置页层级整理**：精简输出格式、分类与命名的说明文字；正则不再单列或嵌套为独立板块（见下）。
- **悬停与滚动条统一**：设置页与标记界面共享自定义悬停提示（`src/hoverTip.ts` + `.nahida-hover-tip`，900ms、同材质/字号/边框、上/下翻转，接管原生 `title`）；可点控件悬停统一为 `--nahida-hover-green` 淡洗底，不改边框/尺寸/字重；设置页滚动条改为近似 macOS overlay 的细圆头半透明样式（无轨道、无箭头）。

### 评估后撤除

- **命名正则**：开发中曾实现仅对窗口标题/应用名提取的「文件命名正则」独立卡片，以及内联折叠的「正则提取」（`r1` / `r1.命名组` / 替换 / flags / 实时预览）。评估结论：窄范围提取价值有限，其余内置变量是结构化值，硬套正则无意义；若扩展为全上下文 + 多条规则 + 可保存预设，会演变成独立的命名规则引擎，超出截图工具体量与主次。**本版不提供正则**：已撤除 `regex` 直接依赖、`name_regex_*` 设置字段、`name_regex_vars*`、`r1`/命名组及全部正则 UI/样式/测试；旧设置中的 `nameRegex*` 字段会被忽略。完整复盘见 `docs/5-历史/19-开发史与口径台账.md`。

### 修复

- **模板输入与设置回读竞态**：点击变量后立即打字曾被旧的设置回读覆盖。现在使用 500ms 输入防抖提交、失焦立即提交、聚焦期间忽略旧的 model 回读、设置 patch 串行队列，避免刚输入的文字被冲掉。
- **点击变量不再自动插入空格**（之前可能悄悄改变文件名）；胶囊在光标处插入，Backspace/Delete 整块删除。
- **清理此前自动化测试误加的重复 `{日期}{时间}`**；文件名模板恢复为默认推荐值 `屏幕截图_{日期}_{时间}`。

### 验证

- `verify-all.ps1`（应用 0.1.6）：全过——vue-tsc / screen-ui / check-motion / check-known-defects **65** / clippy `-D warnings` / cargo test **296 passed / 25 ignored** / GPU smoke **25 passed** / build。
- release 构建：`release-build.ps1` 成功（NSIS 安装包 + 便携 zip，`custom-protocol` 指纹校验通过）。
  - `NanaShot-Setup-0.1.6-x64.exe`（17,507,876 B）SHA256 `3c8f18f39f8d0822d3e3431c8a9be899847942e3ed0cb310ff4644e14318dee0`
  - `NanaShot-0.1.6-windows-x64-portable.zip`（发布包 SHA256 见 GitHub Release 资产与 `发布产物/编译产物`）
  - 便携主 exe SHA256 `8717104fdc238d8fed6bc7dfc3eea2b56279b15d8ed7df8a7f523eacc79dbd13`
- release 安装版实机：silent 安装 exit 0 → 安装目录 `%LOCALAPPDATA%\NanaShot\NanaShot.exe` 文件版本 0.1.6 → 启动后 CDP 页面 URL 为 `http://tauri.localhost/`（未监听 1420 dev 端口）→ 设置保存页无正则、模板 `屏幕截图_{日期}_{时间}`、预览 `屏幕截图_2026-12-17_140551.png`、已用变量按钮绿色选中。
- release 实机真实输入：Shift+F1 → 真实鼠标框选 1000×700 → Enter → 真实鼠标点击保存；分类 `验收_{应用名}/{{日期}}`、文件名 `验收_{应用名}_{模式}_{日期}_{时间}_字面{{日期}}` → `D:\dsh_data\readme-shots\fast\release-e2e-20261217\验收_DeepSeek Harness\{日期}\验收_DeepSeek Harness_区域_2026-12-17_140614_字面{日期}.png`（478,084 B）；随后 Shift+F2 快速截屏 → 同目录 `验收_DeepSeek Harness_全屏_2026-12-17_140623_字面{日期}.png`（2,534,892 B，纯 SDR 只出 PNG）。测试后设置恢复为默认推荐模板 `屏幕截图_{日期}_{时间}`、分类空、保存目录默认。
- 开发版实机（真实 Shift+F1 → 真实鼠标框选 1000×700 → Enter → 真实鼠标点击保存）：
  - 自定义分类 `归类_{应用名}/层级_{年}_{月}`、文件名 `命名_{应用名}_{模式}_{日期}_{时间}_字面{{日期}}` → `D:\\dsh_data\\readme-shots\\fast\\naming-e2e-20261217\\归类_WindowsTerminal\\层级_2026_12\\命名_WindowsTerminal_区域_2026-12-17_133943_字面{日期}.png`（367,733 B）。
  - 空分类、空文件名 → `D:\\dsh_data\\readme-shots\\fast\\naming-e2e-default-20261217\\屏幕截图_2026-12-17_134019.png`（492,365 B，平铺、无模式）。
- 开发版门禁：`cargo test --lib` 296 passed / 25 ignored；clippy 通过；`vue-tsc --noEmit` 通过；`check-known-defects.ps1` 65 条通过。

---

## 0.1.5 — 快速截屏独立保存格式设置（2026-12-17）

> **状态**：本地构建并验证；GitHub Release `v0.1.5`（安装包未代码签名）。0.1.1–0.1.4 的修复全部包含。

### 新增

- **快速截屏（Shift+F2）独立 HDR 输出格式 `burstFormats`**：不再共用普通截图的 `hdrFormats`，因为连拍 JXR 约 80MB/张、TIFF f32 约 25MB+/张，会很快占满磁盘。
  - 默认 **仅 PNG**（省空间）；设置 → 保存 → 输出格式 →「快速截屏 HDR 输出」可独立勾选 JXR / TIFF（至少一项；全不勾钳回 PNG）。
  - 普通截图保留原「普通截图 HDR 输出」`hdrFormats` 设置不变；TIFF 位深仍为共用设置（任一 TIFF 勾选时显示）。
  - 连拍 worker 的预建格式目录与格式门控全部改读 `cfg.burst_formats`；HDR 内容 + 勾选 JXR/TIFF 才输出 HDR 原件 + PNG；SDR 内容仍只 PNG。
  - 新增配置默认/守卫（#53）与 `burst_formats_default_png_only` 单测；设置页新增独立多选组。

### 验证

- `verify-all.ps1`（应用 0.1.5）全过：vue-tsc / screen-ui 15 / check-motion 8 / check-known-defects **63** / clippy `-D warnings` / cargo test **293 passed / 25 ignored** / GPU smoke 25 / build。
- 运行验证：0.1.5 本机启动；设置 → 保存 → 输出格式显示两组独立多选——普通截图 `PNG/JXR/TIFF = true/true/true`，快速截屏 `PNG/JXR/TIFF = true/false/false`。点击快速截屏 JXR → `settings.json` 的 `burstFormats={png:true,jxr:true,tiff:false}` 落盘，同时 `hdrFormats` 保持 `png:true,jxr:true,tiff:true` 不变；再点一次恢复默认 PNG-only。0.1.5 silent 安装 → 启动/单实例 → 生成安装目录 `logs/` → 卸载后安装目录（含日志）删除，通过。

---

## 0.1.4 — 快速截屏 HDR 输出 + 设置分类规则落盘（2026-12-17）

> **状态**：本地构建并验证；GitHub Release `v0.1.4`（安装包未代码签名）。0.1.1–0.1.3 的修复全部包含。

### 修复

- **快速截屏（Shift+F2）HDR 内容仍只 PNG**：`final_domain_from_frame` 走 `domain_base(raw,…,overrides=None)` → `merge_domain_base` 按 `base_kind=Hdr` 的默认档又把它全映射成 SDR → 判域 Sdr → 只 PNG。新增 `domain_base_no_map()`，逐屏显式 `mapping=(false,false)`，把 raw/sdr_gain 写回判定底图（不钳 1）；连拍全不映射 + 域判定现在真正能输出勾选的 JXR/TIFF + PNG（SDR 内容仍只 PNG，因为域 Sdr）。
- **设置 → 保存 → 分类规则标签点击没反应 / 输入不落盘**：`SettingsPatch.subfolder_template` 有字段但 `ConfigState::update()` 漏了消费；patch 被忽略，回读把输入框重置为空。已补 `if let Some(subfolder_template) = patch.subfolder_template { s.subfolder_template = … }`，按日期 / 按应用 / 日期+应用 / 清空现在立即写入并持久化（快速截屏的分类子文件夹也随此生效）。
- 设置页保存的「HDR 内容输出」文案更新：普通截图与快速截屏共用；HDR 内容在 HDR 预览下出勾选的 JXR/TIFF + PNG；以 SDR 看 + 全映射只 PNG；SDR 内容始终只 PNG。

### 验证

- 单测新增 `no_map_domain_base_restores_raw_over_sdr`；守卫 #51 扩展检查 `domain_base_no_map`；新增守卫 #52 锁 `subfolder_template` 被 update 应用。
- `verify-all.ps1`（应用 0.1.4）全过：vue-tsc / screen-ui 15 / check-motion 8 / check-known-defects **62** / clippy `-D warnings` / cargo test **292 passed / 25 ignored** / GPU smoke 25 / build。
- 运行验证：0.1.4 本机启动；设置 → 保存 → 分类规则「按日期」点击后输入框立即变为 `{日期}` 且 `subfolderTemplate` 落盘；「清空」同样立即生效并持久化。快速截屏本机当前为 SDR 画面（纯 SDR → 仅 PNG 的正确分支）；HDR 连拍域判定底图由 `no_map_domain_base_restores_raw_over_sdr` 单测及守卫覆盖。0.1.4 silent 安装 → 启动/单实例 → 生成安装目录 `logs/` → 卸载后安装目录（含日志）删除，通过。

---

## 0.1.3 — 修正最终域判定仍按 PNG 映射底图（2026-12-17）

> **状态**：本地构建并验证；GitHub Release `v0.1.3`（安装包未代码签名）。0.1.1/0.1.2 的修复全部包含。

### 修复

- **0.1.2 仍会出现“亮场景只 PNG、暗场景有 HDR 容器”**：0.1.2 把 **F 的格式门控**改成取生效映射，但 `final_domain()` 计算最终域时仍用 `plan.screen_overrides()`（PNG 导出链按 M=全映射的映射底图）。HDR 预览下 M 仍默认全映射 → 亮场景被压进 SDR 后判定为 SDR 域 → F 只能出 PNG；暗场景因映射后仍有负分量/超色域偶然判回 HDR → 三格式。表现就是“针对某些画面”。
- 修复：`SavePlan` 新增 `effective_screen_overrides()`——**F 的域判定底图只取生效映射**（HDR 预览 / SDR 内容按 raw 不映射）；PNG 导出链仍用原 `screen_overrides()` 按 M 做正常 SDR 色调映射（两份映射职责分离，不再互相污染）。
- `final_domain()` 改用 `plan.effective_screen_overrides()`；新增单测 `final_domain_overrides_use_effective_mapping_not_png_mapping`；守卫 #51 扩展检查。

### 验证

- 单测：HDR 预览 + M=All 时 PNG 导出仍映射（`screen_overrides` mapped=true），但 F 的域判定底图不映射（`effective_screen_overrides` mapped=false）。
- `verify-all.ps1`（应用 0.1.3）全过：vue-tsc / screen-ui 15 / check-motion 8 / check-known-defects **61** / clippy `-D warnings` / cargo test **291 passed / 25 ignored** / GPU smoke 25 / build。
- 运行验证：0.1.3 本机启动，SDR 画面（SDR 域）保存仍只 PNG（`F：映射档=None × 最终域=Sdr → 仅 PNG`，正确分支）；HDR 分支由 display 矩阵 + `save_plan_mapping_tier_uses_effective_mapping` + `final_domain_overrides_use_effective_mapping_not_png_mapping` 单测覆盖。silent 安装 → 启动/单实例 → 生成安装目录 `logs/` → 卸载后安装目录（含日志）删除，通过。

---

## 0.1.2 — 修正 HDR 预览保存格式门控（2026-12-17）

> **状态**：本地构建并验证；GitHub Release `v0.1.2`（安装包未代码签名）。0.1.1 的修复全部包含。

### 修复

- **HDR 预览下保存只剩 PNG（0.1.1 引入/延续的规则错误）**：0.1.1 的 F（保存格式）直接取 M 取档：HDR 内容默认 M=全映射，即使显示在 **HDR 预览**，`plan`/`SavePlan` 仍按 All 把输出裁剪为仅 PNG。按用户澄清：**全映射只对应“HDR 内容以 SDR 看（或落 SDR 屏）”**；HDR 预览不映射，SDR 内容本身在 SDR 域也不映射。
  - `display::plan`：`mappingEffective := content_hdr && (view=SDR || 屏为 SDR)`；HDR 预览/SDR 内容不生效。
  - `display::plan` 与 `SavePlan::mapping_tier`：F 只取**生效映射档**（未生效屏按全不映射/None 参与聚合）→ HDR 预览下 HDR 内容按全不映射 + 最终域判定：**PNG + 勾选的 JXR/TIFF**；SDR 域仍只 PNG。
  - 前端 `planArg` 下发 `mappingEffective`（`SaveScreenPlan` 旧调用缺省 true 保持兼容）；PNG 导出映射仅 HDR 内容按 M 取档（SDR 内容恒不映射）。
  - 测试：更新 display 映射矩阵；新增 `save_plan_mapping_tier_uses_effective_mapping`；新增守卫 #51。

### 验证

- 映射单测/保存单测通过：HDR 预览 + 全映射 → 域 HDR 输出 all；HDR→SDR 全映射 → 仅 PNG；SDR 内容不映射（域 SDR → 仅 PNG）。
- `verify-all.ps1`（应用 0.1.2）全过：vue-tsc / screen-ui 15 / check-motion 8 / check-known-defects **61** / clippy `-D warnings` / cargo test **290 passed / 25 ignored** / GPU smoke 25 / build。
- 运行验证：0.1.2 本机启动，SDR 画面（SDR 域）保存仍只 PNG、日志 `F：映射档=None × 最终域=Sdr → 仅 PNG`；HDR 分支由 display 矩阵与 `save_plan_mapping_tier_uses_effective_mapping` 单测验证。silent 安装 → 启动/单实例 → 生成安装目录 `logs/` → 卸载后安装目录（含日志）删除、设置保留，通过。

---

## 0.1.1 — 修复完成态工具栏点击与快速截屏 HDR 格式（2026-12-17）

> **状态**：本地构建并验证；GitHub Release `v0.1.1`（安装包未代码签名）。

### 修复

- **完成态标注工具栏按钮点击失效（保存/复制等点不动）**：`useSelection.onPointerDown` 在完成态只排除 `.bar/.dd-menu`；点在标注工具栏上会冒泡到根节点触发 `beginPan` 并 `setPointerCapture`，pointerup 落到 root、按钮 `click` 不触发。现复用中键平移的 UI 排除选择器（按钮/输入与全部 `.nahida-surface` 浮层：标注工具栏、子工具条、样式面板、提示条等），保存 / 复制 / 设置 / 映射 / HDR / 撤销等按钮恢复可点；新增静态回归守卫与 Rust 单测。
- **快速截屏（连拍，`Shift+F2`）没有 HDR 格式**：旧逻辑按 HDR 内容 → 全映射 → 仅 PNG；现无手动 M 档统一按「全不映射 + 最终域判定」：HDR 域且勾选 JXR / TIFF → 勾选的 HDR 容器 + PNG；SDR 域或未勾 HDR 容器 → 仅 PNG（PNG 仍按默认色调映射）。
- **NSIS 卸载清理日志**：新增 `src-tauri/nsis-hooks.nsh`（`installerHooks`），普通卸载时 `RMDir /r "$INSTDIR\logs"`，安装目录与日志一并删除，不残留空目录。
- **release 日志默认位置改为软件目录 `logs/`**：安装版 `%LOCALAPPDATA%\NanaShot\logs\`、便携版 exe 同目录 `logs\`、dev 仍项目根 `logs/`（用户自定义 `log_dir` 优先）。不再写 `%APPDATA%\com.nanashot.screenshot\logs`；普通卸载安装目录即一并删除日志。设置仍在 `%APPDATA%\com.nanashot.screenshot\settings.json`，WebView2 数据仍在 `%LOCALAPPDATA%\com.nanashot.screenshot\`。

### 验证

- 完成态 `保存` / `复制` 以真实鼠标事件（CDP）点击验证：`复制` 得到选区尺寸（1400×940）而非全屏，`保存` 落盘且 Toast 正常。
- 快速截屏导出门控单测：HDR 域 + 已勾选 HDR 容器 → PNG + JXR + TIFF；SDR 域 → 仅 PNG。
- release 日志目录：exe 同目录 `logs/`（安装版 `%LOCALAPPDATA%\NanaShot\logs\`）正常写入；AppData 日志目录不再新增写入；silent 安装 → 运行 → 卸载后安装目录（含 logs）删除，设置与旧 AppData 日志保留。
- 门禁（2026-12-17）：`verify-all.ps1` 全过——vue-tsc / screen-ui 15 / check-motion 8 / check-known-defects **60** / clippy `-D warnings` / cargo test **289 passed / 25 ignored** / GPU smoke 25 / build；应用版本 0.1.1（`check-version.ps1` 三处一致）。

---

## 0.1.0 — 首个公开发布版本（2026-12-16）

> **状态**：已发布 GitHub Release `v0.1.0`（仓库 `Knot-chord/NanaShot`，2026-12-16）；安装包未代码签名。0.1.0 安装包/便携/安装后 exe 的 silent 安装/卸载/启动/单实例/CDP prod（`http://tauri.localhost`）/图标提取均已验证（2026-12-16）。

### 发布收口（内部迭代 12.7.0 → 0.1.0，2026-12-16）

- **发布形态改为「单 exe NSIS 安装包 + 便携 zip」**：`tauri.conf.json` 启用 `bundle.active=true` /
  `targets=["nsis"]` / `externalBin=["binaries/hkswallow"]`，NSIS 为 currentUser + 简中/英文；
  安装到 `%LOCALAPPDATA%\NanaShot`（`NanaShot.exe` + `hkswallow.exe` + `uninstall.exe`；0.1.0 已实测 silent 安装/卸载/启动/单实例）。
  `release-build.ps1` / 根 `release.yml` 改为：构建两 bin → 复制 sidecar → `pnpm exec tauri build --bundles nsis --features custom-protocol`
  → 输出 `发布产物\NanaShot-Setup-<版本>-x64.exe`（顶层）与
  `发布产物\编译产物\`（平铺、每次覆盖；含 portable zip，版本号在文件名里）。旧 `发布产物\发布包\` 与 `dist-release/` 废弃；
  `src-tauri/binaries/` 为生成物，加入 `.gitignore`，不进仓库/源码包。
- **CI 使用默认 crates.io 源**：仓库根 `.cargo/config.toml` 为国内 rsproxy 镜像，GitHub Actions 上拉取 `wasi` 超时失败；`ci.yml` / `release.yml` 在 cargo 前删除仓库级配置、改用默认 crates.io（本地开发仍走 rsproxy）。
- **CI 工具链固定 Rust 1.96.0**：`rust-toolchain.toml` 与 `.github/workflows/{ci,release}.yml` 统一 pin `1.96.0`（与本地验证/发布构建一致），避免 `stable` 漂移后新 clippy 规则（如 `chunks_exact_to_as_chunks`）在 CI 报错。
- **修复 CI/干净源码构建缺 sidecar 源文件**：`bundle.externalBin` 要求 `src-tauri/binaries/hkswallow-x86_64-pc-windows-msvc.exe` 在 `cargo` 首次编译时就存在，而该目录是生成物且已 gitignore；CI（`ci.yml`）、release workflow 与 `release-build.ps1` 现在先创建空占位文件满足 tauri-build 的 `build.rs` 校验，构建出真实 `hkswallow.exe` 后再覆盖 sidecar（打包产物仍为真实 sidecar）。修复了首次 GitHub Actions 因 `resource path ... doesn't exist` 失败的问题。
- **修复发布 exe 漏 `custom-protocol` 回退 devUrl**（提交 `44d5a27`）：Tauri CLI 2.13.0 的 `tauri build` 不会自动启用本仓库的自定义 feature；`release-build.ps1` 与根 `release.yml` 的 `tauri build` 现显式传 `--features custom-protocol`，并在打包后断言 `bin-NanaShot` 指纹含该 feature；0.1.0 发布产物已据此重建（prod URL=`http://tauri.localhost`）。
- **品牌改名 NanaShot，版本 0.1.0**：产品名 / 主 exe / 安装包 / 便携 zip / 安装目录已更名为
  `NanaShot`、`NanaShot.exe`、`NanaShot-Setup-0.1.0-x64.exe`、`NanaShot-0.1.0-windows-x64-portable.zip`、
  `%LOCALAPPDATA%\NanaShot`；设计风格名仍为 **Nahida 设计风格**。三处版本号、发布脚本/CI、`index.html` 与用户可见字符串已同步；内部命名随后统一为 NanaShot：Cargo 包/库 `nanashot` / `nanashot_lib`、npm 包 `@nanashot/hdr-screenshot-standalone`（根 workspace `nanashot-code`）、`identifier` `com.nanashot.screenshot`、单实例互斥体 `Global\NanaShot.SingleInstance`、`bundle.publisher` `NanaShot`、版权行 `NanaShot contributors`。
- **旧名清理后的数据迁移**：设置改读 `%APPDATA%\com.nanashot.screenshot\settings.json`，日志改写同目录 `logs\`，WebView2 数据目录改为 `%LOCALAPPDATA%\com.nanashot.screenshot\`；本机已把旧设置复制迁移并保留旧目录（WebView2 缓存/标注样式不迁移，旧目录可手动清理）。0.1.0 产物已据此重建并验证。
- 根 `.github/workflows/` 新增 `ci.yml`（vue-tsc + vite build + clippy + cargo test；GPU smoke 不进 CI）与
  `release.yml`（`v*` 标签/手动；构建 NSIS 安装包 + 便携 zip；draft Release）；应用目录内嵌旧 workflows 已删除。
- 根 `LICENSE` = MIT；内置 HarmonyOS Sans 字体仍按其 `LICENSE-update.txt` 单独许可。
- `release-build.ps1` 输出到 `发布产物\编译产物\`（平铺；两 exe + LICENSE + 字体许可 +
  README/CHANGELOG/limitations + SHA256SUMS + manifest）并打 `NanaShot-<版本>-windows-x64-portable.zip`（不含 docs）。
- 技术文档重构为 `docs/` 新树（README 地图 + 1-产品与设计 … 5-历史；旧 6 篇与已退役 12 篇归入 `5-历史/旧版/`）；
  根 README/limitations 的文档链接与说明同步，移除“无 CI/无许可”。
- **文档补充**：新增 [`docs/4-工程与经验/20-Tauri与WebView2.md`](docs/4-工程与经验/20-Tauri与WebView2.md)（tauri.conf.json 逐字段、dev/production 构建链、WebView2 Runtime/数据目录/进程模型/参数/安全/排障与代码对应）；根 `README.md` 重写为“最短上手 + 一条龙 + 文档分工”；`docs/README.md` 文档地图补“每篇读它解决什么”；清理旧文档 21 引用并修复 14 目录树等过时处。
- 应用代码同步到 `refactor/logic @ c93b709`（含半透明光晕、预览交互等最新修复）；其后的 0.1.0 改名/默认热键/图标/旧名清理在 `baseline/p4` 的 `f3a4d1e`、`a32ed65` 落地。
- **未代码签名**：从 GitHub 下载安装包或 zip 后首次运行可能触发 SmartScreen“未知发布者”；
  README/limitations 已写明处理方式，未来可接入代码签名。
- **本地验证（2026-12-16，清理旧名后复验）**：`verify-all.ps1` 全绿（vue-tsc 0 错、screen-ui 15/15、
  check-motion 8 条、check-known-defects 59 条、clippy 0 警告、cargo test **288 passed / 25 ignored**、
  GPU smoke 25 passed、debug 构建与 exe 新鲜度通过；日志 `发布产物/验证/verify-all-20261216-cleanup.log`；
  改名前 `c93b709` 时点为 286，见下“验证”）；0.1.0 安装包 silent 安装/卸载、启动、
  单实例与便携 zip 哈希校验通过；旧名清理后重建并复验（metadata/Publisher、旧设置迁移、CDP prod）。

### 行为变更

- **默认主热键改为 `Shift+F1`，应用图标底色改为界面白 `#F6FAF7`**（2026-12-16）：
  连拍默认仍 `Shift+F2`、急停默认仍 `Ctrl+Alt+Esc`；已保存的用户设置不受影响。
- **保存格式跟随映射档**：设置未勾任何 HDR 容器（JXR/TIFF）时恒只 PNG、不判域；
  全映射只 PNG；全不映射在最终图（含标注）超出 SDR 域时出勾选的 HDR 容器 + PNG，否则只 PNG；
  部分映射出勾选的 HDR 容器 + PNG。域判定底图按映射档处理（全映射 mapped / 全不映射 raw /
  部分映射按掩膜），再合成标注后按像素判超 SDR，不再直接用 raw 帧判定。
- 保存格式判定收归 `core::display` 单一决策源；`save.rs` 不再自读 `hdr_formats` 裁剪格式。
- 设置页「HDR 内容输出」提示同步映射档绑定规则；README 补同一说明（`a4a9c72`）。

### 窗口模式与悬停（全后端 / 圆角 / 交接）

- **窗口模式 hover 全后端（`a093052`）**：hover 改为全后端——遮挡表 + 可见区域（可见且完全不透明判据）、
  亮区 hole、原生完整窗口边框与 DirectWrite 标题；前端 `winHover`/`win-frame`/`win-title`/
  `window_at_point` 全部删除；悬停时窗口可见部分恢复亮度，静止 0 Present。
- **WS_POPUP 应用窗参与遮挡（`3979a2d`）**：WS_POPUP 自绘主窗口（如微信）参与遮挡，不再被误当透明。
- **DWM 圆角与过渡（`ef0dec2`）**：hover 边框与可见区域 mask 按 DWM 圆角偏好适配（默认 8、ROUND 8、
  ROUNDSMALL 4、DONOTROUND/最大化/贴靠/全屏 0 逻辑px）；hover Enter/Switch/Leave 增加过渡动画。
- **hover 切换曲线与 1ms 定时器（`6c4368e`）**：hover Switch 几何改用统一 standard 曲线；渲染循环在 hover/hint 活跃期
  用 `timeBeginPeriod(1)`，空闲采样 tick p50 15.6→8.6ms。
- **hover 亮暗过渡与 DwmFlush 定拍（`3ef17e6`）**：hover 亮暗随框同时间线渐变（双遮罩 CSDim 权重，不逐拍重建 mask）；
  DwmFlush 对齐合成器节拍，消除 Present 连发堆积（单次切换 49→28 拍，app CPU 3.71%→1.87%）。
- **窗口确认亮区保持（`2096518`）**：窗口确认不再立即清 hover，亮区保持到结果层同帧接管
  （改前 48.5ms 全暗空档→0；确认前奏未延长）。

### 标注与预览交互（光晕环带 / 平移缩放 / 橡皮擦）

- **半透明标注光晕环带（`0225ad4`）**：选中/悬停光晕改为只画本体之外的一圈环带（外扩光晕 − 本体），
  不再叠涂本体；不透明本体选中不再被压暗（70%→100%），半透明标注选中/悬停保持自身
  opacity、与未选中逐值相同（不再发灰偏暗）；环带外缘/颜色/宽度与“高亮不参与映射、按映射后本体色绘制”的语义不变，
  保存/导出像素不变（GPU smoke 增半透明选中本体不变护栏）。
- **橡皮擦滚轮调大小（`39341e9`）**：橡皮擦支持纯滚轮调大小——`eraserWheel.ts` 归一累计（像素模式
  累计 100px 走一步，行/页一次一步），8~96 步进 4；画布与空白区都生效，滚轮不再同时平移；
  Ctrl+滚轮缩放、Shift+滚轮换轴不变。
- **中键平移与触控板缩放（`39341e9`）**：预览缩放后支持中键按住拖拽平移（仅空白/成品图/标注捕获层，UI 区域
  与左键标注不接管）；触控板捏合缩放灵敏度 ×5（像素模式 |deltaY|<40 判为触控板，
  鼠标滚轮手感不变），缩放语义/边界/双击复位不变。
- **中键平移闪动/跳位根治（`c93b709`）**：修复中键平移概率闪动/跳位——新增 `resultViewMath.ts` 纯函数；
  平移唯一写口 `panBy`（当前 pan+增量→当前 zoom 钳制）、`zoomAt` 按新 zoom 钳制；
  `panDrag` 记录 pointerId/捕获元素并加 `window.blur` 兜底，不再被其他指针打断；
  后端 `Cmd::ResultMove` 增单调 `seq`、`accept_move_seq` 丢弃乱序/旧 seq。

### 动效（统一令牌，`74d244f`）

- 唯一数字源 `src/motion/tokens.ts`，Rust `src-tauri/src/motion.rs` 镜像（守卫校验同值）；
  Apple 曲线 standard `cubic-bezier(0.25,0.1,0.25,1)`（CA 默认）/ enter `(0,0,0.58,1)`（CA Ease Out）/
  exit `(0.42,0,1,1)`（UIKit easeIn）；时长 fast 100 / base 200 / slow 220 / morph 380 /
  wake 140 / exit 120ms（另 quick 80 / state 160 / spring 320,140 / delay 60）。
- hover Enter/Switch 220ms、Leave 120ms；标题异键前半 exit 淡出/后半 enter 淡入；
  原生 DIM 渐入 100ms、退出渐隐 120ms；WinRT 过渡 morph 380ms 改 enter；WebView 原 M3 曲线统一改为
  Apple 曲线（观感变化见 `docs/5-历史/旧版/07-消费端-重构计划.md` §2.39）；`check-motion` 扩至 8 条。

### 性能与呈现（三模式共享路径 / 确认前奏 / 变换型边框）

- **三模式共享路径优化（`ae179bc`）**：着色器 DXBC 进程级缓存 + 启动后台预热
  （建链着色器编译 198–205ms→2.2–4.2ms；热键→overlay 362–380ms→171–244ms）、WGC 统一
  光标策略 + 探针让出（早期唤醒 capture 258–260ms→26–29ms）、remap 同键去重、压暗渐入
  DwmFlush 定拍（Present 31–33→11–12）、首帧上传直传（14.8–15→8–13.6ms）。
- **确认前奏去重/并行（`0dad8a4`）**：有效映射决定去重 + 原始帧 clone 与 mapped 构建并行；全屏确认前奏
  100→77ms，屏上“全亮反馈→开始缩”空档 ~95→42ms；唤醒固定成本未改。
- **矩形缩放过渡变换型边框（`c978f36`）**：全屏动画中段 60–90ms 停顿根因为边框 ShapeVisual 尺寸动画；矩形缩放
  过渡改廉价变换-only 边框（4 边 1D Scale + 4 固定半径弧角），1:1 窗口/区域保持原路径；
  实测 DwmFlush-only 120Hz 无长停顿。测量口径修正：GDI BitBlt 采样会压 DWM 帧率，
  动画期 DWM 节拍改用 DwmFlush-only 取证。
- **椭圆/自由形缩放过渡变换型边框（`2096518`）**：椭圆/自由形缩放过渡同样扩展廉价变换边框（椭圆 128 段 3px 精灵段、
  自由形路径分段 + 圆角连接点）；自由形改前复现 64.5ms 停顿，改后 DwmFlush-only 120Hz 无长停顿。

### 界面（逐屏 UI / 提示条材质）

- **逐屏独立 UI 管理（`db0b902`）**：ScreenUi 帧（屏逻辑空间 + 该屏 scale）+ 坐标桥；
  NoticeHost/RegionBar/InvPanel 及 TopBar/Toolbar/StylePanel/PartialBar 等同族 UI 全部迁移，
  双屏实机通过（TV 上逻辑尺寸与主屏一致、锚在落点屏内）。
- **提示条材质统一（`10a1693`）**：提示条改用与标记工具栏相同的 `.nahida-surface` 材质/描边/阴影/墨色；
  error/warning/success 仅叠加 wash，不新增第三套色板。

### 开发（Vite watcher，`8690bfa`）

- `vite.config.ts` 增加 `server.watch.ignored`（`src-tauri/target`、`target`、`logs`、临时、
  `*.log`、`node_modules`、`.git`），修复 dev server 长时间空转 CPU 偏高；dev server 用完即关、
  按需启动（与应用独立 exe 互斥）。

### 呈现架构（WinRT Composition 迁移，已完成）

- **呈现层迁到 WinRT `Windows.UI.Composition`（第一步 `8da8540`）**：`hdr_layer` 的 target/surface
  由旧 DirectComposition 换成 `CreateDesktopWindowTarget` + Composition swapchain；旧 DComp
  device/target/visual 树与淡出移除；DQ/Compositor/target/surface 失败回退 ForHwnd 整帧路径。
- **取色胶囊恢复（第二步 `aacb740`）**：独立小 FP16 scRGB swapchain + 原 `PS_PICK_CAP`；
  尺寸变化才重建，移动只改 Offset，按胶囊所在屏 SDR 白锚定。
- **内容拆四层（第三步 `09651c1`）**：bg sharp（压暗+洞）+ bg blur + result（compose Tex_Final）
  + 边框 ShapeVisual（矩形/椭圆/自由，3px 恒定，边框在最上）；提供 `NLS_HDR_SPLIT_OFF=1`
  回退整帧 A/B 开关。
- **过渡动画走合成器时间线（第四步 `d66d2b8`）**：四层同一条 380ms 曲线；`StartAnimation` 后
  泵一次 DQ，动画期应用不逐帧 Present/recompose（实机 Present=0、recompose=0）。
- **收尾（第五步 `d4fd57d`）**：清理旧 DComp 残留（移除 `Win32_Graphics_DirectComposition` feature、
  删除旧 `clip_poc.rs`、更新历史注释）；WinRT DQ/target/surface/内容拆分四路失败注入验证回退到
  ForHwnd 整帧路径（不崩溃、保存/复制正常，注入已移除）；`NLS_HDR_ANIMLOG=1` 新增内容重建/
  姿态更新计数（rect 6 / ellipse 5 / free 4 轨）。单屏验收：动画期 Present=0、内容重建=0、
  收口后静止 >4s 0 Present。

### 修复

- **窗口保存/复制与部分映射（`61cbd6e`）**：窗口模式保存/复制统一走
  `build_gated`/`prepare_gated`（全不映射 raw PNG、全映射 mapped PNG、JXR/TIFF 永不映射；
  删除窗口专用 PNG/JXR/TIFF 构建路径），窗口模式部分映射禁用；实机通过。
- **切 HDR/SDR 闪旧帧（`b13fc47`）**：显示域与结果内容同帧原子提交；新增
  `ContentId(session,capture)`，会话切换时作废旧帧缓存。
- **自由形确认过渡卡顿（`7c8c0b3`）**：结果距离场 EDT 从渲染线程移到 place 预计算；
  最大帧间隔 128ms → 11.6ms。
- **框选拖动卡顿（`b991d0a`）**：遮罩/距离/弧长只在边框带内按行并行重建，矩形不建弧长表；
  小/中选区 >16.7ms 帧 0。残余：大选区椭圆/自由 p95 16–18ms。
- **前端可用性改读 plan 落点屏支持集（`db6a025`）**：`landingSupports` 由 `plan` 输出，
  删除前端 `screens.find(landing) ?? screens[0]` 回退；映射可用性保持覆盖屏口径。
- **落点屏只按鼠标位置（`654cf81`）**：去掉焦点回退；唤醒时用 `GetCursorPos` 命中显示器，
  光标解析失败回退主屏。
- **SDR 预览标注高亮三版（`5df9d1b`/`aa402f5`/`8feca27`）**：按用户裁定
  高亮移出内容映射链，作为独立 UI 光晕层在域映射后叠加；光晕墨色由映射后的本体颜色决定
  （HDR/raw 域保持 legacy 观感）；同时修正 SDR 预览在 HDR 屏上的标注基准域错配
  （`#808080×1` 曾约 3 倍过亮）。第三版取代前两版的映射域内补丁。
- **plan 复位/渲染顺序、Windows 编号、意图必填、删死字段（`c6e4471`）**：plan 随会话/阶段复位并先重算再渲染；删除
  `layout_ordinals`，统一 Windows 显示器编号 `display_num`；`PlanIntent` 全字段必填、
  `refresh` 无默认参数，删除 `screenView` 死字段，Rust `Intent` 去 `Default`。
- **视图唯一来源（`e1672f9`）**：`viewMode` 仅由 `plan.view` 派生，用户选择只写 `viewIntent`
  （未选=null）；删除前端默认视图推导、`viewTouched`、`setResultScreenHdr` 等；窗口模式也
  走 `region_resolve` 建立 plan；默认视图只看落点屏支持集（06 §1/§2）。

### 已知限制

- **自由形极端复杂度（仅记录、不适配）**：自由形图形复杂度离谱时虚线抽搐/卡；一般图形正常。
- **唤醒固定成本（仅记录，未做）**：每次唤醒重建 `hdr_layer` 时 `D3D11CreateDevice`
  30–39ms、WinRT/交换链后首个资源创建 ~36–63ms；未做跨会话共享设备/窗口。
- **WebView2 多屏 DPI 限制**：单 WebView 单一 `RasterizationScale`，多屏混合 DPI 下存在已知
  平台问题（WebView2Feedback #5253/#4826）；UI 侧已由逐屏独立管理（ScreenUi 帧，
  `db0b902`）在单 WebView 内补偿，平台限制本身仍在。
- **测量口径**：GDI BitBlt 屏幕采样会压 DWM 合成帧率（并发时 DwmFlush ~8.3ms→
  ~16.5–17.3ms）；动画期 DWM 节拍用 DwmFlush-only 取证（`docs/5-历史/旧版/07-消费端-重构计划.md` §2.46）。
- **用户验收状态（2026-12-16）**：窗口亮区保持与椭圆/自由形变换型边框（`2096518`）以及半透明光晕、橡皮擦滚轮、预览平移、平移跳位（`0225ad4`/`39341e9`/`c93b709`）
  均已实机确认通过（光晕/橡皮擦/预览平移无反馈问题，平移跳位修复后确认）；自由形极端复杂度用户明确不做。
- **未测**：其它缩放组合（本机无环境）；非标注意义的独立 HDR 视频/游戏夹具。双 HDR 理论支持、
  用户确认暂不测试。

### 验证

- `verify-all.ps1` 全过（**历史：改名前代码基线 `c93b709`；当时 286 unit**；清理旧名后 2026-12-16 复验为 288 passed / 25 ignored，见上）：**286 unit / 25 GPU smoke / 守卫 59 / check-motion 8 /
  screen-ui 15 / clippy / vue-tsc / build(含 exe 新鲜度)**（`D:\dsh_data\d57-evidence\verify-all.log`；
  光晕/预览交互批次为 `D:\dsh_data\d54-d56-evidence\verify-all.log`，窗口亮区/变换边框批次为 `D:\dsh_data\d52-d53-evidence\verify-all.log`）。
- 实机（单屏 2880×1800 HDR 开，SDR 白 240）：全映射 HDR 内容→只 PNG；全不映射 HDR→PNG+JXR+TIFF；
  全不映射 SDR 域→只 PNG；部分映射→HDR+PNG；设置不勾 HDR→只 PNG。
- WinRT 时间线动画实机：动画期 Present=0 / recompose=0；框选实机：小/中选区 >16.7ms 帧 0，
  大选区椭圆/自由 p95 16–18ms（残余）。
- 跨屏补测（2026-12-15）：`docs/5-历史/旧版/07-消费端-重构计划.md` §2.28 八项（逐屏映射/几何/PNG/JXR/TIFF/部分映射/过渡动画/选区边框提示/
  唤醒落副屏按鼠标位置）+ `§2.33` 剩余两项（全不映射 + 域 HDR、真 HDR 内容）通过；
  逐屏独立 UI 管理已由 `db0b902` 修复并双屏实机通过（含 PartialBar/InvPanel 展开面板）；
  独立 HDR 视频/游戏夹具未测。
- 标注高亮实机双屏：HDR 预览与 SDR 预览（HDR 屏）同色本体逐像素相同；GPU 读回 SDR 预览标注
  基准域修正后灰 0.648（修复前 1.942）；regions 混合拓扑由 GPU smoke 覆盖。
- 双屏提示条 DPI 实测：TopBar/Toolbar/StylePanel 通过；NoticeHost 与 RegionBar/InvPanel 问题
  当次登记为逐屏 UI 缺失，后由 `db0b902` 逐屏独立 UI 管理修复（`docs/5-历史/旧版/07-消费端-重构计划.md` §2.34）。
- 双屏实机：窗口 hover 全后端遮挡/可见区、WS_POPUP 遮挡修正、圆角与过渡、统一动效；
  hover Switch 曲线/定时器与亮暗过渡（DwmFlush 定拍），静止 0 Present；
  三模式共享性能/确认前奏/变换型边框（热键→overlay 171–244ms、全屏确认前奏 100→77ms、
  动画期 DwmFlush-only 120Hz 无长停顿）；窗口确认亮区保持（48.5ms 空档→0）。
  半透明标注（HDR/SDR/TV 预览与保存）选中/悬停与未选中逐值一致、光晕环带不变；
  橡皮擦滚轮调大小、中键拖拽平移、触控板缩放 ×5、中键平移闪动/跳位根治
  （CDP/实机重复拖动、生命周期与回归通过）。上述最新一轮修复已由用户实机确认通过（2026-12-16）。

## 12.7.0 — 2026-12-06（本地版，未发布）

### 行为变更

- **取色浮层改为后端原生胶囊**：悬浮胶囊的底色、1px 描边、HDR 色块全部由 D3D 绘制
  （FP16 预乘 surface + SDF），WebView 只叠 `#RRGGBB` 与亮度倍数文字。
  色块使用采样点的 **raw scRGB**，HDR 内容 >1 的亮度不再被 8-bit 截断；
  胶囊底色按**所在显示器**的 SDR 白点锚定，与旁边的软件面板同亮。
- 胶囊宽度贴合内容（前端量 DOM 文字盒后回传），不再固定 176px 留白。
- 未进入 HDR 显示路径时（纯 SDR / 无原生层），取色浮层回退到 DOM 自绘，且改为不透明实底。

### 修复

- 取色浮层「一半白一半灰」：根因是 `.result-wrap.hdr` 的 60px/40% 黑 DOM 投影画在
  WebView 上、而 WebView 位于原生层之上，把靠近成品图边缘的胶囊压暗——已移除该投影。
- 取色胶囊隐藏后复现时「只剩文字」：隐藏清空内容后，参数签名命中导致内容未重挂。
- 取色偶发「采样点超出选区」：显示帧可能只是选区的一部分，坐标换算与越界判定改为
  以选区原点为准，显示帧只用于取映射域。
- 取色失败提示（图下半部分必现）同上条根因。
- **完成态标注不可见**：成品图改为独立 surface 烘焙后，`PS_FG` 只采底图、没有消费者
  采样 compose/标注层 —— 现按 overlay 采样（compose ping 直接作源；旧 v1 标注靶 over
  到底图），并在 `recompose` 后统一重烘成品图 surface（改标注即可见）。
- **复制改为与保存完全统一的管线**（此前两者各有一条链）：`copy_capture` 直接调用
  保存的 `build_gated` / `build_window_gated`（同一内容门控、同一 `ToneAdj`、`Custom`
  的帧级 filmic 一致），把「保存会写出的那张 PNG」解码成 BGRA8 放剪贴板；标注改为
  按元素几何下发、由后端同一条 compose 合成（前端不再渲染标注位图）。原实现在
  「自定义」色调映射下与保存亮度差距极大（e2e maxDelta 145）。
  剪贴板只承载 8bit 语义：由同一张保存图解码出 BGRA8，再编码 8bit PNG 与 DIBV5
  （像素同源，仅 8bit 取整；不依赖 16bit CF_PNG 的消费端兼容性）。
- **热键失败不再有行内红字**：主键/连拍键的「注册失败（可能被其他应用占用）」原来既写
  行内红字又弹 toast（重复且红字会折两行）。行内提示删除，统一走顶部 toast；错误
  toast 加左侧红色色条 + 淡红底 + 同色文字，成功提示用绿色色条，一眼可辨。
- **提示条版式改为单行贴合内容**：消息、动作、详情、关闭同一行，卡片宽度贴合内容
  （不再出现动作右侧大片空白）；「详情」改为行内链接展开，不再单独占一行。- **复制提示要等上一条提示到期才出现**：通知是单条队列——「已保存」显示 3s 期间点
  复制，「已复制」被排在队尾。用户动作反馈（保存/复制/失败）改为**抢占式**，完成即
  显示；两个提示的事件节点本来就都在操作完成之后（保存等落盘、复制等剪贴板写入）。
- **标注工具栏 / 样式面板首帧过大再回缩**：`geomAligned` 门控在分支整理时丢失 —— 已
  恢复（几何/DPR 对齐前不渲染，出现即正确尺寸），工具栏与样式面板同源。
- 选区确认闪 / 取消闪 / 迟到命令回退：完成态切换原子化 + 显示状态代际（`state_gen`）。
- 标注工具栏首帧 DPI 补偿过大、入场动画覆盖内联缩放：几何对齐后再显示、动画只动
  opacity/translate。
- 选区工具条定位：跟随选区所在屏并排在选区下方（跨屏取相交最大屏）。

### 内部

- 统一视觉栈：`LayerVisuals` + `DisplayState` + `apply`，阶段只改属性不再各走渲染分支；
  完成态成品图使用独立 FP16 DComp surface（压暗之上），背景一次烘焙。
- WGC 帧池 3→2（删 `last_frame`，latest 常驻换新）：唤醒抓帧 248ms → 44ms。
- 启动链去 clone：`ScRgbBuf` 所有权直交原生层，省约 110MB CPU 峰值拷贝。
- 质量门禁：`gate.ps1`（clippy -D warnings / vue-tsc / vite build / cargo test）+
  `check-dup-calls.ps1`（3 条断言）。
- 观测手段：`NLS_NO_SELF_EXCLUDE=1` + ffmpeg `ddagrab=1:output_fmt=16bit` + raw FP16 读数
  （见 `README.md` 与 `docs/5-历史/旧版/03-取色器原生胶囊-复盘.md`）。
