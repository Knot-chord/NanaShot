# 16 · Windows 平台经验

> 每条都是实机碰过并定案的硬约束（含保存格式、WinRT 呈现、hover/性能与预览交互的新增约束）。代码变更前若打算绕开这些约束，先在 17 查历史。

## 一、DWM 与色彩

1. **CCCS/scRGB**：DWM 合成空间是 scRGB 线性（BT.709 原色+D65），`1.0 = 80 nits`。应用原生域 → 矩阵+1D LUT → CCCS → 显示内核 → BT.2020/PQ；超色域在 CCCS 被数值剪裁。
2. **`1.0` 语义**：HDR 屏上 `1.0 = sdr_white` nits（常 80–240），SDR 屏上就是白。必须 `k=80/sdr_white_nits` 归一，不能假定 1.0 等于白。
3. **WGC 必须 `R16G16B16A16_FLOAT`**；B8G8R8A8 会直接丢 >1.0 高光。
4. **Chromium/WebView2**：所有窗口 `--force-color-profile=srgb`，否则 HDR 屏上 SDR UI 偏色；**overlay 与 settings 的 `additionalBrowserArgs` 必须（语义上）一致**，不一致的建环境失败会被静默吞掉（需 `log` 桥接）。逐项 flags、wry 默认 `--disable-features` 被覆盖的差异与改动注意见 [20-Tauri与WebView2](20-Tauri与WebView2.md) §4.6。
5. **浮点 TIFF 不嵌 display ICC**（scene-referred vs display-referred，否则 PS/AE 二次转换）；只在 ImageDescription 写说明。
6. **HDR 参数读取**：峰值 `DXGI_OUTPUT_DESC1.MaxLuminance`；SDR 白点 `DISPLAYCONFIG_SDR_WHITE_LEVEL`；**会话级快照/唤醒强制刷新**，不要同一会话内反复查询（DXGI 瞬时失败会造成判定抖动；监控显示器用 MonitorKey+HMONITOR）。
7. **8bit 输出预算冲突**：白锚 W → 高光可用 255−W 码；UI 白≈245 就只剩 ~10 码。物理约束，不是算法问题（10 §八）。
8. **DWM 圆角**：顶层窗口默认 8 逻辑 px；最大化/贴靠/全屏不圆角；`DWMWA_WINDOW_CORNER_PREFERENCE`=0/1/2/3；**逐像素 alpha 分层窗口/窗口区域即使调 API 也无法采用 DWM 圆角** → 原生层自画圆角（WinRT ShapeVisual/SDF）；圆角外角不得亮（可见 mask ∩ 圆角）。

## 二、捕获

9. **全屏置顶透明层触发 Chromium 遮挡检测**：被覆盖应用停止绘制，`PrintWindow` 拿到亮度 138.5→1.8 的假空白 → 必须自持快照。
10. **WGC 24H2+**：程序化捕获无授权时帧全黑；先捕后补/黑帧显式变体；首次授权/黑帧重试可能至秒级。
11. **`CreateForWindow` vs 屏捕**：前者抓窗口自身纹理（被遮挡也能截，窗口模式用）；后者抓合成结果（所见即所得，区域/全屏用）。选错就“截错窗口”或“该看到遮罩却截到原内容”。
12. **MPO 硬件视频平面不参与 WGC 合成**：微信/浏览器视频区黑，官方架构限制，不是 bug。
13. **`finalize` 只拦整帧黑**，局部黑未检测（历史滚动的就绪门已剔除，但局部黑对单帧仍是改进点）。
14. **静止屏 DWM 不推新帧**：WGC 首帧等待 150ms + latest 兜底；**不要**再用 1s 等首帧（早期唤醒超时→降级 DXGI 的根因）。
15. **WGC 光标策略必须与设置一致**（`set_cursor_policy`），否则 `capture_fast` 发现策略不同丢弃 latest→静止屏超时→降级。
16. **预热不是常驻拉流**：空闲常驻会持续驱动 DWM（24–29% GPU）；降频控制器（租约+间歇刷新）是正确形态（采集预热降频）。

## 三、窗口、输入与 hover

