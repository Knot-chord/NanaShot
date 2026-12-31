# 20 · Tauri 2 与 WebView2

> **读它之前**：先读 [05-总体架构](../2-架构/05-总体架构.md)（谁画像素）与 [05b-启动与页面状态机](../2-架构/05b-启动与页面状态机.md)（启动车道）。
> 本文只讲 Tauri/WebView2 这一层：配置字段、构建链、运行时、限制、排障。所有结论标注来源：
>
> | 标记 | 含义 |
> |---|---|
> | 【代码】 | 本仓库 `tauri.conf.json` / Rust / TS / 脚本原文（本文撰写时 HEAD 见下） |
> | 【实测】 | 本仓库历史实测，出处写在句内（15/17/19 或提交号） |
> | 【上游】 | Tauri / Microsoft WebView2 官方文档或上游源码；链接在句内 |
> | 【待确认】 | 没有证据，先别当结论用 |
>
> **基线**：当前仓库 `baseline/p4`（逻辑主线 `refactor/logic @ c93b709`；2026-12-17 修复提交）。**发布版本**：NanaShot **0.1.12**（0.1.0 首个公开发布版 + 2026-12-17 补丁；内部迭代 12.7.0 收口；已发布 GitHub Release `v0.1.12`，安装包未签名）。**0.1.0 改名已于 2026-12-16 落地**：`productName = "NanaShot"`、`version = "0.1.12"`、主 bin 名 `NanaShot`（`NanaShot.exe`）。**旧内部标识清理亦于 2026-12-16 落地**：Cargo 包/库 `nanashot` / `nanashot_lib`、npm 包 `@nanashot/hdr-screenshot-standalone`（根 `nanashot-code`）、`identifier = "com.nanashot.screenshot"`、单实例互斥体 `Global\NanaShot.SingleInstance`；设置/日志/WebView2 目录随 identifier 变更（本机旧设置已本地复制迁移，旧目录保留，见 §2.1/§4.3）。**代码值的原文以实际文件为准**。

---

## 0. 一页速查（改 WebView2 前先看）

| # | 规则 | 为什么 / 证据 |
|---|---|---|
| 1 | **WebView2 只做 DOM UI 与坐标**；压暗、成品图、标注、边框、取色胶囊、窗口 hover 都在原生 D3D11/WinRT 层。 | WebView2 交换链是 SDR，HDR 像素过它会被 tone map；[05](../2-架构/05-总体架构.md) §一、[07](../2-架构/07-前端模块地图.md) §五 |
| 2 | **两个窗口的 `additionalBrowserArgs` 必须一致**（当前两处逐字相同）。 | 两窗共享同一 WebView2 用户数据目录；参数不同会建环境失败。Tauri 2 配置 schema 明写“不同参数必须不同 data directory”；[16](16-Windows平台经验.md) §一.4 记录过“不一致建环境失败被静默吞”。 |
| 3 | **不要在 `additionalBrowserArgs` 里加 Chromium occlusion/background 参数**（`--disable-backgrounding-occluded-windows`、`--disable-renderer-backgrounding` 等）。 | 实测 WebView2 首航从 1–2s 恶化到 24–44s，已全部撤销；[05b](../2-架构/05b-启动与页面状态机.md) §7 |
| 4 | **release 构建必须带 `--features custom-protocol`**。 | `startup/page.rs::initial_url` 用 `cfg!(feature = "custom-protocol")` 判定；没有它 release 会去连 `devUrl`（127.0.0.1:1420）→ 白页/永久加载。见 §3.2 |
| 5 | **dev 走 `http://127.0.0.1:1420`，不要用 `localhost`**。 | `localhost` 先解析 `::1`，被代理/环境黑洞时 dev 首航 13–55s；`vite.config.ts` 与 `devUrl` 都已对齐 127.0.0.1。 |
| 6 | **不要新增 WebView 实例 / 每屏一个 WebView**。 | 每个 WebView2 控件都带 Chromium 多进程开销；05 硬边界“不新增 WebView 实例”（当前 overlay + settings 两窗已是例外，超出不扩张）。见 §4.4 |
| 7 | **不要用隐藏窗口等页面加载**。overlay 启动时以“可见态”停靠到虚拟桌面右缘外 64px。 | 隐藏窗口可能收不到 WebView2 导航事件（项目注释引 #15652）；`lib.rs::park_overlay` 明确用可见态。见 §4.5 |
| 8 | **同步 `#[tauri::command]` 跑在 WebView2 宿主 UI 线程（主线程）**；重活必须 `async fn + spawn_blocking`。 | `commands/mod.rs` 文件头“主线程纯净性不变量”；阻塞主线程 = 消息泵停摆/画面冻结。见 §4.7 |
| 9 | **改前端代码后，release 构建前先 `pnpm build`（或让 `tauri build` 跑 `beforeBuildCommand`）**。 | `frontendDist ../dist` 是编译期嵌进 exe 的；直接 `cargo build` 会嵌入旧 `dist/`。见 §3.2 |
| 10 | **页面通道无计时器（事件驱动）**；不要加“等 N 秒再重试”。 | 设计裁定“不要死时间”；`startup/page.rs` 顶部；唯一 3s 预算在抓帧（`budget.rs`），不在页面。 |
| 11 | **release 无控制台**：前端错误用 `flog()` → `frontend_log` 命令落日志文件，不要只 `console.*`。 | `src/flog.ts`、`commands::frontend_log`；见 §4.7 |
| 12 | 三个版本号（`Cargo.toml` / `tauri.conf.json` / `package.json`）必须一致。 | `scripts/check-version.ps1`；见 §3.2 |

---

## 1. Tauri 2 在本项目的位置

### 1.1 三层分工

```text
Tauri 2 Runtime（Rust 主线程）             WebView2（Chromium）              原生层（D3D11 / Direct2D / WinRT Composition）
├─ 窗口/事件循环/IPC 路由                  ├─ overlay 页面：工具栏/菜单/输入   ├─ hdr_layer：压暗/成品图/边框/胶囊
├─ 托盘/会话编排/热键(非 Tauri 插件)       ├─ settings 页面：设置表单          ├─ compose / anno_d2d：标注与合成
└─ commands::*（ipc 处理器）               └─ 只做 DOM、指针捕获、坐标          └─ hdr_chrome：hover 标题
```

- **像素语义只属后端**：色彩、合成、导出、取色换算都不在页面里；前端只做 DOM UI 与坐标（设计裁定；[07](../2-架构/07-前端模块地图.md) §五）。
- **唯一决策源** `core::display::plan()`：命令层装配 intent 并调用它，不许在命令/前端复写判定（[08](../2-架构/08-契约-命令事件坐标.md) §一、§七）。
- **IPC 三种形态**（[08](../2-架构/08-契约-命令事件坐标.md) §二）：`invoke` 命令（74 个）、`emit` 事件（低频）、`tauri::ipc::Channel`（`pan`/`rect` 高频流；不用事件，因为事件是 JSON + 逐 webview eval JS）。
- **异步判定**：每个异步结果都要能判“是否最新”（latest-wins / seq 拒旧 / 会话代际）。WebView 页面跨会话常驻（不 reload），所以“页面生命周期 ≠ 会话生命周期”——`sync_streams` 的 Channel 只随页面失效，不随会话清空（`window_manager::session_leave` 注释，[05](../2-架构/05-总体架构.md) §六）。

### 1.2 WebView2 不负责什么（防止把逻辑放错层）

| 看起来“该在网页里”的东西 | 实际位置 | 原因 |
|---|---|---|
| 选区压暗/虚化、选区边框、hover 亮区与边框/标题 | `hdr_layer` / `mask` / `hover` | 必须与成品图同帧/同一时间线；HDR 域计算 |
| 成品图显示、缩放/平移后的结果层 | `hdr_layer` + `compose` | WebView2 输出 SDR；缩放/平移只改放置几何，不重传纹理 |
| 标注绘制、选中光晕、取色胶囊底色 | `anno_d2d` / `compose` / 原生小 swapchain | DOM 在原生层之上，任何 DOM 装饰都会压暗下面（[03](../1-产品与设计/03-设计风格与原则.md) §九） |
| 高精度截屏取证 | `scripts/observ*.ps1` / `ddagrab` / WGC | WebView2 视图不是整屏合成；CDP 只能截 WebView 内容 |
| 热键注册 | `hotkey_win.rs` 自建 `RegisterHotKey`（不是 Tauri 插件） | 线程亲和、前台指纹、可归因日志（[13](../3-子系统/13-设置日志与可观测性.md) §二） |

---

## 2. `tauri.conf.json` 全字段解读

文件：`hdr-screenshot-standalone/src-tauri/tauri.conf.json`（2.5KB）。下表记录“改名前 → 0.1.0 落地值”；表中「改名前」的值均为历史名称，仅作对照。0.1.0 改名与旧名清理已于 2026-12-16 落地，**代码原文以实际文件为准**。

### 2.1 顶层与 build

| 字段 | 改名前 → 0.1.0 落地值 | 作用 | 改它的代价 / 注意 |
|---|---|---|---|
| `productName` | `Nahida-nana Screenshot`（历史名称）→ **`NanaShot`**（已落地） | 安装程序产品名、开始菜单/桌面快捷方式、`%LOCALAPPDATA%\<productName>` 默认安装目录、卸载注册表项 `Uninstall\<productName>`、NSIS 的 `${PRODUCTNAME}` | 改名会改变安装目录与卸载注册表项名（`uninstall.exe` 与升级识别依赖 `Uninstall\${PRODUCTNAME}` 和 `Software\<manufacturer>\<productName>`，见 §3.3）；安装包/zip 的资产文件名由脚本另行改。主 exe 名来自 Cargo bin（改名前 `nahida-nana-screenshot.exe` → 现 `NanaShot.exe`），不是 `productName` 自动变。 |
| `version` | `12.7.0` → **`0.1.0`** | NSIS 的 `DisplayVersion`/文件名、exe 版本资源；`tauri.conf.json` 为字面量（不是 `../package.json`） | 与 `Cargo.toml`、`package.json` 必须三处一致（`check-version.ps1`）；NSIS 文件名是 `{productName}_{version}_x64-setup.exe`。 |
| `identifier` | 旧值（历史名称）→ **`com.nanashot.screenshot`**（2026-12-16 清理落地） | `%APPDATA%\<id>\settings.json`（[02](../1-产品与设计/02-功能规格.md) §八、`core/config.rs`）；WebView2 数据目录 `%LOCALAPPDATA%\<id>`（§4.3）；NSIS 卸载“删除应用数据”删 `%APPDATA%\<id>` 与 `%LOCALAPPDATA%\<id>`；Tauri 插件/路径 API 的 app 目录 | 已改过一次：本机旧设置已复制迁移到新目录，旧目录保留；WebView2 数据目录换新（缓存/标注样式不迁移）。**再改** = 设置/缓存再次“搬走”，旧数据不再被读，必须迁移。日志自 2026-12-17 起默认放软件目录 `logs\`（见 §4.3）。 |
| `build.beforeDevCommand` | `node scripts/dev-vite.mjs` | `tauri dev` 启动前端前执行；脚本做 1420 端口自清理后起 Vite（§3.1） | 改成别的启动器前先保留“端口清理 + 只杀 vite”的语义，否则残留 vite 会让 `pnpm dev` 失败。 |
| `build.devUrl` | `http://127.0.0.1:1420` | dev 构建窗口的初始 URL（`startup/page.rs::initial_url` 读 `cfg.build.dev_url`） | 必须与 `vite.config.ts` 的 `server.host/port` 一致；不要改回 `localhost`。 |
| `build.beforeBuildCommand` | `vue-tsc --noEmit && node node_modules/vite/bin/vite.js build` | `tauri build` 在打包前执行（等价于 `pnpm build`） | `release-build.ps1` 已先跑过一次 `pnpm build`；`tauri build` 会再跑一遍（脚本注释“属预期”），构建耗时会多一轮。 |
| `build.frontendDist` | `../dist` | 生产构建把 `dist/` 编进 exe，由自定义协议提供（Windows 上 `http://tauri.localhost`） | 直接 `cargo build --release --features custom-protocol` 而不先 build 前端，会嵌入**旧 dist**（或旧产物缺失）。 |

