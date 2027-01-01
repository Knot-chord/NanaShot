# 已知限制（NanaShot 0.1.17，2027-01-02 更新；内部迭代 12.7.0 收口）

> 发布前必须以本文件为准；标「待验证」的项没有实机证据，不要写成已支持。
> **环境时效**：本机当前仅主屏在线（2880×1800 HDR）；副屏 TV（1920×1080 SDR）当前离线。文中 2026-12-15/16 的双屏/跨屏结论均为**历史实测（副屏当时在线）**，不是当前在线环境。
> 与 `docs/4-工程与经验/19-发布状态与已知限制.md` §二保持一致；本文件随发布包分发，是精简版。Tauri/WebView2 细节（Runtime、数据目录、参数、混合 DPI、进程模型）见 [`docs/4-工程与经验/20-Tauri与WebView2.md`](docs/4-工程与经验/20-Tauri与WebView2.md)。

## 显示

1. **呈现层**：已从 DirectComposition 迁到 WinRT `Windows.UI.Composition`
   （四层：bg sharp / bg blur / result / 边框 ShapeVisual，共用一条 380ms 时间线）。
   WinRT 迁移收尾已完成旧 DComp 残留清理、失败回退（ForHwnd 整帧路径）四路实机注入验证、
   内容/姿态计数日志与单屏验收；此后跨屏与 hover/性能/预览交互增量均完成自动/代理实机取证
   （窗口确认亮区保持、变换型边框与光晕环带、预览交互均已实机确认通过，2026-12-16）。
   变换型边框：矩形/椭圆/自由形缩放过渡改用变换-only 廉价边框（DwmFlush-only 下 120Hz 无长停顿），
   1:1 平移仍走 ShapeVisual 原路径。窗口确认时 hover 亮区保持到结果层同帧接管
   （改前 48.5ms 全暗空档→0）。无 WinRT Composition 时回退 ForHwnd 整帧路径
   （非主路径；该回退下取色胶囊不可用）。
2. **跨屏形态**：HDR 屏 + SDR 屏混合拓扑按屏块映射；**历史实测（副屏当时在线）**：2026-12-15 双屏补测（八项 +
   剩余两项；见 `docs/5-历史/19-开发史与口径台账.md`）已通过：逐屏映射、跨屏几何、PNG/JXR/TIFF 保存、部分映射、过渡动画、
   选区边框提示、唤醒落副屏（按鼠标位置）、全不映射 + 域 HDR、真 HDR 内容。此后逐屏独立 UI 管理
   （`db0b902`，含 PartialBar/InvPanel 展开面板）、窗口模式保存/部分映射统一（`61cbd6e`）与
   hover/性能/预览交互的历史双屏（副屏当时在线）/单屏取证均完成（Vite watcher 忽略规则为开发环境项）；窗口亮区保持、
   变换型边框与光晕环带、预览交互已由用户实机确认通过（2026-12-16）。剩余未测：非标注意义的独立 HDR 视频/游戏夹具；双 HDR
   （理论支持、用户确认暂不测试）/ 其它缩放组合未测（本机环境）。
2.1 **框选性能**：小/中选区已无 >16.7ms 帧；大选区（如 2800×1500）椭圆/自由后
   仍有 **16–18ms p95** 残余（整 bbox 三张纹理上传，自由形弧长 R32 纹理 16.9MB）。
2.2 **自由形极端复杂度（仅记录、不适配）**：自由形点数/图形复杂度离谱时虚线会抽搐（闪烁/抖动）
   并变卡；一般图形正常。用户 2026-12-15 裁定：极端场景不适配，仅记录。
2.3 **跨屏 UI（已修，`db0b902`）**：逐屏独立 UI 管理——ScreenUi 帧（屏逻辑空间 +
   该屏 scale）作为唯一缩放/锚定来源，经坐标桥映射到单 WebView 的 CSS；NoticeHost/RegionBar/
   InvPanel 及 TopBar/Toolbar/StylePanel/PartialBar 等同族 UI 全部迁移。**历史双屏实机通过（副屏当时在线；当前副屏离线）**：
   TV 上提示条/区域条/展开面板逻辑尺寸与主屏一致、锚在 TV 落点屏内（`docs/2-架构/07-前端模块地图.md`）。