17. **`setup` 阶段 `hwnd()` 未就绪**：依赖 hwnd 的初始化移到前端触发的命令/建窗返回后（第 14 批）。
18. **`WS_EX_NOACTIVATE` 吃注入点击但滚轮能到**；overlay 不做 NOACTIVATE（可激活窗口直接收 Esc/Shift/右键）。
19. **全局鼠标/键盘低级钩子不要用于会话输入**：`WH_MOUSE_LL` 导致右键失灵/卡死；改键吞键下沉 `hkswallow.exe` 子进程（主进程 LL 回调恒 0）。
20. **LL 钩抑制不更新 `GetAsyncKeyState`**：钩内自跟踪 `HELD_MODS`。
21. **窗口遮挡判据**：`WS_POPUP` 不等于透明（Qt/微信式主窗即典型）；**不确定=透明**；`WS_EX_LAYERED` 需 alpha 255 且无 colorkey；`DWMWA_CLOAKED`、复杂区域/工具窗/透明扩展样式过滤；最大化遮挡窗钳工作区；DWM extended frame bounds 统一。
22. **悬停采样节拍**：`recv_timeout(8ms)` 会被 Windows 默认 15.6ms 定时器分辨率放大；hover/hint 活跃期用 `timeBeginPeriod(1)`（RAII 配对恢复）。
23. **动画节拍**：WinRT 动画不逐帧 Present 时，用 `DwmFlush()` 对齐合成器（失败退避 1ms）；不要靠 `GetFrameLatencyWaitableObject` 在动画期节流（实测等待立即返回）。
24. **ShapeVisual 几何/尺寸动画会触发 DWM 停顿**：全屏缩放过渡中段 60–90ms 停顿由边框 ShapeVisual Size 变化触发；改用变换-only 变换型边框。
25. **动画中不要清 hover 亮区**：窗口确认时立即清 hole → 48.5ms 全暗空档；suspend + hold 到结果层同帧接管。
26. **GDI 截图看不到/会干扰自家层**：本程序自排除（WDA），透明 overlay/图层不被 GDI 截屏；外部采样会压 DWM 节拍。

## 四、D3D11 / WinRT Composition

27. **常量缓冲 = 上传 + 绑定双动作**：只 `UpdateSubresource` 不 `*SetConstantBuffers` 会读到全零。
28. **WinRT target 与 ForHwnd 不能同 HWND 混建**：WinRT target 建立前对同 HWND 建/丢 ForHwnd 交换链，会让 WinRT 内容不可见且无报错；WinRT 失败回退时先释放对象再走 ForHwnd。
29. **交换链 AlphaMode 硬矩阵**：ForHwnd+FP16 只接受 `IGNORE`（STRAIGHT 抛 `0x887A0001`；PREMULTIPLIED 仅 ForComposition）；WinRT 用 `ForComposition + PREMULTIPLIED`，逐像素 alpha 由 DWM 合成。
30. **flip model**：写“当前”后台缓冲（`GetBuffer` 需当前索引）；`FLIP_DISCARD` + 局部画依赖未声明区无效 → 整层消失/闪；脏区外必须有效旧内容（早期失败教训）。
31. **“占用不高却卡”=等待语义**：`recv_timeout` 切碎帧率 / Present 连发被 DWM 反压；改 `Present(1)` + waitable + DwmFlush 定拍。
32. **帧延迟对象要在渲染前等**（顺序不可反；waitable + `SetMaximumFrameLatency(1)`）。
33. **`CreateTextFormat` 的 `localeName` 必须空串**，传 NULL → `E_INVALIDARG`。
34. **WIC `CreateStream` 必须 `InitializeFromMemory`**；否则 `WINCODEC_NOTINITIALIZED 0x88982F0C`（错误码指错方向）。
35. **设备丢失无跨会话恢复**：Write 恢复代码前先能复现（`Win+Ctrl+Shift+B` 重启显卡驱动是首选手测；真机休眠/驱动升级更真实）。当前只做同会话 ForHwnd 回退 + 四路失败注入，不做设备重建（已知限制）。
36. **D3D11CreateDevice/首资源创建固定成本**：30–39ms + 36–63ms/次唤醒（WinRT/交换链后的驱动同步感）；跨会话共享设备/窗口不做（设计裁定）。
37. **着色器运行时编译很贵**：着色器缓存前建链时编译 8+2 个 HLSL ~200ms；必须进程级 DXBC 缓存 + 启动后台预热。