### 2.2 两个窗口（`app.windows`）

Tauri 在 `setup` 之前就按配置创建窗口（`create` 默认 true），所以启动链路里“窗口先于 setup”是设计事实（`lib.rs` setup 注释）。`create:false` 的 settings 是唯一例外。

#### overlay（截图主界面，唯一启动窗）

| 字段 | 值 | 作用与代价 |
|---|---|---|
| `label` | `overlay` | 前端按 label 路由窗口类型（`App.vue` → `useWindowKind` → `OverlayWindow`）；Rust `get_webview_window("overlay")`。 |
| `title` | `Nahida-nana Overlay`（历史名称）→ 现 `NanaShot Overlay` | 仅窗口标题（无边框、skipTaskbar，不显示标题栏）；DevTools/系统枚举可能看到。 |
| `url` | `index.html` | 由 Tauri 自己加载页面（不是手工 navigate）。dev 下解析到 `devUrl`；release 下解析到嵌入资源。**不要**改成 `about:blank` 再手导航（历史实测 release 下页面永不执行 JS，`lib.rs` 注释）。 |
| `visible` | `false` | 初始隐藏；`setup` 里 `park_overlay` 把它移到虚拟桌面右缘外 64px 并 `show()`——**可见态加载**但不占屏、不抢焦点。停靠保持并集尺寸（收缩会引发 DPR/尺寸竞态）。 |
| `focus` | `false` | 创建时不抢焦点；会话 reveal 时才 `set_focus`。 |
| `transparent` | `true` | 页面透明，下面的原生层（`nahida_layer` 窗口）透出来。代价：DWM 阴影不可用、无法用 DWM 圆角；页面里 `backdrop-filter` 会每帧重采样（已全站删除）。**不要**在 DOM 上给“会压到原生元素”的装饰（box-shadow/半透明底）——WebView 在原生层之上（[03](../1-产品与设计/03-设计风格与原则.md) §九）。 |
| `decorations` | `false` | 无系统标题栏/边框；设置与关闭由页面自绘。 |
| `alwaysOnTop` | `true` | 覆盖在其他窗口之上（截图蒙版语义）；会话期由 `window_manager` 强制 topmost 兜底。 |
| `resizable` | `false` | 固定并集尺寸；窗口几何由 `set_window_geometry` 直接设。 |
| `skipTaskbar` | `true` | 不进任务栏（运行时另加 `WS_EX_TOOLWINDOW` / 去 `WS_EX_APPWINDOW`，`window_manager::hide_from_taskbar`）。 |
| `shadow` | `false` | 不要 DWM 阴影（透明/无边框窗口下阴影无意义且可能露边）。 |
| `zoomHotkeysEnabled` | `true` | WebView2 的 `IsPinchZoomEnabled` 由 wry 绑定到该开关：触控板捏合会以 `ctrlKey=true` 的 wheel 事件进页面（[OverlayWindow.vue](../../hdr-screenshot-standalone/src/windows/OverlayWindow.vue) 注释）。**同时**放开了浏览器级页面缩放，所以 `window` capture 阶段有 `onWinWheelCapture` 无条件 `preventDefault`（否则整页视觉 zoom 破坏坐标映射）。关掉它会失去触控板捏合缩放。 |
| `additionalBrowserArgs` | 见 §4.6（两窗同一串） | 只在 Windows 生效；传给 WebView2 环境。 |

> `create` 未写 = 默认 `true`；overlay 启动即建，`ensure_overlay_window` 只是 controller 创建失败时按配置补建一次。

#### settings（设置窗，惰性创建、常驻复用）

| 字段 | 值 | 作用与代价 |
|---|---|---|
| `label` | `settings` | `App.vue` → `SettingsWindow`；Rust `get_webview_window("settings")`。 |
| `title` | `Nahida-nana 截图 - 设置`（历史名称）→ 现 `NanaShot 设置` | 窗口标题（无边框，不显示）。 |
| `create` | `false` | Tauri **不在启动时创建**。代码用 `tauri::WebviewWindowBuilder::from_config(app, &cfg)` 创建（`lib.rs::create_settings_window`），必须在主线程执行（非主线程 `build()` 是异步投递，拿不到 hwnd）；首次打开惰性创建，overlay 握手后 200ms 预创建（`maybe_precreate_settings`），之后常驻 `hide/show` 永不销毁。 |
| `backgroundThrottling` | `"disabled"` | 窗口隐藏时也不节流 JS 定时器。设置页需要 30s 心跳（`settings_page_ready`）与 prewarm 响应；代价是隐藏的 settings 页会持续跑定时器（见 §4.7）。overlay 没有这项（它始终可见/停靠）。 |
| `visible` | `false` | 创建后不显示；`present_settings` 才 show。**注意**：设置页能加载执行 JS 依赖的是创建时 WebView2 初始化（`lib.rs` 注释“隐藏窗口也会初始化 WebView2 并执行 JS”），overlay 却因导航事件问题不能依赖隐藏态（§4.5）。 |
| `focus` | `false` | 建窗时不抢焦点；present 时 `set_focus`。 |
| `transparent` / `shadow` / `decorations` | `true` / `false` / `false` | 自绘边与圆角，浅色玻璃由页面 DOM 画（不抓桌面、不用系统材质）。 |
| `alwaysOnTop` | `false` | 不常驻置顶；会话期由代码按 owner/层级提升，非会话期摘 owner 走普通 z 序。 |
| `resizable` | `true` | 可调整大小；右下角 resize 由页面调 `getCurrentWindow().startResizeDragging("SouthEast")`（需要 capability，见 §4.8）。 |
| `skipTaskbar` | `true` | 不进任务栏。 |
| `width/height`、`minWidth/minHeight` | 680×560、560×460 | 初始尺寸与最小尺寸。 |
| `additionalBrowserArgs` | 与 overlay **逐字相同** | 共享同一 WebView2 数据目录，参数必须一致（§4.6）。 |

### 2.3 `app.security`

| 字段 | 值 | 说明 |
|---|---|---|
| `csp` | `null` | 不注入 CSP。Tauri 只在配置了 CSP 时注入；`null` 表示页面可执行任何同源/内联脚本、加载任意资源。本应用页面全部由本地嵌入资源（release）或本地 Vite（dev）提供，无远程内容/无外部链接；但 `csp:null` + 没有导航拦截 = 一旦页面被注入脚本，全部 74 个命令都可调用。取舍与加固建议见 §4.8；**改 CSP 必须实测**（Tauri 注入脚本/IPC 与 Vite dev 的 inline style 都受影响）。 |
| 其余 | 未配置 | 没有自定义 capabilities 之外的 security 项；`capabilities/default.json` 见 §4.8。 |

### 2.4 `bundle`

| 字段 | 值（0.1.0 落地） | 作用 / 代价 |
|---|---|---|
| `active` | `true` | 启用打包；`release-build.ps1` 第 2 步强制校验。 |
| `publisher` | `NanaShot` | 安装器 Publisher/Manufacturer、exe VersionInfo `CompanyName`、NSIS `Software\<manufacturer>\<productName>`（未设置时默认取 identifier 第二段，现为 `nanashot`；显式设为 `NanaShot` 以保证用户可见为新名）。 |
| `targets` | `["nsis"]` | 只出 NSIS 安装包，不出 MSI；脚本另做便携目录与 zip。 |
| `icon` | `icons/icon.ico`、`icons/icon.png` | 应用/安装器图标。 |
| `resources` | `["../src/asset/fontes/HarmonyOS Sans/LICENSE-update.txt"]` | 字体许可随安装包落到安装目录（`File /a "/oname=..."`，NSIS 模板）；便携目录由脚本另行复制为 `LICENSE-HarmonyOS-Sans.txt`。 |
| `externalBin` | `["binaries/hkswallow"]` | sidecar。**源文件必须带目标三元组后缀**：`src-tauri/binaries/hkswallow-x86_64-pc-windows-msvc.exe`（生成物、已 gitignore；由 `release-build.ps1`/`release.yml` 从 `target/release/hkswallow.exe` 复制并校验哈希）。打包进安装目录时去后缀为 `hkswallow.exe`；主进程按 `current_exe` 同级目录找它（`hotkey_win.rs`）。漏它 → 改键录制异常（B 级产品缺陷）。 |
| `windows.nsis.installMode` | `currentUser` | NSIS 为 `RequestExecutionLevel user`，默认安装目录 `$LOCALAPPDATA\${PRODUCTNAME}`（改名前 `%LOCALAPPDATA%\Nahida-nana Screenshot` → 现 **`%LOCALAPPDATA%\NanaShot`**），不需要管理员；卸载信息写 HKCU。 |
| `windows.nsis.languages` | `["SimpChinese", "English"]` | 安装器/卸载器语言；`displayLanguageSelector` 未设 = 按系统语言选，不在列表则用第一个。应用界面本身只有中文（[01](../1-产品与设计/01-产品定义.md) §五）。 |
| `windows.nsis.template` / hooks | 未配置 | 使用 Tauri 内置 `installer.nsi`；没有自定义安装钩子。 |
| `windows.webviewInstallMode` | **未配置**（默认 `{"type":"downloadBootstrapper","silent":true}`） | 安装时按需下载并静默安装 WebView2 Runtime；见 §4.2。 |
| `windows.minimumWebview2Version` | 未配置 | 安装器不会检查/更新 Runtime 版本（§4.2 的隐含要求）。 |
| 签名 | 未配置 | Authenticode 未接入；SmartScreen 说明见根 README/limitations。 |

---

## 3. 启动与构建链

### 3.1 dev：`pnpm dev` 到底跑了什么

`package.json` 的 `dev` = `tauri dev`（`@tauri-apps/cli` 2.13.x）。顺序：

1. **`beforeDevCommand`** → `node scripts/dev-vite.mjs`（[脚本](../../hdr-screenshot-standalone/scripts/dev-vite.mjs)）：
   - 先探测 `127.0.0.1:1420`。空闲 → 起 Vite。
   - 被 **vite** 占用（命令行含 `vite`）→ `taskkill /F` 清掉遗留进程再起（只认 vite；`tauri dev` 重建/异常退出时不一定回收 beforeDevCommand 子进程，实测反复遇到）。
   - 被其他进程占用 → 如实报错退出（不猜、不杀）。
   - 自己用 `node node_modules/vite/bin/vite.js` 起 Vite，stdio 继承。
