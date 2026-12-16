# 10 · HDR 与色彩管线

> 代码真源：`core/hdr/*`、`core/display.rs`、`core/snapshot.rs`、`core/save.rs`、`core/encode.rs`。逻辑规则（L1/L2/L3/M/F、保存格式）以 **04** 为准；本文讲实现。

## 一、数据域（一切的前提）

| 域名 | 定义 | 数值语义 |
|---|---|---|
| **捕获域** | WGC `R16G16B16A16_FLOAT`，scRGB（BT.709 原色 + D65 + 线性） | `1.0 = 80 nits`；屏幕 SDR 白点通常不是 1.0（240 nits → 3.0） |
| **显示域** | hdr_layer WinRT Composition surface，同格式 FP16 | 零色调映射直出；WinRT `CompositionSurfaceBrush`/SpriteVisual |
| **导出域** | PNG = SDR 显示参考域；JXR = 原始 FP16；TIFF = scRGB 线性 scene-referred | 见 §五 |

DWM 合成空间是 CCCS（scRGB 线性 BT.709/D65）：`应用原生域 → 矩阵+1D LUT → CCCS → 显示内核 → BT.2020/PQ`。超色域内容在 CCCS 阶段被数值剪裁，这是“HDR 截图丢色”的上游原因，不是本项目能修的。

精度：存储 f16；统计累加临时 f32；GPU 显示链 FP16。

## 二、两条处理管线与关键算子

```
               ┌─ 判定内容 FrameKind ─┐
                  Hdr            PureSdr
                   │                │
        ┌──────────┘                └──────────┐
        ▼                                        ▼
  HDR 管线（INV）                            SDR 直通
  LUT 逆变换 + 色域压缩                    RGB.max(0) * k
```

| 算子 | 公式/值 | 位置 |
|---|---|---|
| `k`（域归一） | `80 / sdr_white_nits` | 全局/`display::sdr_gain` |
| `ws`（动态白参照） | `max(1.0, 2.0/white_ref)` 再 `min(14.5/peak)` | `tonemap.rs::dynamic_white_scale` |
| INV | `y = luma × ws × gain` → `si = s_lut[f16(y).bits] × gain` → `out = RGB × si`，clamp 1.0 | `tonemap_mode_inv` |
| PureSdr | `out = clamp(RGB.max(0) × k, 0, 1)`，**不消费 ws 与任何调整** | `tonemap_mode_pure_sdr`（`let _ = adj`） |

- **INV_LUT**：145 点对数域 LUT，定义域 `(HDR scRGB, 游戏 SDR 线性亮度) = 0.01 ~ 14.5`；锚点 `0.010→0.002762`、`3.025→0.5046`(码 188)、`13.1057→1.0`(码 255)、`14.5→1.0`（钳位）。语义：Auto HDR 逆抬升中位曲线（12 场景拟合）。
- `inv_s_lut` 按 white_scale 位模式缓存 f16 全域 65536 项 s 表（构建 ~20ms/次）；EOTF/OETF LUT 存在重复实现。
- **BT.2446A / zentone 已作废**（高光发粉、饱和色免疫）；INV 经目视对比选定为默认主链路。
- `ToneMapping` 四档（设置）：自动（PureSdr 直通 / HDR INV）、明亮（+1.0 EV）、自然（G3：G4 幂肩 + Mantiuk 色度校正 + 白热化暖化 + soft clip）、自定义（EV/对比度/饱和度/暗部/高光）。
- 自定义档的 EV/暗部/高光在映射前场景线性域处理；对比度/饱和度在尾段 `cs_ab`。暗部/高光为**连续色调区间权重**（非只对近黑生效），经 guided filter 平滑；中灰仍有约 0.5 shadow 权重。

## 三、判定层