## 五、DPI 与多屏

38. **PMv2**：窗口 DPI 取主屏（跨屏窗口仍只有一个 DPI）；本应用 overlay 是横跨多屏的单个 WebView2 窗口，一个控制器只有单一 `RasterizationScale`（本机主屏 DPR=2；双屏为历史实测环境，副屏当前离线）；多屏混合 DPI 的屏幕边界存在平台问题（WebView2Feedback #5253 open / #4826 closed）。当前钉死方式（`ICoreWebView2Controller3::SetRasterizationScale`，取最大屏 scale）与失败静默的代价见 [20-Tauri与WebView2](20-Tauri与WebView2.md) §4.5。
39. **等价方案（逐屏 UI）**：每屏自己的逻辑空间 + ScreenUi 帧 + 唯一坐标桥；UI 组件用 `anchorScreenUi/screenUiAt`，不再 `uiScaleAt` 打补丁；帧随 monitors/dpiSnap/窗口 scale 响应式重建，不跨 DPI 缓存。
40. **落点屏**：光标所在屏（不是焦点/内容来源屏）；**全屏/唤醒/亮度/支持集都看落点屏**（落点屏与默认视图口径）。
41. **拓扑刷新**：每次唤醒强制即时枚举 + `WM_DISPLAYCHANGE` 即时刷新；WGC 缓存键必须含 `HMONITOR`（热插拔无需重启）。

## 六、材质与 UI

42. **`backdrop-filter` 是 WebView2 每帧重采样**：全站删除，`.nahida-surface` 四层静态假玻璃；功能性虚化下沉 GPU。
43. **WebView 在原生层之上**：任何 DOM 装饰（box-shadow/遮罩/半透明底/滤镜）都会压暗下面的原生元素（取色胶囊“半暗”主因）。
44. **同一个常量颜色 surface 不会自己分两段**：看到一半亮一半暗先问“谁盖着它”。
45. **UI 亮度与内容亮度分开锚定**：UI（含原生边框/标题/胶囊底）按所在屏 SDR 白；内容/采样色块保持 raw。
46. **动效只动 opacity/translate/scale**（不写 transform），保留 DPI 内联缩放；曲线统一 Apple 三条。

## 七、PowerShell / 开发环境坑

| # | 坑 | 规避 |
|---|---|---|
| 47 | `Select-Object -First N` 杀死上游原生命令（管道截断） | 完整写完再取 |
| 48 | 大小写不敏感变量碰撞 → 循环静默腰斩 | 唯一命名 |
| 49 | 无 BOM UTF-8 脚本按 ANSI 解析 | 含非 ASCII `.ps1` 存 **UTF-8 BOM** |
| 50 | `@(@(...))` 把内层数组拍平成标量 | 显式 `,[array]` |
| 51 | 内联 `-Command` 的 `$` 被剥离 | 复杂提权逻辑独立脚本 |
| 52 | 提权进程的非提权侧盲区（查不到/杀不掉） | 日志锁探测 + 状态文件锚点 |
| 53 | 发射后不管的启动必须配状态文件 | 否则“改了没生效”无法归因 |
| 54 | Vite watcher 默认监听整个项目含 `src-tauri/target` | `server.watch.ignored`；dev server 用完即关 |
| 55 | 多显示器测量：GDI 采样干扰 DWM | DwmFlush-only / ETW/WGC；不要并发 GDI 采样 |

## 八、一页速查：黑屏排查顺序

```
1. 显示层能用吗？      → NLS_HDR_SELFTEST=1
2. 参数到 GPU 了吗？   → NLS_HDR_DIAG=1（查 cbuffer 绑定；上传≠绑定）
3. 帧本身黑吗？        → 同源快照同区域亮度对照 / WGC 黑帧日志
4. 是 MPO 视频平面吗？ → DDA 对照；接受限制
5. 是设备丢失/WinRT 失败吗？ → WARN 回退日志；GetDeviceRemovedReason（当前无恢复）
6. 是页面/工具栏没到吗？ → 车道 A 应已有画面；查 [page]/[ready] 日志
```