2. **Vite**（`hdr-screenshot-standalone/vite.config.ts`）：
   - `port: 1420` + `strictPort: true`（端口必须成功，绝不自动换端口，否则与 `devUrl` 漂移）；`host: "127.0.0.1"`（绕开 `::1` 解析）。
   - `server.watch.ignored`：`**/src-tauri/**`、`**/target/**`、`**/logs/**`、`**/临时/**`、`**/*.log`、`**/node_modules/**`、`**/.git/**`（Vite watcher 忽略规则）；否则 cargo 每次构建写数千文件、应用持续写日志，Vite watcher 空转（曾致 node 2.7 核/1GB、24 CPU 小时）。
   - `hmr.overlay: false`：项目路径含中文，Windows 下 HMR watcher 偶发把路径按 GBK 解码 → ENOENT → 红色错误浮层挡住应用；所以前端改动以重启/刷新页面生效，不依赖这条坏掉的读路径。
   - `optimizeDeps.include`：`vue`、`@tauri-apps/api/core`、`@tauri-apps/api/window`、`@tauri-apps/api/event`——把依赖预构建提前到启动构建期，避免首航时异步预构建触发页面 reload（首航优化）。
   - `clearScreen: false`（保留 Rust 编译输出）。
3. **Tauri CLI** 编译 debug（`cargo build`，`custom-protocol` feature **不启用**），窗口初始 URL 由 Tauri 解析 `WebviewUrl::App("index.html")` → `devUrl`。Rust 侧 `startup/page.rs::initial_url()` 在非 `custom-protocol` 时返回 `cfg.build.dev_url`。
4. **先热键、后建窗**：`lib.rs::run()` 在 `tauri::Builder` 之前读配置并 `hotkey_win::preinit`，因为建两个 WebView2 约 0.5–0.6s（`lib.rs` N1 注释），旧实现 setup 才注册热键，这期间按下的主键被吞。配置只读一次盘，同时喂给热键与 `.manage()`。
5. **窗口创建**：Tauri 在建 `setup` 前创建 overlay（`create` 默认 true）；setup 中 `park_overlay` + 若 `Phase::Cold` 显式 `kick` 一次首航；settings 不建。
6. **DevTools**：debug 构建默认启用 WebView2 DevTools（Tauri 默认），release 不启用；开发时可右键检查/在控制台跑 `localStorage.NLS_PLAN_LOG="1"`（`OverlayWindow.vue` 注释）。DevTools 只是调试窗，不改变页面逻辑。
7. **不要同时开 `pnpm dev` 和手起的 debug exe**：同一 `target\debug\*.exe` 被占，链接报“拒绝访问”。改 Rust 没生效先查 dev 进程树 / exe mtime，不要怀疑框架。

> dev 快速排障：`curl.exe -w "%{time_total}" http://127.0.0.1:1420/`（看 Vite 首响应）；`[dev] 端口 1420 被非 vite 进程占用（PID …）` 是 `dev-vite.mjs` 的拒绝信息；`[page] nav started/finished` 与 `[page] ★ READY` 看页面状态机（05b §8）。

### 3.2 production：从 `dist` 到 exe

| 步骤 | 命令（现行脚本原文） | 说明 |
|---|---|---|
| 1 | `pnpm build`（= `vue-tsc --noEmit && vite build`） | 产出 `hdr-screenshot-standalone/dist/`（Vite 默认输出）。**干净 checkout 上还须先创建 `src-tauri/binaries/hkswallow-x86_64-pc-windows-msvc.exe` 空占位**（构建生成物、已 gitignore；否则下一步 cargo 的 tauri-build `build.rs` 报 `resource path ... doesn't exist`；真实 sidecar 在第 3 步覆盖）。CI/release workflow/`release-build.ps1` 已内置占位步骤。 |
| 2 | `cargo build --release --features custom-protocol` | 编 lib + 两个 bin（主程序 + `hkswallow`）。**必须**带 feature（下条）。`release-build.ps1` 设 `CARGO_INCREMENTAL=0`。 |
| 3 | 复制 sidecar | `copy target/release/hkswallow.exe → src-tauri/binaries/hkswallow-x86_64-pc-windows-msvc.exe`，脚本还校验两份 SHA256 相同。缺了它 `tauri build` 会在 externalBin 处失败/产物缺 sidecar。 |
| 4 | `pnpm exec tauri build --bundles nsis --features custom-protocol` | 重新跑 `beforeBuildCommand`（vue-tsc+vite）与 cargo（预期），再用 NSIS 打包；输出 `src-tauri/target/release/bundle/nsis/{productName}_{version}_x64-setup.exe`。**必须显式带 `--features custom-protocol`**：Tauri CLI 2.13.0 不会自动启用本仓库 Cargo.toml 的自定义 feature；漏传会以 default 重编并覆盖 `target/release/NanaShot.exe`，安装包内 exe 回退 devUrl。 |
| 5 | 组装发布产物 | 安装包复制到 `<OutRoot>/NanaShot-Setup-0.1.12-x64.exe`；`<OutRoot>/编译产物/` 平铺两 exe + LICENSE + 字体许可 + README/CHANGELOG/limitations + SHA256SUMS + manifest + `NanaShot-0.1.12-windows-x64-portable.zip`。 |

**为什么必须 `custom-protocol`（两条独立链路，缺一不可）：**

1. **Tauri 自己的 dev 判定**：Tauri 2.11+ 以该 feature 判断“这是不是生产构建”（`Cargo.toml` 注释有 2026-10-21 实测指纹 `cargo:dev=true`）。**Tauri CLI 2.13.0 不会自动启用**；`release-build.ps1` 与 CI `release.yml` 都显式传 `--features custom-protocol`，并有指纹断言兜底（`target/release/.fingerprint/.../bin-NanaShot.json` 的 features 必须含 `custom-protocol`）。直接 `cargo build --release` 与 `tauri build` 都必须显式带该 feature。
2. **本项目自己解析初始 URL**：`startup/page.rs::initial_url()` 在 `!cfg!(feature = "custom-protocol")` 时无条件返回 `devUrl`，即使有 `frontendDist` 也不会用（2026-11-29 修正“release 也去连 127.0.0.1:1420”）。启用后返回 `http://tauri.localhost`（Windows 自定义协议）。

**漏掉 feature 的症状**：release exe 启动后页面停在 dev URL（1420 无服务 → 导航失败/白页；若本机恰好有 dev server 在跑，则会显示 dev 页面）。**判据**：`[page] nav started: http://127.0.0.1:1420` / 构建日志里 `cargo:dev=true`；直接用 `cargo build --release --features custom-protocol` 重编可修 release exe，但若已产出安装包，必须再用带 feature 的 `tauri build --bundles nsis --features custom-protocol`（或重跑 `release-build.ps1`）重打——否则安装包内仍是旧的 devUrl exe。注意这个 feature 是**编译期**的，缺了无法运行时切换。

**release 页面 URL 的额外规则**：`startup/page.rs::unique_url()` 只在 `cfg!(debug_assertions)` 时给 URL 追加 `nahida_retry=<n>` 查询参数；注释实测 release 下 `tauri://`/`http://tauri.localhost` 自定义协议会把 `?x` 当路径（404、前端不启动），所以 release 重导航必须用**原 URL**（`ensure_for_session` 仍会调 `navigate`，只是不带参数）。改这段时不要为“唯一 URL”在 release 加 query。

**NSIS 安装/卸载实际行为**（上游模板 `installer.nsi` + `webview2.nsh`，与 `tauri.conf.json` 对齐）：

