# 02 · HDR 与色彩管线

> 改色彩相关代码前必读。所有数值口径都在这篇里定，别在别处另立一套。

## 一、唯一数据域：scRGB 线性 FP16

| 量 | 定义 |
|---|---|
| 存储 | `R16G16B16A16_FLOAT`（FP16），线性 |
| 标定 | **`1.0 = 80 nits`**（DWM 的 scRGB 约定） |
| 负值 | 允许（广色域） |
| OETF | **只在编码边界做一次**（PNG）；TIFF 原样线性；JXR 走 HDR 头 |

纪律：链路上任何一次「顺手转 8bit」都会永久丢高光。所以快照、映射、合成、局部映射全程 FP16。

## 二、三种内容，三条路

```text
原始帧 ──判定──┬─ PureSdr  直通（屏 HDR 关 / 选区在 SDR 屏）
               ├─ INV      白点归一化反解（Windows Auto HDR 抬升过的 SDR）
               └─ G3       幂函数肩部 + Oklab 保饱和（真 HDR 内容）
```

### INV 为什么必须乘回 `white_scale`

Windows 把 SDR 内容抬到 HDR 时用的是「SDR 白点 / 80 nits」。反解时如果只除以白点却不乘回 `white_scale`，整帧会统一偏暗（历史上表现为「整帧偏暗到码 88」）。
单测 `inv_white_point_invariance` 守着这条不变量。

### 取色契约（HDR 亮度 ≠ 色度）

`sample_color` 返回：

```ts
{ raw: [r,g,b], mapped: [r,g,b], luminance: number, sdr_white_nits: number }
```

- `raw`：线性 scRGB（`1.0 = 80 nits`）
- `mapped`：显示链映射后的 sRGB
- `luminance`：raw 的 Rec.709 Y
- `sdr_white_nits`：该像素所属屏的 Windows SDR 白点

还原公式（**不要拿 `luminance` 当还原标量**，高饱和色会截断）：

```text
color       = sRGB(raw / max(raw))
HDR 亮度    = max(raw) / (sdr_white_nits / 80)
渲染时       = color × brightness × (sdr_white / 80) = raw
```

按峰值通道分解色度与亮度的原因：暗像素如果按 Y 归一会被二次压暗，画出来和屏幕上不是一回事。

## 三、色调映射（G3 自然档 / 自定义）

管线顺序是**线性域 → 曲线 → 输出域**，不要在显示域里调对比度：

| 步骤 | 在哪做 | 说明 |
|---|---|---|
| 曝光 / 对比度 | scRGB 线性域 | 先线性缩放，曲线负责压肩 |
| 肩部曲线 | 幂函数 `mode_g4_knee` | 保高光层次，不硬裁 |
| 饱和度 | Oklab | 保亮度只改色度，避免过饱和发紫 |
| 软裁剪 | `soft_clip_srgb` | 超界值柔性回收，避免一块死白 |

暗部/高光滑杆用的是**连续色调区间权重 + guided filter**：早期版本以中灰为硬边界、只认近黑像素，导致「暗部滑杆没效果」。

设置页的 WebGL 预览是**示意**（ACES 拟合），与实际保存用的曲线**不完全一致**；要对比请用保存结果，不要拿预览当标准。

## 四、导出语义

| 格式 | 色彩域 | 是否嵌 ICC | 给谁 |
|---|---|---|---|
| PNG 16bit | 已映射的 sRGB | 是（sRGB） | 分享（任何设备都正确） |
| PNG 8bit | 同上，量化到 8bit | 是 | 体积敏感场景 |
| JXR | HDR（PQ/头信息） | — | Windows 照片回看 |
| TIFF | 线性 scRGB f16/f32 | **不嵌 ICC**（浮点 TIFF 默认 scRGB 是行业共识） | PS/AE 继续调 |

**TIFF 嵌 display ICC 会让 PS 里严重偏色**——这是实测踩过的坑，别再「顺手补一个 ICC」。

## 五、8bit 预算冲突（唯一承认的未解缺陷）

同屏共存场景：HDR 游戏画面（0.01–10× SDR 白）+ 界面文字（0–1×）。

| 选择 | 后果 |
|---|---|
| 迁就高光 | 界面发灰 |
| 迁就界面 | 高光被压平 |
| 空间分区硬修 | 亮度环 / 马赛克 |

本项目的取舍：**统一回退到基线**，并在 README 局限里写明，不假装解决。

## 六、多屏与白点

- 逐屏取 `DXGI_OUTPUT_DESC1` → HDR 能力、`SDRWhiteLevel`、DPI、矩形；
- 并集坐标系（原点可为负）是所有选区/捕获/显示的公共坐标；
- 后台 1.5s 轮询 + HDR 滞回；**会话入口强制即时重采样**（`refresh_topology_now()` + `HYST_RESET`）：
  切 HDR、改 SDR 内容亮度、改缩放/布局后，下次唤起即生效，不需要重启软件；
- `k = 80 / sdr_white_nits` 没有 `<= 0` 防御：白点为 0 时 `k=inf → NaN` 会穿过 `clamp` 输出全黑（已知，遇到时先查白点读数）。

## 七、改色彩代码前的检查清单

1. 改的是**线性域**还是**显示域**？先回答再动手。
2. OETF 是否只调用了一次？重复编码 = 二次压暗。
3. INV 分支有没有乘回 `white_scale`？跑 `inv_white_point_invariance`。
4. 改完导出是否三种格式都试过（PNG 用看图软件看、JXR 用 Windows 照片看、TIFF 用 PS 看）？
5. 同一张图「复制」与「保存」是否一致？（**2026-12-04 起两者都走后端 `compose_export`**，标注画法同一实现；差异只剩 8bit 与 16bit 底图精度，不应再有可见色差）

