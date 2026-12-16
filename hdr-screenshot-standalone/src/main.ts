import { createApp } from "vue";
import App from "./App.vue";
import "./styles/global.css";
import "./motion/motion.css";
import { flog } from "./flog";
import { invoke } from "@tauri-apps/api/core";

// 首航时间线（2026-10-13 首航优化）：__tNav = index.html module 脚本执行前
// 内联打点（同步无阻塞）——挂载完成时落 boot 打点，与 OverlayWindow
// onMounted 打点同基准，分离归因「前端自身 boot（实证 330-600ms）vs
// WebView2 本体冷启动（__tNav 之前）」。
const tNav = (window as unknown as { __tNav?: number }).__tNav ?? performance.now();

// 全局崩溃捕获（2026-09 日志 v7 组 D Step 5）：WebView2 未捕获异常 / 未处理
// Promise 拒绝 → error 级立即发送（flog 立即路径，先捎带补发暂存）。模拟崩溃
// 时 ERROR 证词已到达日志文件（L1 验收：模拟崩溃 → ERROR 已到达）。
// 2026-10-13 首航优化追加：同步上报后端 page_crashed——JS 死页即时侦测，
// 等待中的 wait_page_ready 立即快速失败并 navigate 自愈（消除「死页 + 每次
// 唤起等满 30s+15s」的 ~45s 无响应窗口；后端只对 overlay label 生效）。
//
// 死页自愈第二层（② 错误签名对比 · 决策索引 #11）：crashSignature 归一化崩溃签名 =
// normalize(message)@basename(filename):lineno:colno——去路径前缀（origin/目录）+ 去
// message 内长数字串（≥4 位，时间戳/id），防同一错误不同实例判为不同签名。后端据此
// 做「连续 2 次同签名 → 必死」判定，跳过徒劳 navigate 重试。
function crashSignature(e: ErrorEvent): string {
  const base = (e.filename ?? "").split(/[\\/]/).pop() ?? "";
  const msg = (e.message ?? "").replace(/\d{4,}/g, "#");
  return `${msg}@${base}:${e.lineno}:${e.colno}`;
}
window.addEventListener("error", (e) => {
  flog(
    `[global-error] ${e.message} @ ${e.filename}:${e.lineno}:${e.colno}`,
    "error",
  );
  void invoke("page_crashed", { signature: crashSignature(e) }).catch(() => {});
});
window.addEventListener("unhandledrejection", (e) => {
  const r = e.reason;
  flog(
    `[global-rejection] ${
      r instanceof Error ? `${r.message} @ ${r.stack ?? ""}` : String(r)
    }`,
    "error",
  );
});

// 捆绑字体预加载已移除（2026-10-13 首航优化）：document.fonts.load 抢占首帧
// 渲染路径；预热移入 OverlayWindow onMounted 的 requestIdleCallback 空闲期
// （canvas 首测量用回退字体的风险由「字体就绪后重绘画布」兜底——warmFont）。

// 单进程多窗口：不引入前端路由，按 Tauri 窗口 label 直接分发组件（App.vue）
createApp(App).mount("#app");
// boot 打点（tNav 基准）：挂载完成即落痕——与 OverlayWindow onMounted
// 打点构成首航时间线（tNav → main.ts 挂载 → onMounted → 握手）
flog(
  `[boot] main.ts 挂载完成 +${(performance.now() - tNav).toFixed(0)}ms（自 __tNav）`,
);