- 安装目录：`$LOCALAPPDATA\${PRODUCTNAME}`（currentUser；改名前 `%LOCALAPPDATA%\Nahida-nana Screenshot` → 现 `%LOCALAPPDATA%\NanaShot`）。安装内容（0.1.0 silent 安装实测）：主 exe（`MAINBINARYNAME.exe`，来自 Cargo bin；现 `NanaShot.exe`）、`hkswallow.exe`（externalBin，去三元组后缀）、字体许可（落盘为 `_up_\src\asset\fontes\HarmonyOS Sans\LICENSE-update.txt`；便携目录里另叫 `LICENSE-HarmonyOS-Sans.txt`）、`uninstall.exe`。
- 注册表：`HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\<productName>`（DisplayName/DisplayVersion/InstallLocation/UninstallString/EstimatedSize…）、`Software\<manufacturer>\<productName>`（安装目录/安装器语言）。开始菜单/桌面快捷方式指向 `${MAINBINARYNAME}.exe`。
- 升级：`/UPDATE` 模式跳过 WebView2 段；安装器读旧 `InstallLocation` 保留原目录；`MainBinaryName` 不同会删除旧 exe（改名后跨“旧名→NanaShot”的升级路径需要验证【待确认】）。
- 卸载：删除主 exe、sidecar、资源、`uninstall.exe`、安装目录（含 `logs\` 日志）、快捷方式、卸载注册表；**若用户在卸载器勾选“删除应用数据”**，还删除 `%APPDATA%\<identifier>`（= 设置）与 `%LOCALAPPDATA%\<identifier>`（= WebView2 数据 / localStorage 标注样式）。静默/被动模式默认不勾；`/DELETEAPPDATA` 可强制勾选。卸载器默认的 `Delete app data` 复选框是交互式的。2026-12-17 起日志改放软件目录，普通卸载即随安装目录删除，不用再靠卸载器清 AppData。
- 语言：`SimpChinese`/`English`；语言选择器默认不显示（`displayLanguageSelector` 默认 false）。
- 本地 silent 安装/卸载已实测：0.1.12（`NanaShot-Setup-0.1.12-x64.exe`）默认安装到 `%LOCALAPPDATA%\NanaShot`，安装 `NanaShot.exe`、`hkswallow.exe`、`uninstall.exe` 与字体许可；运行会在安装目录生成 `logs/`；`uninstall.exe /S` 后安装目录（含 `logs/`，由 `nsis-hooks.nsh` 的 `NSIS_HOOK_PREUNINSTALL` 清掉）删除，设置与旧 AppData 日志保留（2026-12-17；[19](19-发布状态与已知限制.md)）。0.1.0 的启动/单实例/卸载路径此前已验证（2026-12-16）。旧名 12.7.0 构建亦有历史实测；跨“旧名→NanaShot”的升级路径未实测【待确认】。

**发布脚本与 CI 的 exact 命令**（`scripts/release-build.ps1`、根 `.github/workflows/release.yml`）：

- 本地：`pwsh -File hdr-screenshot-standalone/scripts/release-build.ps1`（完整）或 `-SkipBuild`（复用 `target/release` 与已存在安装包，只组装）；可选 `-OutRoot`。顺序：`check-version.ps1` → 发布配置校验（`bundle.active`/`nsis`/`externalBin`）→ 工具检查 → `pnpm run build` → `cargo build --release --features custom-protocol` → 复制 sidecar → `pnpm exec tauri build --bundles nsis --features custom-protocol` → 指纹断言（`bin-NanaShot` features 含 `custom-protocol`）→ 校验文件 → 组装 `编译产物\` → SHA256SUMS（4 个发布文件）→ portable zip（两 exe + LICENSE + 字体许可 + SHA256SUMS，不含文档/manifest）→ manifest → 安装包重命名放顶层。
- CI（`release.yml`）：`pnpm install --frozen-lockfile` → `check-version.ps1` → `pnpm --filter @nanashot/hdr-screenshot-standalone run build` → `cargo build --release --features custom-protocol --manifest-path ...` → 复制 sidecar → `pnpm exec tauri build --bundles nsis --features custom-protocol` → 指纹断言（`bin-NanaShot` features 含 `custom-protocol`）→ 在 CI runner 内临时目录 `dist-release` 组装上传资产（安装包 + portable zip + LICENSE + SHA256SUMS；**不是本地发布产物布局**，本地为 `发布产物/` 顶层安装包 + `发布产物/编译产物/`）→ 创建 draft Release。workflow 的路径/资产名已同步为 `NanaShot-Setup-*`、`NanaShot-<版本>-windows-x64-portable.zip`、`NanaShot.exe`；npm 包名已统一为 `@nanashot/hdr-screenshot-standalone`。

**发布物名（0.1.12）**

| 项 | 值 |
|---|---|
| 安装包（顶层 release asset） | `NanaShot-Setup-0.1.12-x64.exe` |
| 主 exe | `NanaShot.exe` |
| 便携包 | `NanaShot-0.1.12-windows-x64-portable.zip` |
| 安装目录 | `%LOCALAPPDATA%\NanaShot` |
| sidecar | `hkswallow.exe`（同目录，名字不变）。**干净 checkout/CI 首次 cargo 前需放空占位**（`binaries/` 被 gitignore，tauri-build 只校验路径存在），构建出真实 `hkswallow.exe` 后覆盖；`tauri dev` 也需占位。 |

> 0.1.12 已本地构建并验证、已发布 GitHub Release `v0.1.12`（2026-12-17；用户可见字符串、`index.html`、脚本、workflow 均已同步为 NanaShot）；0.1.0 为首个公开发布版（2026-12-16）。实测注意：`tauri build` 会把**打进安装包**的主 exe 打上 bundle type 标记（`BUNDLE_TYPE_VAR_NSS`），而 `target/release/NanaShot.exe` 与 `编译产物/NanaShot.exe`（便携）为未标记版本（`BUNDLE_TYPE_VAR_UNK`）；两者同次构建、仅该 3 字节不同，哈希不直接相等（Tauri 上游行为）。`hkswallow.exe` 安装目录/编译产物/zip 哈希一致。

---

## 4. WebView2 深挖

### 4.1 版本与使用方式（Cargo.lock 实测）

| 依赖 | 版本 | 用途 |
|---|---|---|
| `tauri` | **2.13.0** | 窗口/事件/IPC/插件宿主（`tray-icon` feature） |
| `tauri-runtime` / `tauri-runtime-wry` | 2.13.0 | 运行时抽象 / wry 适配 |
| `wry` | **0.58.2** | WebView2 宿主（`CreateCoreWebView2EnvironmentWithOptions` 等） |
| `webview2-com` / `webview2-com-sys` | **0.39.1** | WebView2 COM 互操作 |
| `tao` | 0.38.0 | 窗口/事件循环 |
| `tauri-build` | 2.8.0 | 构建脚本（`build.rs` 只有 `tauri_build::build()`） |
| `tauri-plugin-dialog` | 2.9.0 | 文件/目录选择（**只在 Rust 侧调用** `app.dialog().file()`，见 §4.8） |

**本项目对 WebView2 COM 的唯一直接使用**：`window_manager.rs::apply_overlay_scale()` 中 `with_webview` → 取 `wv.controller()` → `cast::<ICoreWebView2Controller3>()` → `SetShouldDetectMonitorScaleChanges(false)` + `SetRasterizationScale(scale)`（`webview2_com::Microsoft::Web::WebView2::Win32`）。其余全部经 Tauri/wry。HDR 捕获（WGC）和呈现（WinRT Composition）走 `windows` crate，不经过 WebView2。

> 版本升级注意：`wry` 的 WebView2 行为（例如 `additionalBrowserArgs` 默认值、`zoomHotkeysEnabled` 的绑定）会随版本变；升级 `tauri`/`wry` 后要复测 §4.6 的 flags、§4.5 的触控板捏合与 DPI 钉死。`webview2-com` 版本由 wry 的依赖决定，显式直依仅为了能命名 `ICoreWebView2Controller3`。

### 4.2 Evergreen Runtime：谁装、怎么检测、装不上会怎样

**结论先说**：本项目使用**系统 Evergreen WebView2 Runtime**（不打包固定版本、不嵌入 Runtime），安装器默认 `downloadBootstrapper`：本机已有 Runtime 就跳过；没有则联网下载 Microsoft 引导程序并静默安装；**安装器未设最低 Runtime 版本**。

- **Windows 11 自带**：Microsoft 文档明确“Evergreen WebView2 Runtime 会作为 Windows 11 操作系统的一部分提供”，但“部分设备可能没装（尤其 Windows 10）”，官方仍建议应用在创建 WebView 前检查 Runtime（[分发文档](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution)）。Windows 11 目标环境通常无需安装；[01](../1-产品与设计/01-产品定义.md) 只支持 Windows 11。
- **安装器实际行为**（Tauri 上游 NSIS `webview2.nsh`，【上游】+ 本项目未覆盖该配置）：
  1. 读 `HKLM\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}\pv`（x64），为空再读 `HKCU` 同路径；`pv` 非空视为已安装 → **跳过**。
  2. 为空且不是 `/UPDATE`：下载 `https://go.microsoft.com/fwlink/p/?LinkId=2124703` 到 `%TEMP%\MicrosoftEdgeWebview2Setup.exe`（约 2MB 引导程序），然后 `ExecWait "<bootstrapper> /silent /install"`（`silent` 默认 true）。
  3. 下载失败或安装退出码非 0 → `Abort` 终止安装器并显示 WebView2 相关错误。**没有 Runtime 又没网时，安装器不会装完**；要支持离线需改 `webviewInstallMode` 为 `embedBootstrapper`/`offlineInstaller`/`fixedRuntime`（本项目未做）。
  4. `minimumWebview2Version` 未设 → 不比较版本、不触发 Edge Updater。
- **权限**：安装器是 `currentUser`（不请求管理员）；引导程序以普通权限运行 → 按 Microsoft 文档为 **per-user 安装**（若机器已有 per-machine Edge Updater，会被 per-machine 安装取代）。所以 WebView2 Runtime 可能装在用户目录，而非 `Program Files`。
- **运行时缺失/太旧时应用表现**：
  - 应用**没有**自检 Runtime 的代码；建窗失败由 Tauri/wry 返回错误（`log` crate 桥接进本项目日志，`logger::init_log_crate`）。`lib.rs::setup` 会调用 `ensure_overlay_window` 重建一次，失败只写 `ERROR [startup] overlay 重建失败`；设计上热键/抓帧/托盘不依赖页面（`lib.rs` 注释“启动功能继续，标注 UI 不可用”），但 Runtime 完全缺失时 Tauri 初始化/建窗的实际行为**未实测**，以日志为准【待确认】。
  - **隐含版本要求**：DPI 钉死依赖 `ICoreWebView2Controller3`。若 Runtime 太旧 cast 失败，`apply_overlay_scale` **静默跳过**（只在成功时打 `[startup] overlay RasterizationScale=…`），后续 `pick_overlay_scale` 的逐屏补偿会失去基准 → 混合 DPI 副屏 UI 尺寸/坐标不对。项目没有 `minimumWebview2Version` 也没有版本检测；具体最低版本【待确认】。
- **怎么查本机 Runtime**（PowerShell）：

```powershell
Get-ItemProperty 'HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}' -Name pv -ErrorAction SilentlyContinue | Select-Object pv
Get-ItemProperty 'HKCU:\Software\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}' -Name pv -ErrorAction SilentlyContinue | Select-Object pv
```

- **安装器日志里的相关字样**：NSIS 的 DetailPrint/语言串（`$(webview2Downloading)`/`$(installingWebview2)`/`$(webview2AbortError)`）；静默安装可加 `/P` 看进度。便携目录直接运行不经过安装器——Runtime 缺失时同样无法显示 UI，需要用户自行安装（README 的环境要求“WebView2 Runtime”）。

### 4.3 用户数据目录、缓存、无痕、清缓存

| 路径 | 内容 | 谁管 |
|---|---|---|
| `%APPDATA%\com.nanashot.screenshot\settings.json` | 应用设置（`core/config.rs`） | 应用（serde_json）；卸载器“删除应用数据”删 `%APPDATA%\<identifier>` |
| `<软件目录>\logs\`（release） | 应用日志（error/warn/info/debug 子目录）。安装版为 `%LOCALAPPDATA%\NanaShot\logs\`；便携版为 exe 同目录 `logs\` | `logger.rs`；dev 用项目根 `logs/`；用户自定义 `log_dir` 覆盖；普通卸载删除安装目录时一并删除安装版日志 |
| `%LOCALAPPDATA%\com.nanashot.screenshot\`（`EBWebView\` 子目录由 WebView2 建） | WebView2 用户数据目录（UDF）：缓存、Code Cache、GPU Cache、Cookie/localStorage/IndexedDB、网络状态等 | Tauri 2 在 Windows **强制**把 `data_directory` 设为 `app_local_data_dir()`（`crates/tauri/src/manager/webview.rs`：`if data_directory.is_none() { app_local_data_dir() }`，【上游源码】）；wry 传给 WebView2。本项目未配置 `dataDirectory`。 |

- **旧内部标识目录（2026-12-16 清理前）**：`%APPDATA%\<旧 identifier>`（设置/历史日志）与 `%LOCALAPPDATA%\<旧 identifier>`（WebView2）不再被读写；本机设置已复制到新目录，旧目录保留（可手动删除）。WebView2 缓存与 localStorage 标注样式不迁移。
- **localStorage 里有本应用的数据**：标注样式（`anno.*` 与 `ANNO_STYLE_KEY`，`src/windows/annotate/model.ts`）和 `NLS_PLAN_LOG`（`OverlayWindow.vue`）。**清 WebView2 数据目录会连标注样式一起清掉**（它们不在 `settings.json` 里）；清 `settings.json` 不影响它们。
- **两个窗口共享一个 UDF**：同 identifier、未设 `dataDirectory`、`additionalBrowserArgs` 相同 → 同一个 `CoreWebView2Environment`。Tauri 文档明确“参数不同的 WebView 必须用不同 data directory”；若只改其中一个窗口的参数，第二个窗口的环境创建会失败（历史表现：设置窗打不开、建环境错误被吞，[16](16-Windows平台经验.md) §一.4）。
- **无痕**：`incognito` 未配置（默认 false）；本应用**不是**无痕模式，缓存/localStorage 跨会话保留。不要把 `incognito: true` 当作“清缓存”方案去加：它涉及 wry 的 InPrivate 配置与 UDF 语义，且会让标注样式每次重启丢失【待确认/不建议】。
- **清缓存（没有应用内按钮）**：
  1. 完全退出应用（单实例互斥体保证没有第二个进程；WebView2 的 UDF 在进程运行时被锁）。
  2. 删 `%LOCALAPPDATA%\com.nanashot.screenshot\EBWebView`（如只想清缓存可只删其中 `Cache`/`Code Cache`/`GPUCache` 等；整目录最稳但丢标注样式）；或从卸载器勾“删除应用数据”彻底清 `%APPDATA%`+`%LOCALAPPDATA%` 的 identifier 目录。
  3. 重启应用；会重新初始化 WebView2（首航变慢属预期）。
- **不要把 WebView2 数据目录指向便携目录**（相对 exe 的可写目录）：Tauri 未配置 `appDirectoriesOverride`/`dataDirectory`；改成相对路径会引入便携目录只读/升级覆盖/多实例 profile 锁等问题，且 Tauri 的 UDF 单实例约束仍在（`lib.rs` 单实例互斥体 `Global\NanaShot.SingleInstance`，注释明确“WebView2 的用户数据目录同一时间只允许一个进程使用；第二个实例的 webview 可能静默失败”）。互斥体名**不含** identifier，改名不会自动跟随；2026-12-16 已随旧名清理一并改为新名（旧名进程与新进程可同时启动，旧版已不再发布）。

### 4.4 进程模型与内存：为什么空闲也 600MB+

Microsoft 文档（[Process model for WebView2 apps](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/process-model)）：

- 一个 WebView2 **进程组**（按用户数据目录划分）包含：**1 个 browser 进程** + **1 个或多个 renderer 进程** + 其他 helper（GPU、Audio 等服务）。进程数量随功能使用变化；同一环境/同一 UDF 的多个 WebView2 实例共用 browser 进程与进程组；**不同 UDF = 不同进程组**。
- 每个 WebView2 控件都会增加内存与启动开销；官方性能建议的第一条就是“不要创建超出必要的 WebView2 控件”（[Performance best practices](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/performance)）。
- renderer 是否在多个控件间共享取决于站点隔离与来源；本应用 overlay 与 settings 都是同一 `index.html`（同一来源），理论上可复用 renderer，但**实际进程数以本机任务管理器为准**【待确认】。

对本项目：

- 共 **2 个 WebView2 控件**（overlay 常驻 + settings 常驻复用）。继承的 Chromium 开销（browser/renderer/GPU + 缓存）是常驻内存的大头。历史实测（2026-12-06 旧布局）：空闲 **619MB**，其中 WebView2 **542MB**；会话 1190MB / 收口 801MB；**当前布局没有重新测过**，不要把旧数字当现行验收线（[15](15-性能预算与降级.md) §一）。
- **设计裁定**：“本 Tauri 版本不做内存优化工作流”——WebView2 平台开销留给纯 Rust 版（[5-历史/20](../5-历史/20-问题审计与修复台账.md) 决策流水）。所以“空闲 600MB”是**已知取舍**，不要在 Tauri 版里做“省内存”大改（减 WebView 之外的微优化也不改变量级）。
- 看进程（不要只盯着主 exe）：

```powershell
Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" |
  Select-Object ProcessId, ParentProcessId, WorkingSetSize, CommandLine | Format-List
