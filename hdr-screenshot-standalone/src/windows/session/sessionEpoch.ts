// 会话代际（2026-12-09 第 4 步收编）——**取代旧的 `hdrEpoch` 与 `placeAnimGen` 两套号**。
//
// 语义只有一个：**本次会话里"谁是当前有效的在途工作"**。任何异步链（确认链、HDR 放置
// 动画、后端显示命令）在启动时领一个号，之后每个检查点/末帧凭号自检——号不匹配即退场。
// 递增时机也只有两处（都通过会话域）：
//   1. `beginCapture()`：开启新确认链（旧的立刻失效）；
//   2. `revokeClaims()`：外部接管（取消 / 切模式 / 切形状 / 收口 / 会话边界）。
//
// 为什么模块级：后端命令参数（`gen`）与前端 rAF 链要读同一个号，而这两处分属不同
// composable（`useHdrGeomSync` / `useSessionFlow`）。overlay 是单窗口单会话，模块级
// 全局即"会话级"，不需要为了形式把它塞进 props 再逐层传。
//
// **刻意不合并 `displayGen`**：那个号跟的是"成品图显示源"（decode / Blob URL 竞态），
// 一次会话里会因重映射/重渲染多次提交而多次递增，与会话代际语义不同（见 useResultView）。
let epoch = 1;

/** 当前会话代际（同步读取，供后端命令参数与前端链自检使用）。 */
export function sessionEpoch(): number {
  return epoch;
}

/** 递增会话代际：作废所有在途链与在途显示命令，返回新号。 */
export function bumpSessionEpoch(): number {
  return ++epoch;
}
