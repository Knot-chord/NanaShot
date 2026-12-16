import { defineConfig } from "vite";
import vue from "@vitejs/plugin-vue";

export default defineConfig({
  plugins: [vue()],
  clearScreen: false,
  // 显式预构建依赖（2026-10-13 首航优化）：vite 默认在首次请求后才异步
  // 预构建（esbuild 扫描 + 产物落盘）——若首航时尚未完成会触发页面 reload
  // （二次启动，实测 5318ms 首航链的嫌疑之一）。显式 include 使预构建提前
  // 到启动构建期完成，首航零 reload。
  optimizeDeps: {
    include: ["vue", "@tauri-apps/api/core", "@tauri-apps/api/window", "@tauri-apps/api/event"],
  },
  server: {
    port: 1420,
    strictPort: true,
    // 显式 IPv4 回环（2026-10-19）：默认 host=localhost 时 Node 优先解析 ::1——
    // ::1:1420 被代理 TUN/瞬时环境干扰时报 EACCES 起不来（实机遇过）——
    // 绕开 ::1 绑定·与 devUrl http://127.0.0.1:1420 对齐。
    // 注（2026-10-26）：tauri.conf.json 的 devUrl 此前仍是 http://localhost:1420
    // （配置漂移·未与此处对齐）——WebView2 解析 localhost 先试 ::1，被黑洞时
    // TCP 连接挂到超时（实测 dev 首航 nav 延迟 13~55s·Overlay 长时间 about:blank
    // 黑屏）才回退 IPv4。已将 devUrl 改为 127.0.0.1 直连，勿再改回 localhost。
    host: "127.0.0.1",
    // 2026-12-05：项目路径含中文，Windows 下 Vite 的 HMR watcher 偶发把路径按
    // GBK 解码成乱码 → handleHotUpdate 读文件 ENOENT → 红色错误浮层挡住应用。
    // 这是开发期 HMR 的环境问题（生产构建无 HMR），关掉浮层；前端改动以重启/
    // 刷新页面生效，不再依赖这条坏掉的 HMR 读路径。
    hmr: { overlay: false },
    // D45（2026-12-16）：watcher 默认扫整个项目根，src-tauri/target（cargo 每次构建写入数千文件）与 logs（应用持续写日志）
    // 会让 Vite 监听空转——曾致 node 占用 2.7 核 / 1GB、累计 24 CPU 小时。忽略构建/日志/证据目录，只监听前端源码。
    watch: {
      ignored: [
        "**/src-tauri/**",
        "**/target/**",
        "**/logs/**",
        "**/临时/**",
        "**/*.log",
        "**/node_modules/**",
        "**/.git/**",
      ],
    },
  },
});