- `FrameKind { Hdr, PureSdr }`（`tonemap.rs`）——只有二值。旧三通道/Mixed/NativeHdr/AutoHdr 与 AHDR/THDR 任务 B 已彻底退役（2026-10-21）。
- 判定入口：`route::resolve_kind` →[名单查询] → `detect_frame_kind`。
- **设置层二态覆盖**：`SettingOverride { ForceHdr, ForceSdr, None }`（`route::query_settings`）——映射名单命中强制 HDR；不映射名单命中强制 SDR；未命中走识别。名单只匹配**主体应用**（区域 exes z 序首位），多应用冲突映射名单优先并 WARN；未命中返回 None。
- **判据设计原则**：“判据必须是屏参数的函数”——绝对阈值跨屏失效。
- 置信度低时默认 HDR（兜底层）。

## 四、显示决策（plan）与双管线消费

`core/display.rs` 是唯一决策源，纯函数、零 Win32：

```
plan(content_hdr, screens, intent) -> DisplayPlan
  Intent { view?, mapping?, screen_mapping[], landing?, landing_screen?, containers, final_domain }
  Screen { num, hdr, sdr_white_nits, rect_union_local }
```

- 落点屏取 `intent.landing`（光标所在屏）；无则按屏幕号/首屏。`landing_supports` 来自只包含覆盖屏的 `screens` 中的落点屏；若落点在覆盖屏之外，命令层从全体显示器解析后传入（可用性统一后由命令层补全）。
- L3：用户选 HDR 仅当落点屏支持 HDR；否则取默认（HDR 屏默认 HDR、SDR 屏只能 SDR）。跨屏屏 L3 全局单值，屏不支持则回落 SDR。
- 逐屏 M：用户逐屏 > 全局 > 默认（HDR 内容→All，SDR 内容→None）；`effective = (view==Sdr) || !s.hdr`。
- `mapped = effective && m==All`；`gain = mapped && s.hdr ? sdr_gain(white) : 1.0`；`target = mapped ? Mapped : Raw`。
- `png_mapped = any(s.mapping != None)`（PNG 是否映射只看档位，与 L3 无关）。
- `formats = plan_formats(containers, format_mapping, final_domain)`；`format_mapping` 由逐屏 M 聚合（Partial > None > All），不看 `mapping_effective`。
- 亮度能力 = 落点屏是否 HDR；**显示增益** `display_gain(sdr_preview, has_mapped, sdr_white)` 是呈现参数，不等同于 plan.gain（评估后不做）。

**SDR 屏段处理**：SDR 屏内容无需映射；跨屏时每屏块按各自 plan 结论选择 raw/mapped 与增益，分界线直接拼接、不混合（04 §5）。

## 五、取色与亮度契约

Windows HDR 模式下 SDR 白点 `W = sdr_white_nits/80`（240 nits → 3.0）；SDR 白在 raw scRGB 中不是 1.0。

```text
raw = (r,g,b); m = max(r,g,b)
颜色 = sRGB(r/m, g/m, b/m)
HDR 亮度 = m / W
渲染：颜色线性 × HDR亮度 × W = raw
```

- 颜色只保留色度；HDR 亮度承载峰值强度；SDR 白=1×，HDR 高光 >1×。
- Rec.709 Y 只作派生亮度，**不能替代 max** 做还原标量（高饱和色会截断）。
- 后端 `sample_color` 返回 `{ raw:[f32;3], mapped:[f32;3], luminance:f32, sdr_white_nits:f32 }`；前端不得自猜屏白点。
- 取色胶囊底/描边按**所在屏** SDR 白锚定（软件 UI），色块显示 raw 真亮度（不乘锚定）；胶囊在原生 FP16 surface 上，前端只叠 hex/倍数文字。纯 SDR/无原生层时回退 DOM 自绘（8bit）。（取色胶囊改造，见 11）
- 取色坐标边界以**选区原点**为准；显示帧缓存可能只是选区的一部分，只用于取映射域（取色胶囊复盘）。
- SDR 预览没有 HDR 维度，取色 brightness 固定 1。

## 六、输出格式（设置优先→最终域；`plan_formats`）

### 设置优先 → 最终域