Get-Process NanaShot -ErrorAction SilentlyContinue | Select-Object Id, WorkingSet64
```

  WebView2 的浏览器/渲染/GPU 进程通常是 `msedgewebview2.exe`，通过父子关系挂在宿主进程树下（子进程父 PID 会变，按命令行/任务管理器“应用”分组核对更可靠）。任务管理器 → 详细信息也可看 `msedgewebview2.exe` 的命令行；WebView2 自带 Browser Task Manager（`OpenTaskManagerWindow`），但本项目未暴露该 API。

- 启动成本：两个 WebView 的创建约 **0.5–0.6s**（`lib.rs` N1 注释，历史实测口径），所以热键预注册、settings 延迟创建；新增 WebView 会让启动/内存再上一个台阶——不要做。

### 4.5 窗口行为、输入与多显示器限制

**overlay 的窗口形态**：跨所有屏的并集大小的**单个** WebView2 窗口，`transparent` + 无边框 + `alwaysOnTop` + `skipTaskbar` + 不可 resize。页面 CSS 覆盖整个并集；逐屏 UI 用 ScreenUi 帧（[08](../2-架构/08-契约-命令事件坐标.md) §三；历史台账见 [5-历史/20](../5-历史/20-问题审计与修复台账.md) 逐屏 UI 项）。下方是 `nahida_layer` 原生窗口（WinRT Composition），上方是 overlay WebView；两者 Z 序与显示见 [11](../3-子系统/11-显示图层与标注引擎.md)。

**WebView2 平台限制（多屏混合 DPI）**：

- 一个 `CoreWebView2Controller` 只有一个 `RasterizationScale`（官方语义）。overlay 横跨两块屏时，不能给主屏段和副屏段不同的栅格比例。
- 项目做法（逐屏 UI + 现有钉死）：`window_manager::pick_overlay_scale()` 取**所有在线屏的最大 scale**（clamp 1.0–3.0），`apply_overlay_scale()` 调 `SetShouldDetectMonitorScaleChanges(false)` + `SetRasterizationScale(scale)`（webview2-com `ICoreWebView2Controller3`）；本机主屏 scale=2、TV=1 → overlay DPR 钉 **2**，CSS 坐标 = 物理/2。`refresh_overlay_scale()` 在 setup 时调用（后续按需），因此会话内 DPR 不随焦点/游戏切换。
- 前端用 ScreenUi 帧（每屏逻辑空间 = 该屏物理 / 该屏 scale）在**单 WebView 内**逐屏补偿：逻辑 CSS 尺寸 = 屏逻辑尺寸 ×（该屏 scale / overlay DPR）。相关实现 `env/screenUi.ts`、`env/useViewportGeom.ts`；本机验证：TV（scale 1）逻辑尺寸与主屏一致、锚在落点屏内。
- 平台限制本身仍在：WebView2Feedback #5253 / #4826（[16](16-Windows平台经验.md) §五.38、[limitations.md](../../limitations.md)）。**不要**试图用“每屏一个 WebView”绕过——05 硬边界禁止新增 WebView 实例，且多 WebView 会带来窗口/输入/内存的更大复杂度。风险是：若 `ICoreWebView2Controller3` 不可用（Runtime 太旧）或以后 wry 改了 DPI 行为，钉死失败时**没有 WARN**，混合 DPI 会整体错位；排障先看日志有没有 `[startup] overlay RasterizationScale=…`。

**触控板捏合**：`zoomHotkeysEnabled: true` 让 wry 打开 WebView2 的 `IsPinchZoomEnabled`；Chromium 把捏合转成 `ctrlKey=true` 的 wheel 事件投递到页面。`OverlayWindow.vue::onWinWheelCapture` 在 `window` capture 阶段对所有 ctrl+wheel `preventDefault()`，挡掉浏览器默认整页 zoom（否则坐标映射崩），事件仍派发到组件的自定义缩放逻辑（`zoomWheel.ts`，灵敏度 ×5）。**改这个开关/删守卫前先读这段**；中键拖拽平移的默认行为也由 `onOverlayMouseDown`/`onOverlayAuxClick` 抑制。

**输入与模态**：

- overlay **不是** `WS_EX_NOACTIVATE`（可激活窗口，直接收 Esc/右键）；会话期无全局鼠标/键盘低级钩子。
- 设置窗可见时 overlay 整窗输入禁用：`window_manager::enable_overlay_input(false)` 用 `EnableWindow` + **递归 `EnumChildWindows`** 禁用所有后代（WebView2 的实际输入窗在嵌套的 `Chrome_WidgetWin_0 → Chrome_RenderWidgetHostHWND`，只禁顶层 UI 仍响应——用户实锤，2026-10-22 修复）；恢复时同样递归启用（幂等）。设置窗关闭/异常路径必须恢复，否则整屏点击被吞。
- 设置窗的焦点/键盘模态由 Win32 owner 与 `set_window_owner` 维护（[13](../3-子系统/13-设置日志与可观测性.md) §一）；`settings_visible` 查询用于 overlay 失焦豁免。
- 任务栏带穿透：overlay 覆盖全屏并集，但各屏任务栏带由 subclass 在 `WM_NCHITTEST` 返回 `HTTRANSPARENT`（`window_manager::taskbar_strips_for`，[16](16-Windows平台经验.md) §三.21 邻近）。这是**窗口**行为，不是 WebView2 的点击穿透。
- 自排除：`window_manager::set_overlay_hwnd` 对 overlay 调 `hide_from_taskbar` + `exclude_from_capture`（`SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`）；`hdr_layer` 与 `burst_win` 也各自排除（源码三处），所以应用自己的截图不会拍到自己；调试要外部抓原生层用 `NLS_NO_SELF_EXCLUDE=1`。
- **可见性**：隐藏窗口可能不派发 WebView2 导航事件，所以 overlay 启动即 `park_overlay`（可见、屏外 64px、并集尺寸）而不是 `visible:false` 等页面；`show_overlay` 也强调“先显示、再补导航”（`lib.rs` #15652 注释）。settings 虽然 `visible:false` 创建，但它的就绪判定靠前端 `settings_page_ready` 握手/心跳，不靠导航事件——**不要照抄到新窗口**。会话收口是 `hide` + 会话状态复位，页面不 reload（`window_manager::session_leave` 注释）。

### 4.6 `additionalBrowserArgs` 逐项

当前两窗同一串（【代码】）：

```text
--enable-experimental-web-platform-features --disable-crash-reporter --no-first-run
--no-default-browser-check --no-proxy-server --disable-background-networking
--disable-component-update --disable-quic --metrics-recording-only --disable-sync
--disable-features=msSmartScreenProtection,msEnhancedTrackingPreventionEnabled,TranslateUI,PasswordLeakDetection,msSingleSignOnOSForPrimaryAccountIsShared
--force-color-profile=srgb
```

**Tauri/wry 默认值的坑**（【上游】Tauri 配置 schema 原文）：`additionalBrowserArgs` 写上之后，wry 默认传的 `--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection` 会被**整串覆盖**，需要自己把想禁的组件列全。当前项目列表含 `msSmartScreenProtection`，但**没有** `msWebOOUI,msPdfOOUI`——即这两个 wry 默认禁用项在本项目里是放开的。这不一定有害（本地页面用不到 PDF/Web 菜单 UI），但属于“升级 wry/Tauri 时要知道的差异”，【待确认】是否有可见影响；如果将来需要，把它们追加进 `--disable-features=` 列表并两窗同步。

| Flag | 做什么 | 本项目为什么/依据 | 风险与改动注意 |
|---|---|---|---|
| `--enable-experimental-web-platform-features` | 打开 Chromium 实验性 Web 平台特性（Blink 实验 API/CSS） | 仓库里**找不到**加入理由的注释/提交证据；【待确认】 | 实验特性可随 Runtime 升级变化（行为/性能不稳定）；若页面没用到，优先评估移除并回归。不要把新功能建立在这个开关上。 |
| `--force-color-profile=srgb` | 强制 Chromium 合成/输出色彩配置为 sRGB | HDR 屏上 SDR UI 不偏色的已知修复（[16](16-Windows平台经验.md) §一.4、[17](17-工程方法论与踩坑索引.md) A 表“SDR 内容在 HDR 屏偏色”）；两窗都必须带，otherwise settings 在 HDR 屏也偏色 | 会让 WebView 里的 HDR 内容被压到 sRGB——本项目 HDR 显示不走 WebView，所以可接受；将来若想用 `<video>`/canvas 在 WebView 里放 HDR 内容，此 flag 必须先重新设计。 |
| `--disable-crash-reporter` | 关闭 Chromium Crashpad 崩溃上报 | 本地工具，不上传崩溃；隐私/降噪 | 崩溃时不再有 WebView2 本地 crash dump 可查；项目靠 `page_crashed` + 日志 + panic hook 归因。排障若需要 dump 可能需临时去掉。 |
| `--no-first-run` / `--no-default-browser-check` | 跳过首次运行向导与默认浏览器检查 | 避免任何首启提示/弹窗干扰（本地嵌入控件） | 在 WebView2 上大多无感；保留成本低。 |
| `--no-proxy-server` | 禁用代理（含系统代理/PAC） | 应用只加载本地 UI；避免代理/TUN 环境把 `127.0.0.1:1420`（dev）或协议请求带歪（历史环境干扰记录见 `vite.config.ts` 的 `::1`/TUN 问题） | 以后若要在 WebView 里加载远程资源会直接失败；这是有意的本地化约束。 |
| `--disable-background-networking` | 关闭 Chromium 后台网络请求（组件更新、安全浏览等后台流量） | 本地工具零联网；避免空闲后台活动 | 不影响页面本地请求；不影响 HDR 层。 |
| `--disable-component-update` | 关闭组件更新器（CRLSet 等组件不更新） | 同上 | 安全组件不更新对纯本地页面无影响；若以后加载远程内容要重新评估。 |
| `--disable-quic` | 禁用 QUIC/HTTP3 | 无远程依赖；减少 UDP/HTTP3 变量 | 对 `http://127.0.0.1:1420` 无实际影响；对本地测试环境更确定。 |
| `--metrics-recording-only` | 只记录不上报 metrics（Chromium 语义：禁用上报，仍保留本地记录） | 与 background-networking 一起压掉遥测 | 不是“禁止一切记录”；不要把它当成安全开关。 |
| `--disable-sync` | 禁用 Chromium 同步 | 未登录/不需要账号同步 | 本地工具无感。 |
| `--disable-features=msSmartScreenProtection` | 关掉 WebView2 的 SmartScreen 保护 | 与 wry 默认意图一致；避免本地页面触发 SmartScreen 检查/UI | wry 默认也禁，重列无额外代价。 |
| `…,msEnhancedTrackingPreventionEnabled` | 关掉增强跟踪防护 | 本地页面不需要；避免资源/行为差异 | 同上。 |
| `…,TranslateUI` | 关掉翻译 UI | 纯中文本地页面 | 同上。 |
| `…,PasswordLeakDetection` | 关掉密码泄露检测 | 本地无登录场景 | 若未来做带登录的远程页面，重新评估。 |
| `…,msSingleSignOnOSForPrimaryAccountIsShared` | 关掉 Edge 的 OS 主账号 SSO 共享 | 不让 WebView 借用系统账号 | 本地无登录场景；和 `--disable-sync` 同向。 |

