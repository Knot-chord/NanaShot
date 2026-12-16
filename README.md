# NanaShot

**Windows 11 HDR 截图工具**：16-bit scRGB 捕获 → 原生 HDR 预览 → 内联标注 → PNG / JXR / TIFF 导出，保留高光与色彩。

![Windows 11](https://img.shields.io/badge/platform-Windows%2011-0078D6?style=flat-square)
![HDR](https://img.shields.io/badge/HDR-scRGB%20FP16-0f9d58?style=flat-square)
![Tauri 2 + Vue 3](https://img.shields.io/badge/Tauri%202%20%2B%20Vue%203-2f7d74?style=flat-square)
![Version](https://img.shields.io/badge/version-0.1.0-blue?style=flat-square)
![License](https://img.shields.io/badge/license-MIT-lightgrey?style=flat-square)

> **0.1.0** · 首个公开发布版 · 已发布 GitHub Release `v0.1.0`（仓库 `Knot-chord/NanaShot`，2026-12-16） · 安装包**未代码签名** · 完整边界见 [`limitations.md`](limitations.md)

## ① 痛点：截图时的六件别扭事

- **快速截屏（游戏 / 视频）常常落空**：精彩瞬间一闪而过，按下热键工具慢半拍、画面卡一下，或者抓不到 HDR 视频/硬件平面的画面（黑帧）；想要“按一下就定格”往往没有顺手的方案。
- **高光被裁掉、发灰或过曝**：HDR 屏上高光超出 SDR 范围被直接裁白，或者 UI 和高光一起被压进 SDR。
- **HDR 屏上连 SDR 内容也会变色**：开了 HDR，桌面、网页、办公软件里的 SDR 内容也被重新映射；直接抓屏或统一套 HDR 滤镜会让 SDR 发灰/偏亮/偏暗。Windows 自带截图工具的色彩校正偏向 HDR 游戏/视频，对 HDR 感知应用仍可能过亮；不少第三方截图工具也仍需切兼容模式或手动 HDR 滤镜。
- **截完还要再加工**：截个窗口，被遮挡就只剩桌面；截完再开编辑器画箭头、打码。
- **工具越来越“办公化”**：贴图、账号、云同步、长截图、历史记录、独立编辑窗口越堆越多；你只想按一下热键，截完，保存，核心截图反而被埋没。
- **界面和动效不好看**：功能强的截图工具常常一脸工程面板气，窗口、工具栏、提示条风格各玩各的，过渡生硬；截图这件高频小事也值得一套漂亮、统一、跟手的 UI 和动画。

## ② 这是给你的答案

NanaShot 把这件事收成一步：**按热键 → 框选 / 点窗口 / 全屏 → 确认 → 标注 → 保存或复制**。

### 给谁用

**给把截图当成高频小动作、而不是一套办公流程的人。**

| 适合 | 不适合 |
|---|---|
| HDR 屏用户：截出来颜色不对、高光总爆 | 需要贴图置顶、OCR / 录屏 / GIF、滚动长截图的人 |
| 游戏 / 看视频时想马上留住一帧的人 | 要云同步、账号、历史库、移动端的人 |
| 只想记住一个热键、截完就走的人 | 要多语言界面、自动更新、商业支持的人 |
| 要留存真 HDR 原件（JXR / TIFF）的人 | 要强编辑器（多图层 / 滤镜 / 抠图）的人 |

如果你属于左栏，按 `Shift+F1` 就行；右栏的能力明确不做（见「注意事项」）。

按下 `Shift+F1`，屏幕定格压暗，拖出选区，顶部是模式条：

<img src="docs/assets/readme-01-select.webp" alt="NanaShot 框选界面：桌面压暗，选区保持原亮度，顶部为截图模式工具栏" width="720">

*框选界面：选区外压暗，选区保持原亮度。*

五个直接收益：

| 你想要的 | NanaShot 给你的 |
|---|---|
| 颜色对 | HDR 全链路保留高光与色彩，导出时再选 PNG / JXR / TIFF |
| 普通截屏 | 区域 / 窗口 / 全屏共用一条路；截完就地标注、保存或复制，不用开第二个工具 |
| 快速截屏 | 热键唤起即抓帧定格；不抢焦点、不等 overlay；游戏 / 视频也能截 |
| 好看 | Nahida 设计风格 + 统一动效；原生圆角/边框/窗口悬停亮区，逐屏缩放一致 |
| 不操心 | 默认热键 `Shift+F1`；不驻留主窗口，不检查更新、不自动联网 |

## ③ 它怎么解决

- **普通截屏**：区域 / 窗口 / 全屏三模式共用 抓帧 → 呈现 → 确认 → 标注 → 保存 / 复制；多屏逐屏处理。
- **快速截屏**：热键唤起即抓帧、画面先冻结（overlay 后到只影响工具栏）；不抢被截窗口焦点。
- **抓得对**：Windows Graphics Capture 抓 FP16 scRGB 帧，不可用时依次退到 DXGI、GDI；整帧黑帧直接拦下。
- **显色对**：原生 D3D11 + WinRT Composition 呈现（压暗、虚化、成品图、边框、窗口悬停亮区）；HDR 像素从不经过 WebView2。
- **改得顺**：9 种标注 + 撤销 / 重做 + 按工具记忆的样式面板；选中 / 悬停只加外环带，不压暗本体。
- **存得全**：保存与复制同一条管线；PNG（8 / 16 bit）、JXR（FP16 原始 HDR）、TIFF（浮点 scRGB）；导出格式随映射档。
- **看着顺**：Nahida 设计风格（奶油底 + 抹茶绿）；统一动效令牌（Apple 式缓动、快/中/慢/形态）；原生圆角、边框、窗口悬停亮区；提示条与工具栏同材质；逐屏 DPI 缩放一致。

## ④ 功能清单

> 现行能力与规则见 [`02-功能规格`](docs/1-产品与设计/02-功能规格.md)、[`04-消费端逻辑规格`](docs/1-产品与设计/04-消费端逻辑规格.md)。

| 分组 | 能力 |
|---|---|
| 普通截屏 | **区域**（矩形 / 圆形 / 任意形状；`Shift` 锁正方形、正圆、45°）、**窗口**（悬停亮区 + 边框 / 标题，被遮挡也能截）、**全屏**（落点屏）；WGC → DXGI → GDI 三级降级；黑帧拦截 |
| 快速截屏 | 全局热键唤起即抓帧定格（先抓帧、后补 UI）；不抢焦点、不等 overlay；连拍（默认关）；与普通截屏共用同一条路径 |
| 标注与预览 | 9 种标注：矩形、椭圆、箭头、直线、画笔、橡皮擦、文字、高亮、马赛克；撤销 / 重做；样式面板按工具记忆；取色器采样真实 HDR 值；滚轮缩放、拖拽平移、双击复位；橡皮擦滚轮调大小；部分映射 |
| 导出与色彩 | 以 HDR / SDR 预览；映射档：全映射 / 全不映射 / 部分映射；PNG（8 / 16 bit）、JXR（f16）、TIFF（f32 / f16）；色调映射：自动 / 明亮 / 自然 / 自定义；文件名与子目录模板；保存与复制同源 |
| 多屏与窗口 | 落点屏 = 唤醒时光标所在屏；HDR + SDR 混合拓扑按屏幕相对位置逐屏映射拼接；逐屏 DPI 补偿；窗口遮挡判据与 DWM 圆角适配 |
| 界面与动效 | **Nahida 设计风格**（奶油底 / 抹茶绿）；统一动效令牌（Apple 式曲线）；原生圆角、窗口悬停亮区与边框；逐屏 DPI 缩放；提示条与工具栏同材质 |
| 设置与系统 | 截图 / 处理 / 保存 / 系统 4 页设置；托盘常驻；计划任务开机自启；单实例；分级日志与轮转 |

**默认热键**：`Shift+F1` 唤起 · `Shift+F2` 连拍（默认关，可在设置开启）· `Ctrl+Alt+Esc` 紧急退出显示层（均可改）。
**会话内**：`Enter` / ✓ 确认 · `Esc` / 右键 取消 · `Delete` 删除选中标注或部分映射区域 · 滚轮缩放 · 空白 / 中键拖拽平移 · 双击复位。

## ⑤ 原理（可跳过）

```text
WGC 抓帧(FP16 scRGB) → WinRT Composition 四层视觉栈(压暗 / 虚化 / 成品图 / 边框)
  → WebView2 只做 DOM UI、指针与坐标 → 后端 core::display::plan() 统一决策几何与色彩
  → D2D 标注合成 → 保存 / 复制
```

- **HDR 像素不进 WebView2**（它只输出 SDR）：显示交给原生层，WebView2 只管工具栏和输入。
- **显示与导出同一判定**：`plan()` 按落点屏支持集、映射档与最终像素是否超出 SDR 域，决定看什么、存什么。

架构见 [`05-总体架构`](docs/2-架构/05-总体架构.md)，色彩 / 格式见 [`10-HDR与色彩管线`](docs/3-子系统/10-HDR与色彩管线.md)，图层 / 标注见 [`11-显示图层与标注引擎`](docs/3-子系统/11-显示图层与标注引擎.md)。

## ⑥ 怎么用：一条龙上手

### 1. 安装或解压

| 下载 | 说明 |
|---|---|
| `NanaShot-Setup-0.1.0-x64.exe` | **推荐**。单 exe NSIS 安装包，默认装到 `%LOCALAPPDATA%\NanaShot`（当前用户，无需管理员）。 |
| `NanaShot-0.1.0-windows-x64-portable.zip` | 便携包。解压到任意目录，**两个 exe 必须同目录**，直接运行 `NanaShot.exe`。 |

- **WebView2**：Windows 11 自带 Runtime；若缺失，安装器默认会联网下载引导程序并静默安装（需要网络）。
- **未签名**：首次运行可能弹 SmartScreen「未知发布者」→「更多信息」→「仍要运行」。可用 Release 的 `SHA256SUMS.txt` 校验；被隔离标记拦住时先 `Unblock-File .\NanaShot-Setup-0.1.0-x64.exe`。
- **要求**：Windows 11；HDR 截图需系统「使用 HDR」开启。

### 2. 装完先验两件事

- **启动**：运行安装包或打开便携版，启动 `NanaShot.exe`。**不会弹主窗口**；托盘出现 NanaShot 图标，右键有「设置 / 退出」。
- **按热键**：按 `Shift+F1`（默认热键）。屏幕定格并压暗，顶部出现功能条；落点屏是光标所在屏。

看到功能条就说明装好了；下面开始截第一张。

### 3. 普通截屏：三种模式，同一条路

- **区域**：拖拽画框（`Shift` 锁正方形 / 正圆 / 45°），可拖边角调整；`Enter` 或 ✓ 确认。
- **窗口**：悬停亮区 + 边框 / 标题，点击确认；被遮挡也能截。
- **全屏**：点顶部全屏按钮，直接确认落点屏。
- 三种模式确认后都进入成品图与标注工具栏。按 `Esc` 关本次会话，软件仍留托盘。
- **快速截屏**：玩游戏 / 看视频时也是同一个热键 `Shift+F1`——按下即抓帧定格，再按上面流程拖选 / 点窗口 / 全屏；不抢焦点、不用等工具栏出现。

### 4. 标注与预览

- **工具**：工具栏左侧「工具 ▾」选矩形、椭圆、箭头、直线、画笔、橡皮擦、文字、高亮或马赛克；在成品图上拖拽即可画。
- **样式**：点「样式」图标打开样式面板，按工具调颜色、粗细、字号、大小、透明度、HDR 亮度；选中已有标注可改样式，`Delete` 删除；撤销 / 重做在工具栏。
- **预览**：滚轮缩放，空白 / 中键拖拽平移，双击复位；橡皮擦状态下滚轮调大小。

<img src="docs/assets/readme-02-annotate.webp" alt="NanaShot 标注界面：成品图上的标注与样式面板（颜色、粗细、透明度、HDR 亮度）" width="720">

*标注与样式面板：选中标注后可直接改颜色、粗细、透明度与 HDR 亮度。*

### 5. 保存 / 复制

- **保存**：点「保存」，默认落到 `%USERPROFILE%\Pictures\Screenshots`，按设置写 PNG / JXR / TIFF。
- **复制**：点「复制」把成品图写入剪贴板（PNG + 8-bit 兜底格式），可在其他应用直接粘贴。
- **格式**：设置只决定勾选哪些容器；全映射 / 全不映射 / 部分映射按规则决定最终生成哪些文件，详见 [`04-消费端逻辑规格`](docs/1-产品与设计/04-消费端逻辑规格.md)。

<img src="docs/assets/readme-04-mapping.webp" alt="NanaShot 标注工具栏：处理方式下拉菜单（全映射 / 全不映射 / 部分映射）与 HDR / SDR 预览切换" width="720">

*处理方式与预览切换：全映射 / 全不映射 / 部分映射决定导出哪些格式，旁边切换 HDR / SDR 预览。*

### 6. 设置与数据位置

<img src="docs/assets/readme-03-settings.webp" alt="NanaShot 设置页：截图 / 处理 / 保存 / 系统 四个标签页" width="720">

*设置页，截图 / 处理 / 保存 / 系统 四页。完整字段见 [`02-功能规格`](docs/1-产品与设计/02-功能规格.md)。*

- **设置**：`%APPDATA%\com.nanashot.screenshot\settings.json`
- **日志（release）**：`%APPDATA%\com.nanashot.screenshot\logs\`（开发时在项目根 `logs/`）
- **WebView2 缓存 / 标注样式**：`%LOCALAPPDATA%\com.nanashot.screenshot\`（标注样式在 localStorage）
- **默认保存目录 / 安装目录**：`%USERPROFILE%\Pictures\Screenshots`（可在设置改）/ `%LOCALAPPDATA%\NanaShot`

### 7. 更新与卸载

- **更新**：下载新版安装包直接覆盖安装；**不检查更新、不自动联网**。
- **卸载**：Windows 设置 → 应用 → NanaShot → 卸载，或运行 `uninstall.exe`；卸载器勾选「删除应用数据」会连设置、日志、WebView2 数据一起清掉，不勾选则保留。

## ⑦ 注意事项 / 它不管什么 / 已知限制

- **未签名**：首次运行可能触发 SmartScreen「未知发布者」，按上面“更多信息 → 仍要运行”处理；这不是 bug。
- **明确不做**：OCR、录屏 / GIF、贴图置顶、滚动长截图、云同步 / 账号、自动更新、多语言界面（安装器支持简中 / 英文）。
- **只支持 Windows 11**；双 HDR 屏理论支持但**暂未测试**，其它缩放组合未测。
- **已知取舍**：UI 与 HDR 高光同帧时存在 8bit 码值物理冲突，统一回退 INV 基线；每次唤醒有一次固定的重建开销（已记录）；极端复杂的自由形状只记录、不适配；多屏混合 DPI 受 WebView2 单控制器单缩放限制，UI 已逐屏补偿。
- **完整清单**：[`limitations.md`](limitations.md) · [`19-发布状态与已知限制`](docs/4-工程与经验/19-发布状态与已知限制.md)。

## ⑧ 遇到问题怎么查

1. **先看日志**：设置 →「系统」→ 打开日志目录 / 合并日志 / 清空日志；release 日志在 `%APPDATA%\com.nanashot.screenshot\logs\`，按 error / warn / info / debug 分级，自动轮转保留。
2. **再对设置**：保存格式勾选（JXR / TIFF 都未勾时只出 PNG）、映射档、色调映射、应用黑白名单、保存目录与文件名模板是否符合预期；改设置即时生效。
3. **按症状查文档**：日志与设置窗行为见 [`13-设置日志与可观测性`](docs/3-子系统/13-设置日志与可观测性.md)；按“症状 → 根因 → 对策”检索见 [`17-工程方法论与踩坑索引`](docs/4-工程与经验/17-工程方法论与踩坑索引.md)；WebView2 / 启动问题见 [`20-Tauri与WebView2`](docs/4-工程与经验/20-Tauri与WebView2.md)。

## ⑨ 开发 / 文档分工 / 许可

### 开发

```powershell
# 环境：Windows 11 + Node.js + pnpm + Rust（MSVC 工具链）+ WebView2 Runtime
cd hdr-screenshot-standalone
pnpm install
pnpm dev        # Vite 1420 + Tauri 应用；不要与已构建 exe 同时开
pnpm build      # vue-tsc + vite build
pwsh -NoProfile -File scripts\verify-all.ps1      # 全量门禁

cd ..
pwsh -File hdr-screenshot-standalone\scripts\release-build.ps1   # 发布构建
```

```text
代码/
├─ hdr-screenshot-standalone/   # Tauri 应用：src/（前端）、src-tauri/（Rust + tauri.conf.json）、scripts/
├─ docs/                        # 深度文档（入口 docs/README.md）
├─ README.md / CHANGELOG.md / limitations.md
└─ .github/workflows/           # CI 与 release
```

- **构建 / 门禁 / 发布**见 [`14`](docs/4-工程与经验/14-构建与质量门禁.md)；**Tauri 配置 / WebView2 运行时 / 排障**见 [`20`](docs/4-工程与经验/20-Tauri与WebView2.md)；**契约 / 踩坑**见 [`08`](docs/2-架构/08-契约-命令事件坐标.md)、[`17`](docs/4-工程与经验/17-工程方法论与踩坑索引.md)。
- **发布**：`.github/workflows/release.yml`（tag `v*` 或手动；当前在仓库 Actions 中手动启用，或本地 `scripts/release-build.ps1`）；发布资产为安装包 `NanaShot-Setup-<版本>-x64.exe` 与便携 zip `NanaShot-<版本>-windows-x64-portable.zip`（见 [Releases](https://github.com/Knot-chord/NanaShot/releases)）。
- **版本**：`package.json` / `Cargo.toml` / `tauri.conf.json` 三处一致（`scripts/check-version.ps1`）。

### 文档分工

**README（这里）= 最短上手 + 一条龙**；**docs = 深度参考与契约**。每篇文档解决什么问题、什么时候读，见 [`docs/README.md`](docs/README.md) 的地图与阅读路径；这里只给入口。

| 你要做什么 | 先看 |
|---|---|
| 第一次用 / 搞懂产品取舍 | [`01-产品定义`](docs/1-产品与设计/01-产品定义.md) · [`02-功能规格`](docs/1-产品与设计/02-功能规格.md) |
| 接手开发 | [`docs/README.md`](docs/README.md) 的“接手开发”路径 → 05 → 05b → 06 → 07 → 08 → 14 → 20 |
| 修 Bug | [`17-踩坑索引`](docs/4-工程与经验/17-工程方法论与踩坑索引.md) → [`13-日志与可观测性`](docs/3-子系统/13-设置日志与可观测性.md) → 对应子系统 |
| 查逻辑 / 保存格式 / 跨屏 | [`04-消费端逻辑规格`](docs/1-产品与设计/04-消费端逻辑规格.md)（唯一逻辑依据） |
| 查性能 / 发布前 | [`15-性能预算与降级`](docs/4-工程与经验/15-性能预算与降级.md) · [`19-发布状态与已知限制`](docs/4-工程与经验/19-发布状态与已知限制.md) |

### 许可

代码以 [MIT License](LICENSE) 发布。内置 HarmonyOS Sans 字体单独授权：见 [`LICENSE-update.txt`](hdr-screenshot-standalone/src/asset/fontes/HarmonyOS%20Sans/LICENSE-update.txt)（禁止修改 / 子集化；发布包内另附 `LICENSE-HarmonyOS-Sans.txt`）。