1. 用户未勾任何 HDR 容器（JXR/TIFF）→ 恒只 PNG，**不判域**。
2. 勾了才判**最终域**：看**加标注后的最终合成图**——按所在屏 SDR 白归一后亮度超 1+ε 或色域超 sRGB（负分量）即 HDR；被不透明 SDR 标注覆盖的 HDR 像素不计；半透明按 α 混合后判。
3. 域判定底图按 M 档处理：全映射→mapped；全不映射→raw+sdr_gain；部分映射→按 partial mask；再合成标注、套选区 alpha → `over_sdr`。

| 映射档 | 输出（在已勾 HDR 容器前提下） |
|---|---|
| 全映射 | 只 PNG |
| 全不映射 | 最终域 HDR → 勾选的 HDR 容器 + 勾选的 PNG；域 SDR → 只 PNG |
| 部分映射 | HDR 容器 + PNG（按设置勾选） |

- 旧 `gate_outputs`/`save_group` 已删除；保存/复制/窗口共用同一条 `build_gated`/`prepare_gated` 链，`save.rs` 不自读 `hdr_formats` 裁剪格式。
- 域判定不引入“来源屏 L1=HDR → 域=HDR”。

### 三种格式的语义

| 格式 | 位深 | 数据域 | 标注 | 备注 |
|---|---|---|---|---|
| PNG | 8/16（默认 16） | SDR 参考域（sRGB OETF）；全不映射时可为 raw 直通 | 有 | 分享；`png_depth` 设置 |
| JXR | f16 | 原始 scRGB（WIC 64bppRGBAHalf） | **无（恒不含标注）** | Windows 原生 HDR |
| TIFF | f32/f16（默认 f32） | scRGB 线性 scene-referred IEEEFP | 有 | **不嵌 ICC**，只在 ImageDescription 写文字 |

- 为什么浮点 TIFF 不嵌 ICC：浮点 TIFF 默认语义是 scene-referred（线性），而 ICC 是 display-referred；硬嵌 display ICC 会让 PS/AE 二次转换（“TIFF 颜色严重不对”的根因，2026-10-07 定案）。
- 跨屏：任一屏块内容为 HDR 即按 HDR 出格式（2026-11-08 口径）；逐屏映射仍按屏。

## 七、设置页预览（WebGL2）

`src/webglPreview.ts`：HDR RGBA16F 纹理 + R8 shadow/highlight mask；滑杆只更新 uniform；shader 自含 `aces()` 与 `srgb()`（GLSL 无内置 srgb；缺了会编译失败并回退 CPU）。预览与后端 `encode::oetf_srgb` 对齐；样本持久化在 `preview_store.rs`。

## 八、已知取舍/未解（诚实边界）

### 8bit 物理预算冲突（根因终裁 2026-09-20）

设白锚码值 W，高光可用码数 = 255−W：UI 要白≈245 → 高光只剩 ~10 码 → 炸白；高光要 ≥25 码 → 白锚 ≤225 → UI 发暗。**单全局曲线/单标量无解**；空间分区必产生亮度环+马赛克。终裁：统一回退 INV 基线，只保证纯 HDR/纯 SDR 的 PNG 质量，UI 与视频共存的 Mixed 帧“不完美支持”。

### 其它

| 项 | 状态 |
|---|---|
| **HDR 帧的标注/UI 高亮** | 高亮移出映射链、按映射后本体色；光晕只画本体外环带 |
| **旧「INV 白点归一 BUG」** | 已修（未乘回 white_scale 会整帧压码 88；`inv_white_point_invariance` 守护） |
| **旧「全 PNG 系统性偏暗」** | 旧审计称根因未定位；当前 limitations 未列，状态未再验证（待确认，见发布状态 19） |
| PS 打开 HDR 截图高光偏紫 | Adobe 限制，非本项 |
| 半透明/混合域判定 | 保存格式判定以单测为主；半透明标注光晕已实机验证选中/保存逐值一致 |
| 双 HDR / 其它缩放组合 | 理论支持/未测（约定暂不测） |
