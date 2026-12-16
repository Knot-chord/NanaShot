#!/usr/bin/env node
/**
 * dev 启动器（2026-11-30）：tauri dev 的 beforeDevCommand 入口。
 *
 * 根因：tauri dev 在应用被重建/异常退出时不一定回收 beforeDevCommand 的 vite
 * 子进程；遗留的 vite 占着 1420，下一次 `pnpm dev` 直接失败（实测反复出现）。
 * 手动 kill 是事后补救，这里把「端口自清理」做成 dev 启动器的一部分：
 *   - 1420 空闲 → 直接起 vite；
 *   - 被 **vite** 占用 → 清掉遗留进程再起（只认 vite，不误杀别的服务）；
 *   - 被其他进程占用 → 如实报错退出（不猜、不杀）。
 */
import net from "node:net";
import path from "node:path";
import { spawn, execFileSync } from "node:child_process";

const PORT = 1420;
const ROOT = process.cwd();
const VITE_BIN = path.join(ROOT, "node_modules", "vite", "bin", "vite.js");

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function portOpen() {
  return new Promise((resolve) => {
    const sock = net.connect({ host: "127.0.0.1", port: PORT });
    const done = (v) => {
      sock.destroy();
      resolve(v);
    };
    sock.once("connect", () => done(true));
    sock.once("error", () => done(false));
    setTimeout(() => done(false), 500);
  });
}

function ps(script) {
  return execFileSync(
    "powershell",
    ["-NoProfile", "-NonInteractive", "-Command", script],
    { encoding: "utf8", windowsHide: true }
  ).trim();
}

function listenerPids() {
  const out = ps(
    `Get-NetTCPConnection -LocalPort ${PORT} -State Listen -ErrorAction SilentlyContinue | ` +
      `Select-Object -ExpandProperty OwningProcess | Sort-Object -Unique`
  );
  return out
    .split(/\s+/)
    .filter(Boolean)
    .map(Number)
    .filter((n) => n > 0);
}

function commandLine(pid) {
  try {
    return ps(
      `(Get-CimInstance Win32_Process -Filter "ProcessId=${pid}" -ErrorAction SilentlyContinue).CommandLine`
    );
  } catch {
    return "";
  }
}

async function freePort() {
  if (!(await portOpen())) return true;
  const pids = listenerPids();
  if (pids.length === 0) {
    console.error(`[dev] 端口 ${PORT} 被占用，但查不到监听进程`);
    return false;
  }
  const stale = [];
  for (const pid of pids) {
    const cmd = commandLine(pid);
    if (!/vite/i.test(cmd)) {
      console.error(`[dev] 端口 ${PORT} 被非 vite 进程占用（PID ${pid}）：${cmd}`);
      return false;
    }
    stale.push(pid);
  }
  for (const pid of stale) {
    console.log(`[dev] 清理遗留 vite（PID ${pid}，端口 ${PORT}）`);
    try {
      execFileSync("taskkill", ["/PID", String(pid), "/F"], {
        stdio: "ignore",
        windowsHide: true,
      });
    } catch {
      /* 已退出 */
    }
  }
  for (let i = 0; i < 30; i++) {
    if (!(await portOpen())) return true;
    await sleep(100);
  }
  console.error(`[dev] 清理后端口 ${PORT} 仍未释放`);
  return false;
}

const ok = await freePort();
if (!ok) process.exit(1);

const child = spawn(process.execPath, [VITE_BIN], { stdio: "inherit" });
child.on("exit", (code) => process.exit(code ?? 0));