**设计意图归纳**（从 flags 反推，代码中没有统一注释）：本地性（禁代理、禁后台网络、禁组件更新/同步）+ 隐私（禁崩溃上报、禁 metrics、禁 SSO/密码检测/跟踪）+ 可预测（禁 SmartScreen/翻译 UI、固定 sRGB、禁 QUIC）+ 实验特性开关（来源不明）。新增/删除任何一项前：**两窗一起改** → 重启全流程（single instance 保证新进程）→ 回归启动（dev 前 3 次 + release）、HDR/SDR UI 颜色、字体重排、设置页、触控板缩放、动画；必要时清 `EBWebView` 做 A/B。**不要**在运行时用环境变量临时加 `--remote-debugging-port` 后忘了（见 §4.9，仅调试）。

**查生效参数**：`Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" | Select-Object -ExpandProperty CommandLine`，应能看到上述开关（浏览器进程命令行；宿主 exe 由 `--webview-exe-name`/父子关系识别，实际字段以本机为准）。

### 4.7 性能、节拍与日志

- **启动时间线**（[15](15-性能预算与降级.md)、[05b](../2-架构/05b-启动与页面状态机.md)）：`index.html` 在 module 脚本前写 `window.__tNav = performance.now()`；`main.ts` 挂载后 `flog("[boot] main.ts 挂载完成 +…ms（自 __tNav）")`，与 `OverlayWindow.vue` 的 `onMounted` 打点分离“前端 boot（历史实证 330–600ms）vs WebView2 本体冷启动（`__tNav` 之前）”。启动阶段日志 `[startup] phase S1-kernel … S4-overlay`、`[page]`、`[ready]`；`[startup][b6] controller ready 上界` 在 setup 打印 `overlay.url/settings.url`（诊断初始导航）。
- **不要加计时器**：页面通道 `startup/page.rs` 无 ack/load 看门狗、无心跳陈旧判定；失败由 `NavigationCompleted(ok=false)`、前端 `overlay_page_ready` 握手、`page_crashed` 上报驱动；挂死由下一次 `ensure_for_session`（用户动作触发）补导航。唯一的 3s 是抓帧看门狗（`budget::CAPTURE_ABANDON`），不属页面车道。
- **主线程纪律**：`#[tauri::command]` 同步函数在 WebView2 宿主 UI 线程（主线程）执行。跨进程窗口查询/`DwmGetWindowAttribute`/WGC 抓帧/PNG 编码/文件 I/O/显示器枚举都必须 `async fn` + `tauri::async_runtime::spawn_blocking`（`commands/mod.rs` 文件头）。违反后果：消息泵停摆 → 页面冻结 / 动画错位 / “未响应”。已有正确范式：`open_settings`、`merge_logs`、`save_capture` 等（看 `*_impl` 自由函数 + `spawn_blocking`）。新增命令照抄：async 层只读 `State` 快照，纯数据 move 进闭包。
- **合成与节拍**：WebView2（Chromium 合成）与 HDR 层（WinRT Composition 时间线）是两套合成器，最终由 DWM 合成（`gestures.rs` 注释）。WinRT 迁移后确认过渡/动画走 WinRT 时间线，应用不逐帧 Present；WebView 页面动画（工具栏等）由 Chromium 驱动。**性能取证时不要用 GDI BitBlt 屏幕采样与动画并发**（会把 DWM `DwmFlush` p50 从 ~8.3ms 压到 ~16.5–17.3ms）；用 DwmFlush-only / ETW / WGC（[15](15-性能预算与降级.md) §四、[16](16-Windows平台经验.md) §七.55）。CDP `Page.captureScreenshot` 只截 WebView 内容，且同样会给合成器加负载——别拿它当“整窗无干扰”的节拍依据；要验证原生层是否上屏用 `NLS_NO_SELF_EXCLUDE=1` + ffmpeg `ddagrab` 读 raw FP16（README、[15](15-性能预算与降级.md)）。
- **dev watcher**：Vite 必须忽略 `src-tauri`、`target`、`logs`、`临时`、`*.log`、`node_modules`、`.git`（`vite.config.ts` 已配）。`pnpm dev` 与手起 exe 互斥；dev server 用完即关（按需启动），不要长期挂机空转（[14](14-构建与质量门禁.md) §一）。Vite 首航时 `optimizeDeps.include` 已提前预构建；`hmr.overlay:false` 是中文路径下的规避，不是可优化项。
- **隐藏 settings 的节流**：`backgroundThrottling: "disabled"` 让隐藏设置窗的 JS 定时器继续跑（30s 心跳 `settings_page_ready`，`SettingsWindow.vue`；prewarm 由后端 `settings-prewarm` 事件推送）。后端 `SETTINGS_READY_GRACE_MS=10_000`、`SETTINGS_READY_STALE_MS=90_000`（`lib.rs`）：失焦后 10s 内不判死页，心跳超 90s 才兜底关闭；别把这两个常量与 `backgroundThrottling` 拆开改。
- **日志**：前端 `flog(msg, level, {source, code})`（`src/flog.ts`）→ `invoke("frontend_log", {level, line, source, code})` → 后端按级别路由 `nlog_err!/nlog_warn!/nlog!/nlog_debug!`。error/warn 立即发送，info/debug 100ms 或 10 条批量；失败入本地队列（256 上限，满丢最旧），下次补发。release 无控制台，`console.*` 只是镜像，**必须 flog 才有文件证据**。日志路径：dev 项目根 `logs/`（`CARGO_MANIFEST_DIR` 上一级）；release `%APPDATA%\com.nanashot.screenshot\logs`（用户 `log_dir` 可改，改动即时生效）；error 永久保留（5MB 软上限），warn 30 天、info 7 天、debug 1 天并受子限额（[13](../3-子系统/13-设置日志与可观测性.md) §四，以 `logger.rs` 常量为准）。
- **环境开关**：`NAHIDA_LOG`（本项目级别，debug 放行）、`NAHIDA_LOG_LIBS`（第三方）、`NAHIDA_STDOUT`；探针 `NLS_*` 全表见 [08](../2-架构/08-契约-命令事件坐标.md) §五。前端 `NLS_PLAN_LOG` 是 **localStorage**（不是环境变量）：在 DevTools 控制台 `localStorage.NLS_PLAN_LOG="1"` 后重开窗口才生效（`OverlayWindow.vue`）。`NLS_NO_SELF_EXCLUDE=1` 调试抓屏时别忘了恢复（会把自己的层拍进截图）。

### 4.8 安全与权限

**Tauri 2 capabilities（`src-tauri/capabilities/default.json`，【代码】）**：

```json
{
  "identifier": "default",
  "windows": ["overlay", "settings"],
  "permissions": [
    "core:default",
    "core:event:default",
    "core:window:allow-set-focus",
    "core:window:allow-is-visible",
    "core:window:allow-start-resize-dragging",
    "core:window:allow-start-dragging"
  ]
}
```

- **允许的前端窗口 API**：`setFocus()`（SettingsWindow）、`isVisible()`（SettingsWindow：`setNoticeReady(await getCurrentWindow().isVisible())`、聚焦前判断）、`startResizeDragging("SouthEast")`（设置窗右下角自绘 resize）、`startDragging`（保留；当前前端搜索未见调用）。`getCurrentWindow().label` 不需要单独能力（窗口元数据）。**新增任何 `@tauri-apps/api/window` 调用**（如 `setAlwaysOnTop`、`setSize`、`minimize`）前，先加对应 `core:window:allow-*` 到这个文件，否则运行时报权限错误（开发时容易误以为是 API 不存在）。别把整个 `core:window:default` 加进来了事——最小授权是基线。
- **自定义命令不在 capabilities 列表里**：Tauri 2 的权限系统管的是 core/plugin 命令；本项目的 74 个 `#[tauri::command]` 经 `invoke_handler(generate_handler![…])` 注册，由页面任意脚本直接 `invoke`。因此**页面一旦能执行 JS，就能调用全部命令**——这是 `csp:null` 风险的实际落点（命令参数是受信前端语义，不是对抗性校验）。
- **插件**：
  - `tauri-plugin-dialog` 2.9.0：在 Rust 侧 `app.dialog().file()` 弹文件/目录框（`commands/mod.rs` 的 `pick_save_dir`/`pick_log_dir`/`pick_exe_file` 等，`blocking_pick_folder/file(s)`）；前端没有 `@tauri-apps/plugin-dialog` 调用、也没有 `dialog:*` capability——**不要**把文件选择改到 JS 侧，否则要加权限并重审作用域。
  - 没有 fs / shell / http / opener / updater 插件；`capabilities` 里也没有 fs 作用域。不要因为“方便”引入 fs 插件（会扩大 WebView 可访问面）。