2.4 **hover/性能/预览交互现状**：窗口模式 hover 全后端（遮挡可见区域/原生框与标题；修正
   WS_POPUP 应用窗算遮挡）、DWM 圆角与 hover 过渡、统一动效 Apple 曲线、
   hover 切换曲线/亮暗过渡/定拍、三模式共享性能、提示条材质统一、
   矩形/椭圆/自由形缩放过渡变换型边框与窗口确认亮区保持均已落地。
   选中/悬停光晕只画本体之外的一圈环带（外扩光晕−本体），本体不再被光晕叠涂压暗/发灰，
   半透明标注选中/悬停与未选中逐值一致，HDR/SDR/TV 预览与保存一致；橡皮擦纯滚轮调大小
   8~96 步进 4（空白区兜底、触控板双指不双计）；预览中键拖拽平移 + 触控板捏合缩放
   灵敏度 ×5（鼠标滚轮不变）；中键平移闪动/跳位根治（panBy 单一增量写口、新 zoom
   钳制、指针所有权、后端 ResultMove 单调 seq 丢弃乱序）。上述修复已由用户实机
   确认通过（2026-12-16；平移跳位修复后确认）；固定成本与测量口径见 2.6/2.7。
2.5 **WebView2 多屏 DPI 平台限制**：本应用 overlay 是横跨多屏的单个 WebView2 窗口，
   一个控制器只有单一 `RasterizationScale`（本机 DPR=2），窗口 DPI 取主屏（PMv2）；
   多屏混合 DPI 下 WebView2 的屏幕信息/边界存在已知问题
   （[WebView2Feedback #5253](https://github.com/MicrosoftEdge/WebView2Feedback/issues/5253) open，
   [#4826](https://github.com/MicrosoftEdge/WebView2Feedback/issues/4826) closed；
   官方 [ICoreWebView2Controller3](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2controller3) /
   [高 DPI 开发](https://learn.microsoft.com/en-us/windows/win32/hidpi/high-dpi-desktop-application-development-on-windows)）。
   当前 TopBar/Toolbar/StylePanel/NoticeHost/RegionBar/InvPanel 等全部 UI 已在单 WebView 内
   通过 ScreenUi 帧逐屏缩放/锚定（逐屏 UI，`db0b902`；`docs/2-架构/07-前端模块地图.md`）；
   平台限制本身仍在（单控制器单一 `RasterizationScale`，不新增 WebView 实例）。
2.6 **唤醒固定成本（仅记录，未做）**：每次唤醒 `hdr_layer` 重建时 `D3D11CreateDevice`
   30–39ms、WinRT/交换链后首个资源创建 ~36–63ms；未做跨会话共享设备/窗口（避免设备/窗口
   生命周期大改）。共享路径优化与确认前奏精简已把唤醒热键→overlay 显示从 362–380ms 降到 171–244ms、
   全屏确认前奏 100→77ms、屏上“全亮反馈→开始缩”空档 ~95→42ms（`docs/4-工程与经验/15-性能预算与降级.md` §二）。
2.7 **动画期测量口径**：GDI BitBlt 屏幕采样自身会压 DWM 合成帧率（同一 exe 并发采样时
   `DwmFlush` p50 由 ~8.3ms 变为 ~16.5–17.3ms，去掉采样恢复 120Hz）；动画期 DWM 合成节拍/停顿
   应以 DwmFlush-only（或 ETW/WGC 等不干扰方式）取证。确认前奏阶段记录的“动画更新 ~16.5ms/60Hz”与
   WinRT 时间线动画阶段的 9–17.5ms 间隔含此测量干扰，不是 app Present 节拍问题（`docs/4-工程与经验/15-性能预算与降级.md` §四）。
3. **显示环境时序（DisplayEnv）**：显示器 HDR/SDR 白点在应用挂后台时被系统改动，
   目前靠既有轮询与命令刷新兜底，没有统一的「环境就绪再刷新 UI」机制。
   该目标已记录（`docs/4-工程与经验/19-发布状态与已知限制.md` §二·8），**未实施**。
4. 单屏/双屏拖动跟手已由用户确认（双屏为历史实测，副屏当时在线）；旧文档里的「双屏 33–60 次/秒」是 clip 重构前
   逐帧 `Present` 的口径，已作废，**没有**重构后的量化数字。

## 取色

5. 取色浮层的 HDR 色块只在原生 HDR 层可用；纯 SDR 环境回退为 DOM 自绘（8-bit，无 HDR 维度）。
6. 色块显示的是采样点 raw scRGB 值；若该点落在 SDR 屏区域，显示按该屏 SDR 白解释，
   与 HDR 屏上的观感不可直接跨屏比较。

## 保存 / 复制

7. 标注由后端渲染（D2D 离屏靶 → compose 合成），前端只下发元素字节；
   旧的 `NLS_HDR_ANNO` 门控与 Canvas 2D 路径均已退役。
8. 「保存与复制一致」已实证：`hdr-screenshot-standalone/scripts/r3-save-copy.ps1 -Save <文件>`
   比对剪贴板 **CF_PNG 字节**与保存 PNG —— 实测**逐字节相同**（6,835,697 字节，2026-12-06）。
   DIBV5 兜底由同一已处理图像的 8bit 直出派生，不再经 WIC 16→8 降位。
8.1 **保存格式跟随映射档**：设置未勾任何 HDR 容器（JXR/TIFF）时恒只 PNG；
    全映射只 PNG；全不映射仅当按 M 档处理并合成标注后的最终图超出 SDR 域才出勾选的
    HDR 容器（+勾选 PNG），否则只 PNG；部分映射出勾选的 HDR 容器（+勾选 PNG）。
    域判定不引入「来源屏 HDR → HDR 域」，只看最终图像像素（亮度/色域）。
8.2 保存格式已在单屏 2880×1800 HDR 开（SDR 白 240 nits）验证；2026-12-15 跨屏保存/部分映射
    已回归（跨屏 PNG/JXR/TIFF、全不映射 + 域 HDR、真 HDR 内容、
    不透明 HDR 标注）。**半透明标注**的选中/悬停显示与保存已由光晕环带修复实机验证（HDR/SDR/TV 预览
    与保存逐值一致）；半透明覆盖/混合的域判定仍以单测为主。
8.3 **窗口模式保存/复制（`61cbd6e`）**：窗口模式也统一走 `build_gated`/`prepare_gated`
    （全不映射 raw PNG、全映射 mapped PNG、JXR/TIFF 永不映射），窗口模式部分映射禁用；
    实机通过（见 `docs/1-产品与设计/02-功能规格.md`）。

## 工程

9. **发布/CI、安装包与未签名**：0.1.17 **已发布 GitHub Release `v0.1.17`（仓库 `Knot-chord/NanaShot`，2027-01-02）**；根 `.github/workflows/ci.yml` 覆盖 vue-tsc + vite build +
   clippy + cargo test（GPU smoke 26 条不进 CI，需真 GPU/会话）；`release.yml` 在 `v*`
   标签/手动触发时构建 NSIS 安装包与便携 zip 并创建 draft Release。本地发布由
   `hdr-screenshot-standalone/scripts/release-build.ps1` 输出到 `发布产物\`：
   - `NanaShot-Setup-0.1.17-x64.exe`（顶层）：单 exe NSIS 安装包（`bundle.active=true`、
     `externalBin` sidecar），currentUser 安装到 `%LOCALAPPDATA%\NanaShot`，含 `NanaShot.exe`、
     `hkswallow.exe` 与 `uninstall.exe`，安装界面简体中文/英文；WebView2 Runtime 用安装器默认的按需引导安装（未设最低版本）。0.1.17 安装包已实测 silent 安装、启动与单实例（2027-01-02；0.1.0 与旧名 12.7.0 构建亦有历史实测）；旧名清理后已按 `identifier=com.nanashot.screenshot`、`publisher=NanaShot` 重建并复验（旧设置本地迁移、旧目录保留）；未做完整界面点击验收。
   - `编译产物\`（平铺，无版本子目录，每次覆盖）：两 exe + LICENSE + 字体许可 + README/CHANGELOG/limitations + SHA256SUMS +
     manifest + `NanaShot-0.1.17-windows-x64-portable.zip`（zip 只含两 exe + LICENSE +
     字体许可 + SHA256SUMS，不含 docs/清单）。

   版本号三处一致性由 `check-version.ps1` 校验。**未接入代码签名（Authenticode）**：从 GitHub 下载
   安装包或 zip 后首次运行可能触发 Windows SmartScreen「未知发布者」→「更多信息」→「仍要运行」；
   可用 `SHA256SUMS.txt` 校验，若下载文件带隔离标记可先 `Unblock-File`（或属性→解除锁定）。
   这不是 bug；未来接入 OV/EV 证书或 Azure Trusted Signing 可消除提示。
10. 构建偶发 MSVC 链接错误 `LNK2019/LNK2001 anon.*`（Rust 增量链接抖动），
    `cargo clean -p <Cargo 包名>`（当前 Cargo 包名 `nanashot`）后重建即可。
11. **许可**：根 `LICENSE` 为 MIT；内置 HarmonyOS Sans 字体许可见
    `LICENSE-update.txt`（禁止修改/子集化）。

12. **标注显示的兜底差异**：正常路径下标注由 compose 合成、随结果层一起显示；
    若 compose 管线构建失败而回落旧 v1 标注靶，则「马赛克量化」在该回退路径下不生效
    （其余标注正常）。正常路径不受影响。
13. **开发期 Vite watcher（`8690bfa`）**：`vite.config.ts` 已加 `server.watch.ignored`；
    dev server 用完即关/按需启动，不要长期挂机空转；与应用独立 exe 互斥。
14. **选区编辑态的独立亮框与原生尺寸标签（0.1.17）**：Awake 纯选区编辑态（矩形/椭圆/自由形）
    统一由“主窗口全压暗静态 Present 一次 + 独立小亮框窗口（自有 WinRT DesktopWindowTarget，
    SurfaceBrush Stretch=None 1:1 采样冻结帧）”承担：拖动/缩放只移动或缩放该小窗口，选区
    变化零 D3D 重绘、零 Present，DWM 只在落点屏重合成小窗口新旧位置。矩形用四条原生渐变
    虚线边；椭圆/自由形用 `CompositionGeometricClip` 裁剪冻结帧（椭圆几何 / 自由形多边形
    路径）+ `ShapeVisual` 沿几何边界描虚线（外扩 th/2，线宽 3 → 悬停边/角命中 4；只亮边/角，
    Inside/Outside 不亮）。**尺寸标签（`W × H px`）在同一个亮框小窗口内原生绘制**（BGRA8
    sRGB composition surface + D2D1/DirectWrite 胶囊，三种形状共用；拖拽/缩放中随选区实时
    更新，仅文本或所在屏缩放变化才重画）；原生亮框可用时前端不渲染 DOM 尺寸标签
    （`hdr-layer-ready` 的 `reveal` 字段驱动），仅 WinRT/亮框创建失败的回退路径保留 DOM 标签。
    **自由形按既有产品语义“可创建、内部拖动平移可调整、无边框缩放”（`edge_hint::supports_hint`
    仅矩形/椭圆），不参与 S3 命中轮询；矩形/椭圆保持边/角悬停与缩放**。观感差异：椭圆/自由形
    整条轮廓高亮（旧 PSMain 只提亮命中带局部），虚线按路径描边（非 PSMain 距离场），未做
    逐像素对拍。本机用 FFmpeg `ddagrab`（DXGI Desktop Duplication，raw rgbaf16，需
    `NLS_NO_SELF_EXCLUDE=1`）实拍核对了形状内亮/形状外压暗、轮廓与标签，并用
    `scripts/verify-selection-edit.ps1 -Shape rect|ellipse|free` 做真实鼠标交互验收（亮框窗口
    随拖动/缩放、原生标签读数、提示 zone、无 ERROR）。窗口 hover/标注期/过渡（成品图淡入、
    放置动画等）仍走 CSDim+PSMain。