- **CSP 取舍**：`csp:null`。Tauri 在配置 CSP 时会给页面注入；本项目没有远程内容、没有用户提供的 HTML、没有 `<a href>` 打开外部页（当前源码搜索无导航拦截 `navigation_handler` 设置）。风险模型：本地页面被注入（XSS/第三方脚本/DevTools 调试误操作）→ 全部命令可调（保存/读取日志/打开对话框/改设置等）。加固候选（**未实施，需实测**）：
  - 配置 `app.security.csp`（如 `default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src ipc: http://ipc.localhost`，具体指令取决于 Tauri 2 的 IPC 协议与 Vite 产物；Vue scoped style 需要 `style-src 'unsafe-inline'`，`ttf` 字体、`data:` 图片要列全）；
  - 给窗口加导航白名单（只允许 `tauri.localhost`/devUrl 同源；拒绝外部 URL/`javascript:`）；
  - 去掉 `--enable-experimental-web-platform-features`（若确认无用）；
  - 最小化 `capabilities`（已是最小，新增 API 时别扩）。
  改这些必须同时验证 dev 与 release、页面握手、`invoke`、字体加载、拖拽/缩放；不要在文档任务里“顺手改”。
- **开发 vs 发布的安全差异**：dev 页面来自 `http://127.0.0.1:1420`（本机 Vite，可热更新），debug 构建默认开 DevTools，任何本机进程都可能抢 1420（`dev-vite.mjs` 只清 vite，不杀别人）；release 页面来自嵌入 exe 的 `dist`、无 dev server、无 DevTools（默认）。**不要把 dev 的“能加载远程/能改页面”当作发布安全基线**。
- **单实例与 profile 锁**：`run()` 用命名互斥体 `Global\NanaShot.SingleInstance`，已存在则退出（只 `eprintln` 一行，release 无控制台）；防的是两个进程同时用同一 WebView2 UDF/热键。无痕不做、UDF 保留本地数据的后果见 §4.3。**不要**为了“省去重启”给第二个实例换 UDF：会变成两套 profile/两套热键竞争，超出设计。
- **代码签名/自动更新**：均未接入（Tauri 配置无 updater/signing）；这不影响 WebView2 层，但决定了安装/首次运行体验（SmartScreen），见根 README 与 [19](19-发布状态与已知限制.md)。

### 4.9 观测、调试与故障排查

**日志与证据优先级**：先看 `[page]`（导航/握手/READY）与 `[startup]`（阶段、controller ready、RasterizationScale）→ `[settings]`（创建/呈现/心跳）→ `[hdr-layer]`（这不是 WebView 问题）→ 前端 `flog` 的 `[front]` 行；再动手。日志文件位置见 §4.7；`frontend_log` 进入的级别由 `NAHIDA_LOG` 控制（debug 默认滤除，`nlog_debug!` 用于逐帧/逐点，不要用它打正常路径）。

**DevTools / CDP**：

- debug 构建：Tauri 默认启用 WebView2 DevTools。透明无边框窗口下右键菜单/快捷键可能被页面拦截或没有可点的标题栏；可用 Tauri 的 `open_devtools`（Rust 侧 API）或临时用 CDP。当前仓库没有 `open_devtools` 调用【代码】。
- **CDP（仅调试；本项目未内置）**：WebView2 支持环境变量 `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`（追加浏览器参数）【上游】。可用 shell 临时启动：

```powershell
$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--remote-debugging-port=9222"
# 再启动 dev/release exe（同一 shell）；随后访问 http://127.0.0.1:9222/json 拿 webSocketDebuggerUrl
```

  【待确认/待实测】该环境变量是否与 `additionalBrowserArgs` 合并/覆盖、在本仓库 wry 0.58.2 下是否稳定；不要写进 `tauri.conf.json`（release 暴露 CDP = 任意本地进程可控制页面）。用 `Page.captureScreenshot` 只能拿 WebView 内容（透明区域/原生 HDR 层不在其中）；整屏/原生层验证走 `NLS_NO_SELF_EXCLUDE=1` + `ddagrab` raw FP16（[15](15-性能预算与降级.md)）。采样截图会扰动合成，**不要**在量 DwmFlush 节拍时并发。
- 已有实机自动化脚本（`scripts/e2e-smoke.ps1`、`verify-gesture.ps1`、`verify-stage.ps1` 等）通过前端命令/后端探针驱动会话；它们不依赖 DevTools。改 WebView 行为后先跑这些或 `verify-all.ps1`（不跑构建/应用测试的文档任务除外）。

**故障排查表**（症状 → 根因/证据 → 处理）：

| 症状 | 先查 | 根因 / 处理 |
|---|---|---|
| release 启动白页/永久转圈 | `[page] nav started: http://127.0.0.1:1420`；构建日志 `cargo:dev=true` | 漏 `--features custom-protocol` → 重编；见 §3.2。 |
| release 页面连到 1420 | 同上；是否误用 `cargo build --release` | 同上；也检查是否本机 dev server 在跑造成“假正常”。 |
| dev 启动黑屏 13–55s | `devUrl` 是否 `localhost`；本机 `curl 127.0.0.1:1420`；Vite 是否起 | `localhost`→`::1` 解析问题；必须 127.0.0.1（`vite.config.ts` 注释）。 |
| dev 首航 20s+ / node 高 CPU | Vite watcher 是否扫 `src-tauri/target`、`logs`；`node` 进程 | `server.watch.ignored` 已配；确认没有被临时覆盖；重启 dev server。 |
| 首航突然 24–44s | 是否新加了 Chromium occlusion/background 参数 | 撤销所有这类参数（05b §7）；不要“留一个试试”。 |
| `pnpm dev` 报端口占用/起不来 | 1420 监听进程；`dev-vite.mjs` 输出 | 只杀 vite；非 vite 占用会明确报错（不猜不杀）；手起 exe 与 dev 互斥。 |
| 页面停在 `Navigating` | `[page]` 日志；Vite 是否可访问；WebView2 子进程是否起 | dev server 未起/watcher 慢；或用 release 验证是否 feature 问题。 |
| 页面 `Failed`/白屏但能抓帧 | `[page]` 的 `completed`/`js crash`；`[ready]` | 事件驱动状态机；看 `page_crashed` 的签名；下一会话 `ensure_for_session` 重试；没有计时器不要加“等 N 秒”。 |
| 改 Rust 不生效 | dev 进程树/exe mtime；是否残留旧 exe | 官方 watcher 重建/重启；停整个进程树；不要怀疑框架（[14](14-构建与质量门禁.md)）。 |
| 设置窗打不开/首次慢 | `[settings]` 日志（惰性创建/预创建失败/hwnd）；overlay 是否 Ready；`current_exe` 目录 | `create:false` 需懒建/预创建；precreate 只在 overlay 握手后；2s 兜底；若卡在 `SETTINGS_SHOW_PENDING` 看 [19](19-发布状态与已知限制.md) §四（待复核）。 |
| 设置窗打开瞬间页面点不动/快捷键穿插 | `settings_visible()` 是否覆盖打开中；`SETTINGS_SHOW_PENDING` | 已知风险：`settings_visible` 只查 `settings_opening` 或窗口可见，未覆盖 show pending；见 [17](17-工程方法论与踩坑索引.md) B 表、[19](19-发布状态与已知限制.md) §二.11（待复核，不在本文改）。 |
| 设置窗打开后消失 | 是否失焦；心跳是否陈旧（>90s）；是否刚过 10s grace | 设计：失焦不即关，仅 JS 死页（心跳陈旧）兜底关；正常由 ✕/Esc 关。 |
| 设置窗白/死页 | `[settings]` 心跳、`page_crashed` | 设置页崩溃会上报 `page_crashed`（label != overlay）→ 销毁窗口、下次重建；死页失焦兜底。 |
| 混合 DPI 副屏 UI 变小/错位 | 日志有无 `[startup] overlay RasterizationScale=…`；是否 `ICoreWebView2Controller3` 可用 | 钉死失败（旧 Runtime/接口变化）→ 静默跳过；检查 Runtime 版本、重编/升级；不要用“每屏一个 WebView”（§4.5）。 |
| 触控板捏合失效/整页缩放 | `zoomHotkeysEnabled` 是否被删；`onWinWheelCapture` 是否被改 | 前者提供事件、后者挡浏览器缩放；两者配套。 |
| 页面出现异常/无日志 | 是否有 `flog`；release 无 console | 关键路径只用 `console.*` 的代码要补 `flog`；dev 可在 DevTools 看 console。 |
| WebView2 Runtime 缺失 | 注册表 `pv`；安装器日志 | 安装器应已装；缺失时手动装 Evergreen Runtime 或改用带 embedBootstrapper 的构建；应用没有自检（§4.2）。 |
| 改 `additionalBrowserArgs` 后第二个窗打不开 | 两窗参数是否一致；`[settings]` 建环境日志 | 参数不同 → 环境创建失败；两窗逐字一致，重启验证；必要时清 `EBWebView` 做 A/B。 |
| 内存 600MB+ | 是否新增 WebView/隐藏页 | 已知取舍：本 Tauri 版本不做内存优化工作流（§4.4）。 |
| 截图里看到自己的 UI | `NLS_NO_SELF_EXCLUDE` 是否被设；自排除失败日志 `[wda] exclude_from_capture 失败` | 取消调试环境变量；检查自排除。 |

### 4.10 与本项目代码的对应（按文件）

| 文件 / 函数 | 与 Tauri/WebView2 的关系 |
|---|---|
| `hdr-screenshot-standalone/src-tauri/tauri.conf.json` | 本文 §2 的全部配置；两窗 args、`create:false`、NSIS、sidecar、CSP。 |
| `src-tauri/Cargo.toml` | `tauri`（tray-icon）、`custom-protocol` feature、`[[bin]] hkswallow`、`default-run`、profile；版本三处之一。 |
| `src-tauri/build.rs` | `tauri_build::build()`；前端 `dist` 在此/编译期嵌入相关。 |
| `src-tauri/capabilities/default.json` | 前端可用的 window API 白名单（§4.8）。 |
| `src-tauri/src/main.rs` | `windows_subsystem`、`--autostart` 子命令、`lib::run()`。 |
| `lib.rs::run` | 日志/单实例互斥体/配置读一次/热键 preinit → `Builder`（plugin dialog、manage 状态）→ `setup`（park、首航、热键/托盘/WGC 预热）；`generate_handler!` 74 命令。 |
| `lib.rs::setup` 内 `on_page_load` 闭包 | 只处理 overlay 的 `PageLoadEvent::Started/Finished`（过滤 about:blank 与 settings），驱动 `startup::page` 状态机（[05b](../2-架构/05b-启动与页面状态机.md) §3）。 |
| `lib.rs::park_overlay` / `reveal_overlay` / `show_overlay` | 可见态停靠、首帧后 show、可见后补导航；`#15652` 注释就在 `show_overlay`。 |
| `lib.rs::ensure_overlay_window` / `create_settings_window` / `maybe_precreate_settings` | 建窗兜底与 settings 懒建/预创建；`WebviewWindowBuilder::from_config` + 主线程约束。 |
| `startup/page.rs` | `Phase`、`Machine`、`initial_url`、`unique_url`、`ensure_for_session`、`kick`、`on_nav_*`、`on_handshake`、`reset_if_not_ready`；**无计时器**。 |
| `window_manager.rs::pick_overlay_scale` / `apply_overlay_scale` / `refresh_overlay_scale` | DPI 钉死（`ICoreWebView2Controller3`）与每屏补偿基准。 |
| `window_manager.rs::hide_from_taskbar` / `exclude_from_capture` / `set_overlay_hwnd` | `WS_EX_TOOLWINDOW`、`WDA_EXCLUDEFROMCAPTURE`、overlay 句柄登记。 |
| `window_manager.rs::enable_overlay_input` / `child_enable` | 模态期禁用/恢复 overlay 全部后代窗（含 WebView2 输入窗）。 |
| `window_manager.rs::overlay_visible_win32` / `settings_visible_win32` | 纯 Win32 可见性（避开 Tauri proxy 异步）。 |
| `commands/mod.rs` | `overlay_page_ready`（握手 → S4-overlay → 预创建 settings）、`settings_page_ready`（心跳）、`settings_data_ready`（消费 show pending）、`page_crashed`（overlay→Failed；settings→销毁）、`frontend_log`、`overlay_register_streams`、`settings_visible`；文件头主线程纪律。 |
| `src/main.ts` | `__tNav`、全局 error/unhandledrejection → `flog`/`page_crashed`（overlay）；`[boot]` 打点。 |
| `src/App.vue` + `src/composables/windowKind.ts` | 按 label 分发 Overlay/Settings；单进程多窗口不引入路由。 |
| `src/flog.ts` | 前端日志桥（批量/失败暂存/级别）；release 唯一可归因通道。 |
| `src/windows/OverlayWindow.vue` | `onWinWheelCapture`（挡浏览器级 zoom）、中键默认行为抑制、`NLS_PLAN_LOG`、`onMounted` 首航打点、事件注册。 |
| `src/windows/SettingsWindow.vue` | `setFocus`/`isVisible`/`startResizeDragging`、30s 心跳 `settings_page_ready`、prewarm 处理；设置页异步分包。 |
| `vite.config.ts` / `scripts/dev-vite.mjs` | dev 服务器、host/port、watcher ignore、HMR 浮层关闭、依赖预构建、端口清理。 |
| `scripts/release-build.ps1` / `.github/workflows/release.yml` | §3.2 的构建/打包/资产命名（0.1.0 起按 NanaShot 命名，0.1.12 同步）。 |
| `src-tauri/nsis-hooks.nsh` | `bundle.windows.nsis.installerHooks`：普通卸载时 `RMDir /r "$INSTDIR\logs"`（release 日志与安装目录一起清掉；用户自定义 log_dir 不动）。 |
| `src-tauri/src/hotkey_win.rs` | 不是 Tauri 插件：`RegisterHotKey` + 消息窗；`hkswallow.exe` 定位与拉起（`current_exe` 同级）。 |
| `index.html` | `<title>NanaShot</title>`（0.1.0 已同步；不影响窗口壳标题，但影响 DevTools/页面标题）。 |

---

## 5. 避坑、检查清单与改动影响面

### 5.1 改动检查清单

**改 `tauri.conf.json`**：

1. `productName`/`version`/`identifier`/bin 名改动 → 三处版本、安装目录、快捷方式、卸载注册表、发布脚本/CI、README/limitations/文档全部同步；`identifier` 不随品牌改。
2. 两窗 `additionalBrowserArgs` **逐字一致**；新增 flag 先问 §4.6 的四个目的（本地性/隐私/可预测/实验特性），并回归 dev + release。
3. 不要加 occlusion/background 参数；不要把 `--remote-debugging-port` 写进配置。
4. 新增窗口：`label` 加进 `capabilities.default.windows`；`App.vue`/`useWindowKind` 加路由；明确创建/销毁/复用/主题/首航策略；同 UDF 则参数必须与现有窗一致；不要新增第 3 个长期 WebView（05 硬边界）。
5. 改 `csp` 或安全项 → 必须验证 dev（Vite inline style/HMR）与 release（IPC/字体/资源），见 §4.8 候选。
6. 改 `bundle`/`nsis` → 跑一次 `release-build.ps1` 并核对安装目录内容（主 exe、`hkswallow.exe`、资源许可、`uninstall.exe`）；卸载“删除应用数据”后再确认设置/日志/profile 的清理范围。

**改 WebView2/页面代码**：

7. 重活进 `spawn_blocking`；同步命令只做原子读写/入队。
8. 不要用 `hidden` 窗口等导航（overlay 已改停靠可见态）；settings 只依赖前端握手。
9. 页面路径不要用 `cargo build --release` 单独验证；用 `pnpm build` → `cargo build --release --features custom-protocol` 或 `tauri build --features custom-protocol`。前端改完重新 `pnpm build` 以免嵌入旧 `dist`。
10. 事件循环里不要加计时器轮询页面；用事件/握手/下一个用户动作。
11. 加了前端窗口 API → 加最小 capability；加了插件 → 加 capability 并审查作用域；不要把 `dialog`/`fs` 放到 JS 侧。
12. 用 `flog` 留痕（含 `source`/`code`），别只 `console.*`。
13. 改动 DPI/触控板/窗口形态后按 §4.5 回归双屏（HDR scale=2 + TV scale=1；**副屏当前离线，恢复在线后**）、触控板捏合、Esc/右键/中键、任务栏带穿透、设置模态。

### 5.2 改动影响面速查

| 改动 | 影响 | 必测 |
|---|---|---|
| `productName` 改名 | 安装目录、快捷方式、卸载注册表、NSIS 产物名、文档 | 旧版→新名升级/并排安装、卸载残留；0.1.0 资产名；`%LOCALAPPDATA%\NanaShot` |
| `version` | 三处一致、NSIS 文件名、exe 版本资源、发布资产名 | `check-version.ps1`、安装器文件版本 |
| `identifier` | 设置/日志/WebView2 UDF 路径、卸载删数据范围 | 已于 2026-12-16 改为 `com.nanashot.screenshot`（旧设置本地迁移；WebView2 数据不迁移）；再改必须迁移旧数据 |
| `additionalBrowserArgs` | 两窗共享环境、UI 颜色/网络/遥测/崩溃转储 | dev+release 首航、HDR/SDR UI、设置、触控板、启动时长；必要时清 `EBWebView` A/B |
| `csp` / `capabilities` | 页面脚本/内联样式/IPC/窗口 API | dev+release 全流程；权限错误日志 |
| 窗口字段（透明/无边框/置顶/任务栏/焦点） | Z 序、输入模态、任务栏穿透、DWM 阴影/圆角 | 截图会话全路径；任务栏可点；失焦退出；设置 owner |
| `zoomHotkeysEnabled` | 触控板捏合事件；浏览器级缩放风险 | 预览缩放/平移；坐标不舍入错位 |
| `frontendDist`/`beforeBuildCommand` | release 嵌入内容、构建顺序 | 干净构建后页面版本戳、exe 新鲜度 |
| `custom-protocol` | release URL | 无 dev server 机器上启动、断网启动 |
| `externalBin`/sidecar | 改键录制、安装目录、zip | 安装后改键、便携目录并排、哈希 |
| NSIS `installMode`/`languages` | 权限/目录/语言 | silent 安装/卸载、中文/英文界面 |
| WebView2 Runtime 安装模式 | 安装器体积/联网需求/离线可用性 | 无 Runtime 的干净机（可用 VM/快照）安装 |
| 新增 WebView 窗口/控件 | 内存/启动/进程组/通知/DPI | 不新增（设计边界），否则重新评审 |

---

## 6. 待确认清单（不编造）

| # | 项 | 现状 / 需要什么证据 |
|---|---|---|
| 1 | 0.1.0 改名/旧名清理落地 | **已完成（2026-12-16）**：`productName`/version/主 bin/发布脚本/CI/index.html 与用户可见字符串已按 NanaShot/0.1.0 同步；内部标识（Cargo/npm/identifier/mutex/publisher/版权）已统一为 NanaShot；旧设置已本地迁移；silent 安装/卸载/启动/单实例与资产名已验证（见 §3.2 与 [19](19-发布状态与已知限制.md)）。跨旧名升级路径仍未验证【待确认】。 |
| 2 | WebView2 Runtime 缺失时的启动行为 | 应用无自检；`ensure_overlay_window` 失败后的托盘/热键实际可用性未实测。 |
| 3 | `ICoreWebView2Controller3` 的最低 Runtime 版本 | 未配置 `minimumWebview2Version`、未检测；失败静默 → 混合 DPI 风险。 |
| 4 | 两窗是否共用一个 renderer 进程 | 同源同 UDF 理论可复用；未做进程级实测（任务管理器/Process Explorer）。 |
| 5 | `--enable-experimental-web-platform-features` 的来历与必要性 | 仓库无注释/提交证据；建议 A/B 移除测试。 |
| 6 | wry 默认 `msWebOOUI,msPdfOOUI` 被覆盖后的实际影响 | 当前 flags 未包含；PDF/Web 菜单 UI 用例未测。 |
| 7 | CDP 环境变量与 `additionalBrowserArgs` 的合并/覆盖 | 上游文档支持该 env；本仓库 wry 0.58.2 未实测；不要写进配置。 |
| 8 | CSP 加固可行性 | 未实施；需按 Tauri 2 IPC/Vite dev 实测指令集。 |
| 9 | WebView2 UDF 实际目录形状 | Tauri 2 源码强制 `app_local_data_dir`；旧名清理后 UDF 为 `%LOCALAPPDATA%\com.nanashot.screenshot\EBWebView`（identifier 已改，目录为新路径）。 |
| 10 | 0.1.0 安装器在干净机无网/旧 Runtime 下的行为 | 当前默认 downloadBootstrapper；无干净机实测。 |
| 11 | 设置窗打开中（`SETTINGS_SHOW_PENDING`）的热键穿插风险 | 代码里 `settings_visible` 未覆盖 pending；待复核（不属本文档任务）。 |
| 12 | 空闲内存现行口径 | 619MB/WebView2 542MB 是旧布局、旧构建数字；当前布局未复测。 |

---

## 7. 交叉引用

- 架构边界：[05-总体架构](../2-架构/05-总体架构.md) · [07-前端模块地图](../2-架构/07-前端模块地图.md) · [08-契约：命令/事件/坐标](../2-架构/08-契约-命令事件坐标.md)
- 启动： [05b-启动与页面状态机](../2-架构/05b-启动与页面状态机.md) · [13-设置日志与可观测性](../3-子系统/13-设置日志与可观测性.md)
- 构建/门禁/性能： [14-构建与质量门禁](14-构建与质量门禁.md) · [15-性能预算与降级](15-性能预算与降级.md) · [16-Windows平台经验](16-Windows平台经验.md) · [17-工程方法论与踩坑索引](17-工程方法论与踩坑索引.md)
- 发布：[19-发布状态与已知限制](19-发布状态与已知限制.md)
