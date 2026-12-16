//! 无阻塞日志（2026-08-31 性能架构重构）+ 文件化（2026-09-02 可观测性）
//! + 结构化增强（2026-09-19 可归因性优化）。
//!
//! 动机：低级钩子回调运行在**系统输入关键路径**（RIT），stdout 写
//! （`println!` + `flush`）在管道重定向（dev 模式 / 重定向启动）满时
//! `WriteFile` 阻塞——阻塞即冻结全桌面输入（用户反馈：影响 Windows 操作、
//! 被迫重启）。主线程路径（热键回调 / subclass 消息处理 / dismiss 命令）
//! 同样不能有 stdout 阻塞点（消息循环卡住 → 收口消息滞留）。
//!
//! 方案：有界 mpsc 队列 + 后台写出线程。调用方 `try_send` 入队即返回
//! （微秒级，非阻塞——队列满直接丢弃，日志降级不影响功能）；写出线程
//! 逐行落盘与 stdout。
//!
//! ## 2026-09-19 结构化增强（更好反映问题，全部自持零新依赖）
//! 1. **事件级时间戳**：墙钟/单调耗时在**调用方入队时**采样（旧实现在写出
//!    线程出队时才取时间——队列积压时戳记偏移，掩盖真实时序）。设置窗通道
//!    阻塞（present→show 卡 1.8~6.7s）这类问题必须靠**事件级**时戳才能坐实。
//! 2. **线程 id（t<tid>）**：主线程 / hdr-layer 窗线程 / 捕获
//!    线程并发交织，无 tid 无法区分——并发类故障（通道阻塞、竞态）归因刚需。
//! 3. **单调耗时（+Nms）**：进程启动到事件的毫秒数，跨行做差即得间隔，无需
//!    手工换算墙钟；时序断层一眼可见。
//! 4. **严重级别（ERROR/WARN/INFO/DEBUG/TRACE）**：结构化前缀可 grep 过滤；
//!    队列满时按级别独立计数丢弃（关键行是否被丢可观测），非无差别丢弃。
//! 5. **限级过滤（NAHIDA_LOG）**：全局最小级别（默认 INFO）——逐拍 tick/帧无
//!    差异等 Debug 级刷屏默认不入队（省队列 + 省 I/O + 突出信号）；深调时
//!    `NAHIDA_LOG=debug` 放行全量。与既有 NLS_HDR_DIAG env 诊断同风格。
//! 6. **缓冲批量落盘**：写出线程攒批（recv 首条 + try_recv 排水）后 BufWriter
//!    批量写、批末 flush——flood 时合并 syscall（旧每行一次 WriteFile 是瓶颈），
//!    空闲即 flush（尾部可见 + 崩溃前尽量落盘）。
//!
//! ## 2026-09-28 stdout 写出线程分离（落盘根治）
//! 「文件主路先行」只改了批内顺序，stdout 同步写仍在 log-writer 线程上：
//! dev 终端管道满时批 N 的 stdout 写阻塞 → 批 N+1 的文件写被拖 → 运行期
//! 文件不更新、退出时管道关闭积压才一次性落盘（用户实证「停程序后时间戳
//! 才变更」）。根治 = **线程级解耦**：log-writer 只负责文件主路；stdout 经
//! 有界队列交独立 `log-stdout` 线程写，终端阻塞只卡自己，队列满整批丢弃
//! （文件留痕计数，与主队列 DROP 同哲学：日志永不阻塞、宁丢不卡）。
//!
//! ## 2026-09 日志系统 v7（会话标识 / panic hook / 压单行 / 独立限级 / 存储治理）
//! 1. **进程 ID（Step 6）**：行前缀追加 `p-XXXX`（进程启动生成、不变）——
//!    同文件多进程可机械切分（会话维 `s-XXXX` 已退役）。
//! 2. **panic hook（Step 4）**：崩溃现场同步 append + flush（绕过异步队列），
//!    排干在途日志后放行默认行为——崩溃有 ERROR 级证词。
//! 3. **压单行（Step 8 B2 / V6）**：消息正文换行替换为 `\n`——每事件一行协议，
//!    `^\[YYYY-` 逐行解析 100% 匹配；writer 内部留痕行（丢弃汇总/环形兜底）
//!    同样带协议前缀。
//! 4. **独立限级（Step 8 B4）**：`NAHIDA_LOG` 控本项目；`NAHIDA_LOG_LIBS` 控
//!    第三方（log crate 桥接，缺省 WARN）——深调开闸不放大第三方噪声。
//! 5. **存储治理（Step 9）**：单文件 5MB 超限 WARN + 轮转（`nahida-日期.N.log`）；
//!    目录 50MB 上限 + 保留 7 天（超限删最旧，今天文件永不删）——体量有界。
//! 6. **关键通道（Step 10）**：ERROR/WARN/会话边界走独立 `sync_channel(512)`
//!    ——主队列 INFO/DEBUG 拥塞丢弃时关键日志仍不丢（满 → 同步写盘兑底 →
//!    stderr → 双故障诚实丢失计数）。主队列保留现状（2048 + 丢弃可见）。
//! 7. **健康指标（Step 11）**：log-health 线程每 10 秒输出三项——关键通道
//!    占用率 / 主队列丢弃速率 / 日志调用耗时（阈值全初值实机调优；
//!    钩子回调/重装两项已退役）。
//! 8. **其余 Step 分布**：Step 5（前端桥接）在 commands/mod.rs 与前端 flog.ts；
//!    Step 1+2/3+7 随功能剔除归档（2026-11-25）。
//!
//! 文件化：`%APPDATA%\com.nanashot.screenshot\logs\nahida-YYYY-MM-DD.log`
//! 按天滚动 append——release 无控制台时的问题现场（「点击设置没效果→全功能
//! 失效→强杀→无法启动」这类跨链路故障）必须有时间线证据才能定位，stdout
//! 单路不可观测。行前缀 `[YYYY-MM-DD HH:MM:SS.mmm +Nms tTID LEVEL]`。
//! 双路独立降级：文件失败仅 stdout / stdout detach 文件继续 / 全断清队列
//! 退出（日志永不阻塞、永不 panic）。
//!
//! 纪律：**低级钩子回调内不产生任何日志**（本模块只服务其他路径）。

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Foundation::SYSTEMTIME;

/// 严重级别（数值 = 详细度：越小越关键，恒显示；越大越啰嗦，受限级过滤）。
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Level {
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
    Trace = 5,
}

/// 级别数值 → 定宽 5 字符标签（对齐可读 + grep 友好：`ERROR]` / `WARN ]`；
/// 写出线程按 Meta.level 反查用）。
fn tag_of(n: u8) -> &'static str {
    match n {
        1 => "ERROR",
        2 => "WARN ",
        3 => "INFO ",
        4 => "DEBUG",
        5 => "TRACE",
        _ => "INFO ",
    }
}

/// 级别数值 → 文件名后缀（分级保留 spec 方案 A：`nahida-{date}.{suffix}.log`）。
/// 与 tag_of 同源（1-5），小写用于文件命名。
fn level_suffix(n: u8) -> &'static str {
    match n {
        1 => "error",
        2 => "warn",
        3 => "info",
        4 => "debug",
        5 => "trace",
        _ => "info",
    }
}

/// 文件名后缀 → 级别数值（level_suffix 逆映射；parse_name 解析新分级格式用）。
fn level_of_suffix(s: &str) -> Option<u8> {
    match s {
        "error" => Some(1),
        "warn" => Some(2),
        "info" => Some(3),
        "debug" => Some(4),
        "trace" => Some(5),
        _ => None,
    }
}

/// 事件元数据（调用方入队时采样，随消息过通道；全 Copy 无额外分配）。
#[derive(Clone, Copy)]
struct Meta {
    level: u8,
    /// 关键行（ERROR/WARN 或 log_key 的 INFO）：终端走**无界优先队列**，
    /// 不参与有界队列的整批丢弃——开发必须看见的行不能因终端慢而消失。
    key: bool,
    tid: u32,
    /// 进程启动到事件的单调毫秒（时序断层/间隔归因）
    mono_ms: u64,
    /// 事件发生时的墙钟（GetLocalTime，非出队时——积压不偏移）
    st: SYSTEMTIME,
}

/// 日志通道发送端（载荷 = 事件元数据 + 已格式化消息正文）。
static TX: OnceLock<SyncSender<(Meta, Box<str>)>> = OnceLock::new();
/// 进程启动基准（单调耗时零点；init 时置一次）。
static START: OnceLock<Instant> = OnceLock::new();
/// 全局最小级别（默认 INFO；NAHIDA_LOG 覆盖）。level > MIN 的行不入队。
static MIN_LEVEL: AtomicU8 = AtomicU8::new(Level::Info as u8);
/// 第三方（log crate 桥接：wry/tao）最小级别（NAHIDA_LOG_LIBS 覆盖，缺省
/// WARN）：项目与第三方限级分离（Step 8 B4 独立限级）——`NAHIDA_LOG=debug`
/// 深调开闸时不放大第三方 Debug/Trace 噪声。
static LIBS_MIN_LEVEL: AtomicU8 = AtomicU8::new(Level::Warn as u8);
/// 队列满丢弃计数（按级别独立索引 1..=5；关键行是否被丢可观测）。
static DROP: [AtomicU64; 6] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];
/// 主队列满丢弃累计（只增不清——Step 11 健康指标 2 差分用：DROP 会被
/// write_loop 汇总 swap 清零，速率观测需独立累计）。
static DROP_TOTAL: [AtomicU64; 6] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];
/// 日志调用耗时采样（健康指标 3）：总和（ns）/峰值（ns）/次数——健康线程
/// swap 清零，窗口均值 = sum/count。
static CALL_SUM_NANOS: AtomicU64 = AtomicU64::new(0);
static CALL_MAX_NANOS: AtomicU64 = AtomicU64::new(0);
static CALL_COUNT: AtomicU64 = AtomicU64::new(0);

/// 进程实例短 ID（`p-XXXX`，init 时生成、进程生命周期不变）：多进程实例同天
/// 共享日志文件时按进程切分（日志 Step 6 会话标识的进程维）。
static PROCESS_ID: OnceLock<String> = OnceLock::new();
/// 主队列在途条目计数（入队 +1 / flush 后 -1）：panic flush 排干等待用（Step 4）
/// ——「计数归零 ⇔ 已 flush 落盘」协议：递减发生在批尾 flush 之后（非逐条
/// writeln 后）——writeln 进 BufWriter 缓冲 ≠ 落盘，逐条递减会在「进缓冲未
/// flush」窗口提前放行排干，崩溃时缓冲内证词随进程丢失。
static PENDING: AtomicU64 = AtomicU64::new(0);

// ──────────────────────────────────────────────────────────────────────
// 关键线程存活矩阵（2026-09-29 缺口 5：热键通道零心跳）
// ──────────────────────────────────────────────────────────────────────

/// 关键线程心跳时刻（ms，START 单调基准——与行前缀 +Nms 同源）：
/// 0 = 热键消息线程（WM_HEARTBEAT 探测响应）／1 = tauri 主线程（事件循环
/// ping 响应）／2 = 日志写出线程（每轮批循环更新）。
/// 2026-09-29 实机「唤醒不了」案：消息线程 t13204 在最后一条 WM_HOTKEY 后
/// 永久静默，health 五项全部正常（进程/日志线程/主循环活着）——死因在日志
/// 视线之外。矩阵让「谁死、何时死」直接可见：health 线程每 10s 投探测，
/// 连续 2 拍无更新（>20s）→ ERROR 直写（绕过队列，writer 死了也能落盘）。
static THREAD_BEAT: [AtomicU64; 3] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

/// 心跳矩阵观测对象名（与 THREAD_BEAT 索引对齐；死检 ERROR/复活 INFO 用）。
const BEAT_NAMES: [&str; 3] = ["热键消息线程", "主线程（事件循环）", "日志写出线程"];

/// 主线程 ping 投递句柄（lib.rs setup 经 attach_main_app 注入）：health 线程
/// 经 tauri run_on_main_thread 投递 ping——查证：tauri 2.11.5 非主线程调用
/// 走 EventLoopProxy::send_event → PostMessageW 异步，主线程卡死时不阻塞
/// health 线程自身（观测者不被观测对象拖死）。
static MAIN_APP: OnceLock<tauri::AppHandle> = OnceLock::new();

/// 注入主线程 ping 句柄（lib.rs setup 调用；health 首拍 10s 后，时序安全）。
pub fn attach_main_app(app: tauri::AppHandle) {
    let _ = MAIN_APP.set(app);
}

/// 当前单调毫秒（心跳时刻值；START 未置 → 0）。
fn beat_now() -> u64 {
    START.get().map(|s| s.elapsed().as_millis() as u64).unwrap_or(0)
}

/// 热键消息线程心跳（hotkey_win msg_wnd_proc 处理 WM_HEARTBEAT 探测时调用）。
pub fn hotkey_beat() {
    THREAD_BEAT[0].store(beat_now(), Ordering::Relaxed);
}

/// 主线程心跳（health 投递的 ping 闭包在 tauri 主线程执行时调用）。
pub fn main_beat() {
    THREAD_BEAT[1].store(beat_now(), Ordering::Relaxed);
}



/// 日志写出线程心跳（write_loop 每轮循环尾更新——空闲批周期 ≤200ms，批写
/// 卡住则心跳停，正是要检测的「writer 卡死」）。
fn writer_beat() {
    THREAD_BEAT[2].store(beat_now(), Ordering::Relaxed);
}

/// 心跳死检纯函数（可单测）：拍间心跳无变化计一次 miss，连续 2 拍（>20s）
/// 判死（首次死亡返回 "died"）；复活返回 "revived"。
/// miss/was_dead 状态由调用方持有（health_loop 三个观测对象各一份）。
fn judge_beat(b: u64, last: u64, miss: &mut u32, was_dead: &mut bool) -> Option<&'static str> {
    if b == last {
        *miss += 1;
        if *miss >= 2 && !*was_dead {
            *was_dead = true;
            return Some("died");
        }
    } else {
        *miss = 0;
        if *was_dead {
            *was_dead = false;
            return Some("revived");
        }
    }
    None
}

/// health 死检 ERROR 直写（绕过队列）：writer 死 = 主队列无人消费，死检证词
/// 绝不能走队列自我静默。复用关键通道同步写盘路径（与 panic hook 同哲学：
/// 独立打开 append + flush），文件失败降级 stderr。
pub(crate) fn direct_error(line: &str) {
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let meta = Meta {
        level: Level::Error as u8,
        key: true,
        tid: unsafe { windows::Win32::System::Threading::GetCurrentThreadId() },
        mono_ms: beat_now(),
        st,
    };
    if !sync_write_critical(&meta, line) {
        let _ = writeln!(std::io::stderr().lock(), "{line}");
    }
}

/// 关键通道容量（Step 10，初值）：关键日志率约每秒 0-2 条（系统正常），
/// 512 条 ≈ 4 分钟缓冲，覆盖「磁盘短暂卡顿」场景。
const CRIT_Q_MAX: usize = 512;
/// 关键通道发送端（承载 FATAL/ERROR/WARN/会话边界；主队列保留现状——INFO/
/// DEBUG/TRACE 仍走 2048 主队列 + 丢弃可见）。满则同步写盘兑底，关键日志
/// 不因主队列拥塞丢失。
static CRIT_TX: OnceLock<SyncSender<(Meta, Box<str>)>> = OnceLock::new();
/// 关键通道在途条目计数（入队 +1 / flush 后 -1）：panic flush 排干等待用——
/// 与 PENDING 同协议（批尾 flush 后统一递减），排干放行时关键证词必已落盘。
static CRIT_PENDING: AtomicU64 = AtomicU64::new(0);
/// 关键通道满导致的丢弃计数（可见降级；health 行上报）。
static CRIT_FULL_DROPS: AtomicU64 = AtomicU64::new(0);

/// 自定义日志目录覆盖（Feature D·2026-10-27）：None = 默认（dev 项目根 logs/
/// ·release %APPDATA%\\com.nanashot.screenshot\\logs）；Some = 用户在设置里
/// 指定的目录。`logs_dir()` 每次取路径时优先读此值——因而所有消费点（按级
/// 写文件 / merge_logs / clear_logs / logs_dir_path UI）自动跟随。
static LOG_DIR_OVERRIDE: Mutex<Option<PathBuf>> = Mutex::new(None);
/// 目录变更版本号（write_loop 轮询）：设置变更时 +1，写线程看到版本变化即
/// flush 并丢弃现有级别文件句柄，下次懒打开落到新 logs_dir() 下（即时切换；
/// 旧目录已写文件保留、不迁移）。
static LOG_DIR_VER: AtomicU64 = AtomicU64::new(0);

/// 设置自定义日志目录覆盖（None = 回默认）。仅在值实际变化时递增版本号。
pub fn set_log_dir_override(p: Option<PathBuf>) {
    let mut g = LOG_DIR_OVERRIDE.lock().unwrap();
    if *g != p {
        *g = p;
        LOG_DIR_VER.fetch_add(1, Ordering::SeqCst);
    }
}

/// 日志目录：dev 构建写项目内 `logs/`（`CARGO_MANIFEST_DIR` 编译期注入，
/// 零运行时依赖）——开发迭代与正式二进制证据文件隔离，正式取证不混 dev
/// 噪声（2026-09-29 分环境裁定）；release 写
/// `%APPDATA%\com.nanashot.screenshot\logs`。解析失败降级仅 stdout
/// （可观测降级——日志路径不通不阻塞、不 panic）。
fn logs_dir() -> Option<PathBuf> {
    // 自定义目录优先（Feature D）：设置里选过日志目录即用它，否则走分环境默认。
    if let Some(p) = LOG_DIR_OVERRIDE.lock().unwrap().clone() {
        return Some(p);
    }
    if cfg!(debug_assertions) {
        // dev 日志放项目根 logs/（src-tauri 的父目录）——脱离 Rust 源码目录，
        // .gitignore 的 logs/ 规则统一覆盖（2026-10-14 用户裁定：按类型分文件夹）
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let base = manifest.parent()?.join("logs");
        return Some(base);
    }
    let base = std::env::var("APPDATA").ok().or_else(|| {
        std::env::var("USERPROFILE")
            .ok()
            .map(|p| format!("{p}\\AppData\\Roaming"))
    })?;
    Some(
        PathBuf::from(base)
            .join("com.nanashot.screenshot")
            .join("logs"),
    )
}

/// 日志目录路径公开版（commands::logs_dir_path 用·2026-10-21 L3 UI）。
pub fn logs_dir_path_pub() -> Option<PathBuf> {
    logs_dir()
}

/// 今天日期字符串 `YYYY-MM-DD`（commands::merge_logs date=`today` 特判 · 2026-10-21 L3 UI）。
pub fn today_str() -> String {
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay)
}


/// SYSTEMTIME → (日期 `YYYY-MM-DD`（按天滚动文件名用）, 完整戳
/// `YYYY-MM-DD HH:MM:SS.mmm`（行前缀用）)。
fn fmt_st(st: &SYSTEMTIME) -> (String, String) {
    let date = format!("{:04}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay);
    let stamp = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    );
    (date, stamp)
}

/// TRACE 临时文件路径（spec 改动7：用后即清）。TRACE 逐像素、高开销、仅显式
/// 排查开启——写系统临时目录（非 logs/），进程收尾（write_loop 退出）即删，
/// 不占常规分级保留体系。文件名按进程 ID（PROCESS_ID）区分多实例。
fn trace_temp_path() -> PathBuf {
    let pid = PROCESS_ID.get().map(|s| s.as_str()).unwrap_or("p-0000");
    std::env::temp_dir().join(format!("nahida-trace-{pid}.log"))
}

/// 级别 → 日志文件路径（spec 方案 A + 2026-10-14 用户裁定 D1：按类型分文件夹）。
/// ERROR/WARN/INFO/DEBUG → `logs/{level}/nahida-{date}.log`（级别入文件夹名，
/// 文件名去掉 .{level} 后缀避免冗余）；TRACE → 临时目录 `nahida-trace-{pid}.log`
/// （用后即清，D2 裁定不进 logs）。logs_dir 不可用返回 None（降级）。
fn level_path(date: &str, level: u8) -> Option<PathBuf> {
    if level == Level::Trace as u8 {
        return Some(trace_temp_path());
    }
    let dir = logs_dir()?;
    Some(dir.join(level_suffix(level)).join(format!("nahida-{date}.log")))
}

/// 打开当日当级日志文件（append，不存在则创建）。目录/文件创建失败返回 None
/// （调用方降级仅 stdout）。分级保留 spec 方案 A：路径见 level_path。
fn open_log_file(date: &str, level: u8) -> Option<File> {
    let p = level_path(date, level)?;
    if let Some(parent) = p.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return None;
        }
    }
    OpenOptions::new().create(true).append(true).open(&p).ok()
}

/// 确保 level 对应文件已打开（懒打开，分级保留 spec 方案 A），返回可变引用。
/// 首次打开时从文件元数据初始化该级字节计数（重启/多实例续写不绕过轮转上限）。
/// 调用前 file_date 须已为当日（跨天滚动由调用方处理）。打开失败返回 None（降级）。
fn ensure_file<'a>(
    files: &'a mut [Option<BufWriter<File>>; 5],
    file_bytes: &mut [u64; 5],
    file_date: &str,
    level: u8,
) -> Option<&'a mut BufWriter<File>> {
    let idx = (level as usize).saturating_sub(1).min(4);
    if files[idx].is_none() {
        if let Some(f) = open_log_file(file_date, level) {
            if let Some(p) = level_path(file_date, level) {
                file_bytes[idx] = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            }
            files[idx] = Some(BufWriter::new(f));
        }
    }
    files[idx].as_mut()
}

/// 解析 NAHIDA_LOG 环境变量为最小级别（缺省/非法 → INFO）。
fn min_level_from_env() -> u8 {
    match std::env::var("NAHIDA_LOG") {
        Ok(v) => match v.trim().to_ascii_lowercase().as_str() {
            "error" => Level::Error as u8,
            "warn" | "warning" => Level::Warn as u8,
            "info" => Level::Info as u8,
            "debug" => Level::Debug as u8,
            "trace" | "all" => Level::Trace as u8,
            _ => Level::Info as u8,
        },
        Err(_) => Level::Info as u8,
    }
}

/// 解析 NAHIDA_LOG_LIBS 为第三方最小级别（缺省/非法 → WARN：第三方噪声
/// 默认只留告警，ERROR/WARN 是跨链路故障归因刚需）。
fn libs_min_level_from_env() -> u8 {
    match std::env::var("NAHIDA_LOG_LIBS") {
        Ok(v) => match v.trim().to_ascii_lowercase().as_str() {
            "error" => Level::Error as u8,
            "warn" | "warning" => Level::Warn as u8,
            "info" => Level::Info as u8,
            "debug" => Level::Debug as u8,
            "trace" | "all" => Level::Trace as u8,
            _ => Level::Warn as u8,
        },
        Err(_) => Level::Warn as u8,
    }
}

/// 初始化后台写出线程（`run()` 最早调用；重复调用幂等）。
pub fn init() {
    if TX.get().is_some() {
        return;
    }
    let _ = START.set(Instant::now());
    let _ = PROCESS_ID.set(format!("p-{:04x}", gen_short_id()));
    MIN_LEVEL.store(min_level_from_env(), Ordering::Relaxed);
    LIBS_MIN_LEVEL.store(libs_min_level_from_env(), Ordering::Relaxed);
    let (tx, rx) = mpsc::sync_channel::<(Meta, Box<str>)>(2048);
    let _ = TX.set(tx);
    // 关键通道（Step 10）：承载 ERROR/WARN/会话边界——主队列 INFO/DEBUG
    // 拥塞丢弃时关键日志仍不丢（满则同步写盘兑底）。容量 512 ≈ 4 分钟缓冲。
    let (crit_tx, crit_rx) = mpsc::sync_channel::<(Meta, Box<str>)>(CRIT_Q_MAX);
    let _ = CRIT_TX.set(crit_tx);
    // 慢锁观测出口（core::sys::lock 只测量，告警由壳层注入）
    crate::core::sys::lock::set_warn_sink(|name, dt| {
        crate::nlog_warn!("[lock] {name} 锁等待 {dt:?} > 100ms（持锁方慢/死锁前兆）");
    });
    // 存储治理（Step 9）：清理一轮（保留 7 天 + 50MB 上限），长期运行时跨天
    // 滚动处再顺手清理（见 write_loop）。
    // 2026-11-29 启动阶段化 S1（P1）：挪到后台低优先级线程——启动路径不再做
    // 两层 read_dir + remove_file（实测它排在「进程启动」日志之前，是启动最前面
    // 的同步磁盘 IO）。延迟 2s 再扫，避开启动高峰，也保证当前日的文件已存在。
    std::thread::Builder::new()
        .name("log-govern".into())
        .spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(2));
            cleanup_logs();
        })
        .expect("log-govern 线程创建失败");
    // 启动分隔线：文件里区分进程实例边界（排查「强杀后重启」链路用），
    // 携版本号——日志版本可归因（勿混用不同版本日志误判）。
    log_at(
        Level::Info,
        format_args!(
            "════ 进程启动 v{} ｜ 日志级别≥{} ════",
            env!("CARGO_PKG_VERSION"),
            tag_of(MIN_LEVEL.load(Ordering::Relaxed)).trim()
        ),
    );
    // stdout 独立写出线程（2026-09-28 落盘根治）：先起，log-writer 只经
    // 有界队列转发；终端阻塞只卡 log-stdout，文件主路永不被拖。
    let (so_tx, so_rx) = mpsc::sync_channel::<Vec<String>>(STDOUT_Q_BATCHES);
    // 关键行的终端通道：**无界**且优先排空。关键行数量极小（生命周期），
    // 无界不会造成内存压力；它绕开有界队列的"满即整批丢弃"，
    // 保证开发必须看见的行一定出现在终端。
    let (key_tx, key_rx) = mpsc::channel::<Vec<String>>();
    std::thread::Builder::new()
        .name("log-stdout".into())
        .spawn(move || stdout_loop(so_rx, key_rx))
        .expect("log-stdout 线程创建失败");
    std::thread::Builder::new()
        .name("log-writer".into())
        .spawn(move || write_loop(rx, crit_rx, so_tx, key_tx))
        .expect("log-writer 线程创建失败");
    // 健康指标观测线程（Step 11）：每 10 秒采样三项——全进程可见。
    std::thread::Builder::new()
        .name("log-health".into())
        .spawn(health_loop)
        .expect("log-health 线程创建失败");
}

/// 健康指标观测线程（日志 Step 11）：每 10 秒采样三项指标并 INFO 输出
/// ——三项全进程可见，超阈值 WARN 告警（全部初值阈值，实机调优）。
///
/// 2026-09-29 缺口 5 扩展：同拍投递三线程存活探测（消息窗 WM_HEARTBEAT
/// 异步 Post / 主线程 ping 经 run_on_main_thread 异步 Post / writer 心跳
/// 由写出线程自更新）→ 1s 后读心跳矩阵 → 连续 2 拍无更新（>20s）判死。
/// 死亡 ERROR 直写文件（绕过队列——writer 死时队列无人消费，证词绝不能
/// 自我静默），复活打 INFO。三项探测均为异步投递（查证：tauri 2.11.5
/// run_on_main_thread 非主线程走 EventLoopProxy::send_event →
/// PostMessageW），主线程/消息线程卡死时 health 自身不被拖死。
fn health_loop() {
    let mut last_drop_total: [u64; 6] = [0; 6];
    // 心跳矩阵判定状态（三个观测对象各一份）
    let mut last_beat: [u64; 3] = [0; 3];
    let mut miss: [u32; 3] = [0, 0, 0];
    let mut was_dead: [bool; 3] = [false, false, false];
    // 探测节拍 10s（存活判定依赖它，不能降）；**摘要行**降频到每 60s 一次——
    // 10s 一行在终端是稳定噪声（实测单场会话 40+ 行），而"活着"的高频播报
    // 对开发没有增量信息；异常仍由阈值 WARN 立即上报。
    let mut summary_tick: u32 = 0;
    loop {
        std::thread::sleep(std::time::Duration::from_secs(10));
        summary_tick = (summary_tick + 1) % 6;
        // ── 三线程存活探测（异步投递，不阻塞本线程）──────────────────
        // 热键消息线程：WM_HEARTBEAT 探测消息（PostMessage 唤醒消息窗，
        // wndproc 处理时更新心跳——线程死/窗毁/循环坏都表现为心跳停）。
        let probe_hotkey_ok = crate::hotkey_win::heartbeat_probe();
        // 主线程：run_on_main_thread 投递 ping（闭包仅原子 store）。
        // MAIN_APP 未注入（setup 前）/投递失败 → 该拍跳过主线程判定
        // （防「attach 前必无心跳」假死）。
        let probe_main_ok = MAIN_APP
            .get()
            .map(|app| app.run_on_main_thread(main_beat).is_ok())
            .unwrap_or(false);
        // 等 1s 让异步探测落地（PostMessage 投递 + 目标线程处理；10s 节拍
        // 内多睡 1s 无妨）
        std::thread::sleep(std::time::Duration::from_secs(1));
        // ── 心跳死检：连续 2 拍无更新（>20s）→ ERROR 直写；复活 → INFO ──
        for i in 0..3usize {
            // 探测失败 = 通道本身未就绪/已不可用：跳过判定（init 失败已有
            // MessageBox 提示路径，不重复告警噪音）
            if (i == 0 && !probe_hotkey_ok) || (i == 1 && !probe_main_ok) {
                last_beat[i] = THREAD_BEAT[i].load(Ordering::Relaxed);
                miss[i] = 0;
                continue;
            }
            let b = THREAD_BEAT[i].load(Ordering::Relaxed);
            match judge_beat(b, last_beat[i], &mut miss[i], &mut was_dead[i]) {
                Some("died") => {
                    direct_error(&format!(
                        "[health] ★{} 心跳停止（>20s 无更新）：疑似线程死亡/卡死——热键失灵/窗口冻结首查此证词",
                        BEAT_NAMES[i]
                    ));
                }
                Some("revived") => {
                    crate::nlog!("[health] {} 心跳恢复", BEAT_NAMES[i]);
                }
                _ => {}
            }
            last_beat[i] = b;
        }
        // ① 关键通道占用率：在途条数 / 容量（Step 10 CRIT_PENDING 同源）；
        // saturating_mul 防御：计数协议若未来变化致下溢也不会溢出 panic。
        let crit = CRIT_PENDING.load(Ordering::Relaxed);
        let crit_pct = crit.saturating_mul(100) / CRIT_Q_MAX as u64;
        // ② 主队列丢弃速率（条/s）：累计差分 / 观测窗口 10s
        let mut drop_rate: u64 = 0;
        let mut drop_total: u64 = 0;
        for lv in 1..=5usize {
            let t = DROP_TOTAL[lv].load(Ordering::Relaxed);
            drop_total += t;
            drop_rate += t.saturating_sub(last_drop_total[lv]);
            last_drop_total[lv] = t;
        }
        drop_rate /= 10;
        // ③ 日志调用耗时：窗口均值 + 峰值（swap 清零重累计）
        let call_sum = CALL_SUM_NANOS.swap(0, Ordering::Relaxed);
        let call_max = CALL_MAX_NANOS.swap(0, Ordering::Relaxed);
        let call_count = CALL_COUNT.swap(0, Ordering::Relaxed);
        let call_avg_us = call_sum
            .checked_div(call_count)
            .map(|ns| ns / 1000)
            .unwrap_or(0);
        let call_max_us = call_max / 1000;
        // 摘要行每 60s 一次（探测仍 10s 一拍）：高频"活着"播报对开发无增量信息
        if summary_tick == 0 {
            crate::nlog!(
                "[health] 关键通道 {crit}/{CRIT_Q_MAX}（{crit_pct}%）｜主队列丢弃速率 {drop_rate}/s（累计 {drop_total}）｜日志调用 avg {call_avg_us}µs max {call_max_us}µs（{call_count} 次）"
            );
        }
        // 阈值告警（实机校准：调用耗时对齐毫秒级阻塞语义；重装超限告警由 hooks 降级 WARN 覆盖）
        if crit_pct > 50 {
            crate::nlog_warn!(
                "[health] ★关键通道占用率 {crit_pct}% > 50%：关键日志爆发，检查 ERROR/WARN 源"
            );
        }
        if drop_rate > 100 {
            crate::nlog_warn!(
                "[health] ★主队列丢弃速率 {drop_rate}/s > 100/s：INFO/DEBUG 拥塞，考虑限级或降频"
            );
        }
        // 调用耗时告警语义 = 毫秒级阻塞：唯一同步路径是「关键通道满→同步写盘」
        // （毫秒级）；微秒级峰值全是系统调度抖动——10µs 阈值实机假阳性≈100%
        // （2026-09-29 全天 34 条告警，而关键通道全程 0/512 零同步写佐证）。
        // 阈值 3ms（2026-11-30）：1.0–1.2ms 峰值在「关键通道 0/512、丢弃 0」时
        // 是调度抖动（同日实测 1132µs 但 crit=0），不是同步写盘；真同步写盘是
        // 毫秒级（≥3ms）。旧 1ms 阈值会制造假阳性告警。
        if CRIT_FULL_DROPS.load(Ordering::Relaxed) > 0 {
            crate::nlog_warn!(
                "[health] ★关键通道满丢弃 {} 条（writer 卡顿；宁丢不阻塞调用方）",
                CRIT_FULL_DROPS.swap(0, Ordering::Relaxed)
            );
        }
    }
}

/// 批量上限：flood 时最多攒这么多行即 flush（限界内存 + 保证尾部及时落盘）。
const BATCH_MAX: usize = 128;

/// stdout 转发队列上限（单位 = 批）：有界防终端阻塞时无限囤积；满则整批
/// 丢弃（文件留痕计数）。stdout 只是观感副本，文件才是可观测性主路。
const STDOUT_Q_BATCHES: usize = 32;

/// 终端输出策略（2026-11-29 用户反馈「pwsh 刷爆/卡死」）：**默认完全不出 stdout**，
/// 日志只落文件；`NAHIDA_STDOUT=warn` 允许 WARN+；`NAHIDA_STDOUT=all` 全量。
/// 这是系统性的做法：开发终端不承担日志流，需要时 tail 文件或显式打开。
#[derive(Clone, Copy, PartialEq)]
enum StdoutMode {
    Off,
    Steps,
    Warn,
    All,
}
static STDOUT_MODE: std::sync::OnceLock<StdoutMode> = std::sync::OnceLock::new();
fn stdout_mode() -> StdoutMode {
    *STDOUT_MODE.get_or_init(|| match std::env::var("NAHIDA_STDOUT") {
        Ok(v) if v.eq_ignore_ascii_case("all") => StdoutMode::All,
        Ok(v) if v.eq_ignore_ascii_case("warn") => StdoutMode::Warn,
        Ok(v) if v.eq_ignore_ascii_case("off") => StdoutMode::Off,
        _ => StdoutMode::Steps,
    })
}

/// 终端是否支持 ANSI（Windows Terminal / 开了 VT 的 conhost）。管道/重定向 → false。
static STDOUT_VT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
fn stdout_vt() -> bool {
    *STDOUT_VT.get_or_init(|| unsafe {
        // NO_COLOR（no-color.org）与 CLICOLOR=0：用户显式要求无色时一律不输出 ANSI。
        if std::env::var_os("NO_COLOR").is_some()
            || std::env::var("CLICOLOR").map(|v| v == "0").unwrap_or(false)
        {
            return false;
        }
        use windows::Win32::System::Console::{
            GetConsoleMode, GetStdHandle, SetConsoleMode, CONSOLE_MODE,
            ENABLE_VIRTUAL_TERMINAL_PROCESSING, STD_OUTPUT_HANDLE,
        };
        let Ok(h) = GetStdHandle(STD_OUTPUT_HANDLE) else {
            return false;
        };
        let mut mode = CONSOLE_MODE(0);
        if GetConsoleMode(h, &mut mode).is_err() {
            return false;
        }
        SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING).is_ok()
    })
}

fn paint(code: &str, s: &str) -> String {
    if stdout_vt() {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

/// 关键步骤的终端排版（2026-11-29 用户要求「简化 + 配色」）：
///   `18:51:54.886  • page      handshake: Loaded → Ready`
/// 去掉日期/线程号/进程号（文件里都有），类别着色，告警/错误用 ▲/✖ + 黄/红。
fn pretty_step(_stamp: &str, level: u8, msg: &str, key: bool) -> String {
    // 终端格式（2026-12-06 修订）：**用日志标签做前缀**，不再用状态词。
    // 旧格式每行都顶着 Info/Finished/Ready，既重复又丢掉了来源标签
    // （[ready] 的行显示成 "Info page=true…"）；开发看时间线要的是"谁在说"。
    // 新格式：`{标签右对齐 14 列}  {正文}`，颜色只表达严重性：
    //   红=Error、黄=Warn、绿=关键(生命周期)、青=普通 INFO。
    static LAST: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    use std::sync::atomic::Ordering;
    let msg_clean = msg.trim_start_matches("⚠ ").trim_start_matches('⚠');
    let (tag, body) = match msg_clean.split_once(']') {
        Some((head, rest)) if head.starts_with('[') => {
            (&head[1..], rest.trim_start().to_string())
        }
        _ => ("boot", msg_clean.to_string()),
    };

    // 启动横幅：分隔线 + 标题（与 cargo/tauri 的输出明显隔开）
    if body.starts_with('═') {
        let title: String = body
            .chars()
            .filter(|c| *c != '═')
            .collect::<String>()
            .trim()
            .trim_end_matches('｜')
            .trim()
            .to_string();
        let rule = paint("90", "────────────────");
        return format!("\n{rule} {} {rule}\n", paint("1;37", &title));
    }

    // 会话分隔：热键开始 / 收口结束时各留一个空行
    let session_start = tag == "hotkey" && body.starts_with("WM_HOTKEY");
    let session_end = tag == "dismiss_session";
    let group: u8 = if session_start {
        2
    } else if session_end {
        3
    } else {
        1
    };
    let prev = LAST.swap(if group == 3 { 2 } else { group }, Ordering::Relaxed);
    let lead = if prev != 0 && (session_start || session_end) && prev != 2 {
        "\n"
    } else {
        ""
    };

    let color = if level == Level::Error as u8 {
        "1;31"
    } else if level == Level::Warn as u8 {
        "1;33"
    } else if key {
        "1;32"
    } else {
        "1;36"
    };
    // 先按纯文本右对齐到 14 列、**再**上色（ANSI 转义会破坏对齐）
    let tag_col = paint(color, &format!("{tag:>14}"));
    format!("{lead}{tag_col}  {}", paint("0", &body))
}

/// 终端的「关键步骤」清单（默认看到的就是这些；完整日志在文件里）。
fn is_step(line: &str) -> bool {
    // [front] 是浏览器侧日志：与后端同名事件重复（如 [hdr-layer] ready），终端不重复显示。
    if line.starts_with("[front]") {
        return false;
    }
    const KEYS: [&str; 14] = [
        "进程启动",
        "[startup] phase",
        "[startup] setup 完成",
        "[startup] 时序总表",
        "[hotkey] WM_HOTKEY",
        "[overlay] 抓帧完成",
        "[overlay] 页面握手到达",
        "[hdr-layer] ready",
        "[page] navigate",
        "[page] handshake",
        "[page] 会话开始",
        "[dismiss_session]",
        "[emergency]",
        "[safety]",
    ];
    KEYS.iter().any(|k| line.contains(k))
}

/// 单文件上限（Step 9 存储治理，初值）：超限 WARN 一次并轮转新文件
/// （`nahida-日期.N.log`，证据不丢）。现状单日峰值 3.1MB × 1.6 余量。
const FILE_LIMIT: u64 = 5 * 1024 * 1024;
/// 目录总上限（初值）：超限按「保留 7 天 + 从最旧删起」清理。
/// 【2026-10-14 暂维持】实测容量账本（2026-10-14 审计脚本实测）：分级保留后
/// 默认≈26MB / DEBUG 开启≈36MB，50MB 够用、200MB 非必需；本值与「分级保留」耦合，
/// spec（`文档\日志分级保留设计方案.md`）定后按账本重算——整合计划 §3.5 日志对齐②/决策索引 #5。
const DIR_LIMIT: u64 = 50 * 1024 * 1024;
/// 保留天数（INFO 级默认；初值）：今天 + 前 6 天 = 7 天证据窗口。分级保留
/// （spec 方案 A）后按级差异化：ERROR 永久 / WARN 30 / INFO 7 / DEBUG 1 天。
const KEEP_DAYS: u64 = 7;
/// 各级子限额（spec §三②，索引 = level-1）：防单级异常膨胀挤占其他级。ERROR
/// 软上限（超只 WARN 留痕不删，永久保留）；WARN/INFO/DEBUG 超子限额从该级最旧
/// 删；TRACE 走临时文件用后即清（u64::MAX 占位，不进保留）。
const LEVEL_LIMITS: [u64; 5] = [
    5 * 1024 * 1024,  // ERROR：软上限（只 WARN 不删）
    5 * 1024 * 1024,  // WARN
    30 * 1024 * 1024, // INFO
    15 * 1024 * 1024, // DEBUG
    u64::MAX,         // TRACE：临时文件用后即清
];

/// stdout 写出线程：独占 stdout 锁逐批写。终端管道满时 writeln! 阻塞**只卡
/// 本线程**（与 log-writer 的文件主路彻底解耦）；管道断裂（console detach /
/// dev 管道关闭）后标记失效，继续排水丢弃防 send 端堆积，writer 退出（通道
/// 断开）时自然收尾。
fn stdout_loop(rx: Receiver<Vec<String>>, key_rx: Receiver<Vec<String>>) {
    let stdout = std::io::stdout();
    let mut sh = stdout.lock();
    let mut alive = true;
    loop {
        // 关键行优先：先排空无界关键队列，再等普通队列
        let batch = match key_rx.try_recv() {
            Ok(b) => b,
            Err(_) => match rx.recv() {
                Ok(b) => b,
                Err(_) => break, // 普通队列断开：收尾
            },
        };
        if !alive {
            continue; // 管道已断：排水丢弃，等通道断开收尾
        }
        for line in &batch {
            if writeln!(sh, "{line}").is_err() {
                alive = false;
                // 留痕走文件主路（此刻 stdout 已不可信）：用户查文件知道终端为何静默
                eprintln!("[logger] stdout 管道断裂（终端输出停止，后续日志仅文件可见）");
                break;
            }
        }
    }
}

fn write_loop(
    rx: Receiver<(Meta, Box<str>)>,
    crit_rx: Receiver<(Meta, Box<str>)>,
    stdout_tx: SyncSender<Vec<String>>,
    key_stdout_tx: Sender<Vec<String>>,
) {
    // 分级保留（spec 方案 A）：按级别分文件写出。files[level-1] 懒打开（避免
    // 创建空的 debug/trace 文件）；file_bytes[level-1] 每级独立轮转计数。
    let mut files: [Option<BufWriter<File>>; 5] = Default::default();
    let mut file_date = String::new();
    let mut file_bytes: [u64; 5] = [0; 5];
    // 日志目录变更版本（Feature D）：与 LOG_DIR_VER 比对以在运行期切换目录。
    let mut dir_ver_seen = LOG_DIR_VER.load(Ordering::SeqCst);
    let mut batch: Vec<(Meta, Box<str>)> = Vec::with_capacity(64);
    // stdout 队列满丢弃计数（本线程局部；攒到下一批随文件留痕，不刷屏）
    let mut stdout_dropped: u64 = 0;
    // 首条获取（空闲零 CPU）：关键通道 try_recv 优先——关键日志落盘延迟与
    // 主队列流量解耦（≤批写盘周期；2026-09-29 实机批首主队列优先时被拖
    // 63-89ms 且文件序/时戳回跳）；关键空则主队列 200ms 阻塞等，随后批内
    // 先关键后主（flood 合并 syscall）；主队列 sender 全部 drop 时收尾排干
    // 关键通道残余后自然退出（见函数尾收尾块）。
    loop {
        // 心跳矩阵（缺口 5）：每轮循环顶部即更新——「本轮开始 = 线程活着」
        // 语义。空闲轮（200ms 超时）也拍；批写卡住则拍停，health >20s 无更新
        // 判死。放顶部而非循环尾：尾拍会被超时 continue 跳过（空闲期假死误报），
        // 顶部拍覆盖所有路径。
        writer_beat();
        // 日志目录变更（Feature D·2026-10-27）：设置里改日志保存目录 → 版本号
        // 递增。flush 并丢弃现有级别文件句柄，下次 ensure_file 在新 logs_dir()
        // 下懒打开（旧目录已写文件保留，新日志即时写入新目录）。
        let dir_ver = LOG_DIR_VER.load(Ordering::SeqCst);
        if dir_ver != dir_ver_seen {
            dir_ver_seen = dir_ver;
            for f in files.iter_mut().flatten() {
                let _ = f.flush();
            }
            files = Default::default();
            file_bytes = [0; 5];
        }
        // 首条来源标记（关键/主）：关键通道 try_recv 优先（关键日志及时落盘
        // 不受主队列攒批节奏拖累）。批内写盘计数（关键/主分计）在 push 时就地
        // 累计——语义绝对精确（批首主队列 + 批内关键时也各归其源），批尾 flush
        // 后统一递减（「计数归零 ⇔ 已 flush 落盘」协议，详见批尾注释）：
        // panic_flush 排干条件精确（出队即减会在「已出队未落盘」窗口提前放行，
        // 崩溃前最后一批关键证词丢失）。
        let mut crit_written: u64 = 0;
        let mut main_written: u64 = 0;
        let (first, first_is_crit) = match crit_rx.try_recv() {
            Ok(x) => (x, true),
            Err(_) => match rx.recv_timeout(std::time::Duration::from_millis(200)) {
                Ok(x) => (x, false),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            },
        };
        batch.push(first);
        if first_is_crit {
            crit_written += 1;
        } else {
            main_written += 1;
        }
        // 关键通道优先排水（Step 10）：批内先塞满关键日志（量小），剩余配额
        // 给主队列——关键日志不排队等主队列攒批。
        while batch.len() < BATCH_MAX {
            match crit_rx.try_recv() {
                Ok(x) => {
                    crit_written += 1;
                    batch.push(x);
                }
                Err(_) => break,
            }
        }
        while batch.len() < BATCH_MAX {
            match rx.try_recv() {
                Ok(x) => {
                    main_written += 1;
                    batch.push(x);
                }
                Err(_) => break,
            }
        }
        // 文件主路（2026-09-28 线程级解耦）：本线程只做格式化 + 文件写 +
        // flush；stdout 副本攒成整批经有界队列转发给 log-stdout 线程。终端
        // 慢/断只影响 stdout 线程与转发丢弃计数，文件落盘永不被拖。
        let mut out: Vec<String> = Vec::with_capacity(batch.len());
        // 关键行的终端副本单独收集：走无界优先通道，不参与丢弃
        let mut out_key: Vec<String> = Vec::new();
        // 写盘计数（关键/主分计）已在 push 时累计：批尾 flush 后统一递减。
        for (meta, line) in batch.drain(..) {
            let (date, stamp) = fmt_st(&meta.st);
            // 按天滚动：跨天时所有已打开级别文件 flush + 重置（切新日期，下次写
            // 懒打开新日期文件）；顺手清理目录（分级保留 + 50MB 上限）。
            // 2026-11-29 启动阶段化 S1（P1）：**首次打开不算跨天**——旧实现
            // file_date 为空 → 第一条日志就触发 cleanup_logs()，把启动最前面的
            // 同步目录扫描/删除又拉了回来（实测 +8ms 的 WARN 就是它）。启动期
            // 那一轮由 init 的 log-govern 线程在 +2s 执行。
            if date != file_date {
                for f in files.iter_mut().flatten() {
                    let _ = f.flush();
                }
                let first_open = file_date.is_empty();
                file_date = date;
                files = Default::default();
                file_bytes = [0; 5];
                if !first_open {
                    cleanup_logs();
                }
            }
            let prefix = format!(
                "[{stamp} +{}ms t{} {} {}]",
                meta.mono_ms,
                meta.tid,
                tag_of(meta.level),
                id_part_str()
            );
            // 压单行（Step 8 B2 / V6）：正文换行替换为 `\n`——每事件一行协议，
            // 多行消息（第三方库/前端多行串/panic 载荷）不破坏逐行解析。
            let text = format!("{prefix} {}", single_line(&line));
            let idx = (meta.level as usize).saturating_sub(1).min(4);
            file_bytes[idx] += (text.len() + 1) as u64;
            // 按级路由（懒打开）：写失败则该级置 None（降级仅 stdout，不退出）
            if let Some(f) = ensure_file(&mut files, &mut file_bytes, &file_date, meta.level) {
                if writeln!(f, "{text}").is_err() {
                    files[idx] = None;
                }
            }
            // 终端降噪（2026-11-29 用户反馈「pwsh 界面卡住」）：dev 下 stdout 会被
            // 每事件 INFO 刷爆，控制台来不及消费 → 界面冻结。默认只把 WARN/ERROR
            // 发到 stdout，INFO 仍完整落盘；NAHIDA_STDOUT=all 可恢复全量。
            // 注意 Level 数值方向：Error=1 < Warn=2 < Info=3 < Debug=4 < Trace=5
            // （越小越严重）。所以「WARN 及以上」是 `<= Warn`。
            // 终端可见性判定（唯一真源：分级 + 关键标记）：
            //   Key 行（ERROR/WARN/生命周期）→ 必显；
            //   Steps 模式另收 is_step() 的"会话框架"行（热键/抓帧/握手等 INFO）；
            //   其余 INFO 只在文件里，NAHIDA_STDOUT=all 可恢复全量。
            // 注意 Level 数值方向：Error=1 < Warn=2 < Info=3（越小越严重）。
            let is_severe = meta.level <= Level::Warn as u8;
            let to_stdout = match stdout_mode() {
                StdoutMode::Off => false,
                StdoutMode::Warn => is_severe,
                // ⚠ 这里此前漏了 meta.key：关键 INFO（[page] ★ READY / [ready] …）
                // 不含 is_step 的白名单关键词 → 被当成普通 INFO 过滤掉，导致
                // "文件里有、终端没有"。现在 Key 判定优先于白名单。
                StdoutMode::Steps => is_severe || meta.key || is_step(&line),
                StdoutMode::All => true,
            };
            if to_stdout {
                let rendered = if stdout_mode() == StdoutMode::Steps {
                    pretty_step(&stamp, meta.level, &line, meta.key)
                } else {
                    format!("{prefix} {}", single_line(&line))
                };
                if meta.key {
                    out_key.push(rendered);
                } else {
                    out.push(rendered);
                }
            }
        }
        // stdout 队列满丢弃留痕（INFO 级，路由到 info 文件；不进 out——它本就
        // 发不出去）；带协议前缀（V6：writer 内部留痕行同样逐行可解析）。
        if stdout_dropped > 0 {
            let msg = writer_line(
                "INFO ",
                &format!(
                    "[logger] stdout 队列满丢弃 {stdout_dropped} 批（终端观感降级，文件主路完整）"
                ),
            );
            file_bytes[2] += (msg.len() + 1) as u64;
            if let Some(f) = ensure_file(&mut files, &mut file_bytes, &file_date, Level::Info as u8) {
                let _ = writeln!(f, "{msg}");
            }
            stdout_dropped = 0;
        }
        for f in files.iter_mut().flatten() {
            let _ = f.flush();
        }
        // 在途计数统一递减（批尾 flush 之后）：文件路断（file=None）时条目按
        // 降级语义「已处理」同样递减——panic_flush 排干条件精确，且放行时
        // 在途条目必已 flush 落盘（或已按降级处理）。
        CRIT_PENDING.fetch_sub(crit_written, Ordering::Relaxed);
        PENDING.fetch_sub(main_written, Ordering::Relaxed);
        // 各级独立轮转（Step 9 + 分级保留）：某级超 FILE_LIMIT → 该级改名
        // `{level}/nahida-日期.N.log` 重开（证据不丢），WARN 留痕（路由到 warn 文件）。
        // TRACE 不参与（1..=4）：临时文件用后即清，轮转反会在临时目录留残file。
        for lv in 1..=4u8 {
            let idx = (lv as usize) - 1;
            if files[idx].is_some() && file_bytes[idx] > FILE_LIMIT {
                let mut rotated: Option<PathBuf> = None;
                if let Some(dir) = logs_dir() {
                    if let Some(f) = files[idx].as_mut() {
                        let _ = f.flush();
                    }
                    let src = dir.join(level_suffix(lv)).join(format!("nahida-{file_date}.log"));
                    let dst = rotated_path(&dir, &file_date, lv);
                    if std::fs::rename(&src, &dst).is_ok() {
                        rotated = Some(dst);
                    }
                }
                files[idx] = open_log_file(&file_date, lv).map(BufWriter::new);
                file_bytes[idx] = 0;
                let rotated_desc = rotated
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "轮转失败（rename 不可用）".into());
                let msg = writer_line(
                    "WARN ",
                    &format!(
                        "[logger] {} 文件超 {FILE_LIMIT} 字节 → 轮转（旧文件 = {rotated_desc}）",
                        tag_of(lv).trim()
                    ),
                );
                file_bytes[1] += (msg.len() + 1) as u64;
                if let Some(f) = ensure_file(&mut files, &mut file_bytes, &file_date, Level::Warn as u8) {
                    let _ = writeln!(f, "{msg}");
                    let _ = f.flush();
                }
                let _ = stdout_tx.try_send(vec![msg]);
            }
        }
        if !out_key.is_empty() {
            // 关键行：无界通道，不丢弃（终端慢只会延后，不会消失）
            let _ = key_stdout_tx.send(out_key);
        }
        if !out.is_empty() && stdout_tx.try_send(out).is_err() {
            stdout_dropped += 1; // 满（终端阻塞囤批）或断（stdout 线程退出）：整批丢弃
        }
        // 队列满丢弃汇总（有丢弃才打印一次，随后清零）——带协议前缀（V6）
        let mut summary = String::new();
        for lv in 1..=5u8 {
            let n = DROP[lv as usize].swap(0, Ordering::Relaxed);
            if n > 0 {
                use std::fmt::Write as _;
                let _ = write!(summary, " {}×{}", tag_of(lv).trim(), n);
            }
        }
        if !summary.is_empty() {
            let msg = writer_line("WARN ", &format!("[logger] 队列满丢弃:{summary}"));
            file_bytes[1] += (msg.len() + 1) as u64;
            if let Some(f) = ensure_file(&mut files, &mut file_bytes, &file_date, Level::Warn as u8) {
                let _ = writeln!(f, "{msg}");
                let _ = f.flush();
            }
        }
        if files.iter().all(Option::is_none) {
            // 文件路断（目录不可写等，所有级别均打不开）：清空队列后退出写出
            // 线程（日志降级，不阻塞）。stdout 已分离为独立线程，其死活不再影响
            // 本决策。残余主队列条目按降级语义「已处理」：逐条递减 PENDING，防
            // panic_flush 排干死等 500ms（降级路径本就无盘可写）。
            while rx.try_recv().is_ok() {
                PENDING.fetch_sub(1, Ordering::Relaxed);
            }
            break;
        }
    }
    // 收尾（主队列断开 = 进程收尾）：关键通道残余（在途关键日志）最后一批
    // 落盘——关键日志不丢。仅文件主路（stdout 转发此刻无意义）。按级路由。
    while let Ok(x) = crit_rx.try_recv() {
        batch.push(x);
    }
    let crit_left: u64 = batch.len() as u64;
    for (meta, line) in batch.drain(..) {
        let (date, stamp) = fmt_st(&meta.st);
        if date != file_date {
            for f in files.iter_mut().flatten() {
                let _ = f.flush();
            }
            file_date = date;
            files = Default::default();
            file_bytes = [0; 5];
        }
        let text = format!(
            "[{stamp} +{}ms t{} {} {}] {}",
            meta.mono_ms,
            meta.tid,
            tag_of(meta.level),
            id_part_str(),
            single_line(&line)
        );
        let idx = (meta.level as usize).saturating_sub(1).min(4);
        file_bytes[idx] += (text.len() + 1) as u64;
        if let Some(f) = ensure_file(&mut files, &mut file_bytes, &file_date, meta.level) {
            let _ = writeln!(f, "{text}");
        }
    }
    for f in files.iter_mut().flatten() {
        let _ = f.flush();
    }
    // 收尾批全为关键来源：flush 后统一递减（与主循环同协议——「计数归零 ⇔
    // 已 flush 落盘」，进程收尾时关键证词必已落盘）。
    CRIT_PENDING.fetch_sub(crit_left, Ordering::Relaxed);
    // TRACE 临时文件用后即清（spec 改动7）：写出线程退出 = 进程收尾，删除本次
    // 运行的 TRACE 临时文件（逐像素高开销，不持久化、不占 logs/ 保留体系）。
    let _ = std::fs::remove_file(trace_temp_path());
}

/// 压单行（Step 8 B2 / V6 逐行可解析）：正文内换行（\r/\n）替换为 `\n`——
/// 多行消息（第三方库/前端多行串/panic 载荷）破坏「每事件一行」协议，替换后
/// 单行且内容不丢。无换行时零拷贝借用。
fn single_line(s: &str) -> std::borrow::Cow<'_, str> {
    if s.contains(['\n', '\r']) {
        std::borrow::Cow::Owned(s.replace(['\r', '\n'], "\\n"))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

/// writer 线程内部留痕行前缀（V6 协议一致性）：此刻采样即事件时刻（writer
/// 自身是事件源，无调用方 Meta 可用）。级别标签定宽 5 字符（tag_of 同款）。
fn writer_line(tag: &str, msg: &str) -> String {
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let (_, stamp) = fmt_st(&st);
    let mono_ms = START
        .get()
        .map(|s| s.elapsed().as_millis() as u64)
        .unwrap_or(0);
    let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    let pid = PROCESS_ID.get().map(|s| s.as_str()).unwrap_or("p-????");
    format!("[{stamp} +{mono_ms}ms t{tid} {tag} {pid}] {msg}")
}

/// 日志文件名解析：`nahida-YYYY-MM-DD.log` → (日期, u32::MAX 基文件)；
/// 解析日志文件名 → (日期, 级别, 轮转序号)。级别 None = 旧平铺格式（迁移期
/// 兼容，按 INFO 保留期自然过期）。四种命名：
/// - `nahida-{date}.log`（旧基）→ (date, None, MAX)
/// - `nahida-{date}.{N}.log`（旧轮转，第二段数字）→ (date, None, N)
/// - `nahida-{date}.{level}.log`（新基，第二段级别名）→ (date, Some(lv), MAX)
/// - `nahida-{date}.{level}.{N}.log`（新轮转）→ (date, Some(lv), N)
///
/// 日期段严格四位-两位-两位数字——非本工具命名返回 None，清理时绝不误删。
fn parse_name(name: &str) -> Option<(String, Option<u8>, u32)> {
    let rest = name.strip_prefix("nahida-")?.strip_suffix(".log")?;
    let mut it = rest.split('.');
    let date = it.next()?;
    let mut seg = date.split('-');
    let (y, m, d) = (seg.next()?, seg.next()?, seg.next()?);
    if seg.next().is_some() || y.len() != 4 || m.len() != 2 || d.len() != 2 {
        return None;
    }
    let digits = |s: &str| s.chars().all(|c| c.is_ascii_digit());
    if !digits(y) || !digits(m) || !digits(d) {
        return None;
    }
    // 第二段：级别名（新格式）/ 轮转序号（旧格式，数字）/ 缺省（旧基文件）
    match it.next() {
        None => Some((date.to_string(), None, u32::MAX)),
        Some(seg2) => {
            if let Some(lv) = level_of_suffix(seg2) {
                // 新格式：{level} 后可选轮转序号
                let seq = match it.next() {
                    Some(s) => s.parse::<u32>().ok()?,
                    None => u32::MAX,
                };
                if it.next().is_some() {
                    return None;
                }
                Some((date.to_string(), Some(lv), seq))
            } else {
                // 旧轮转：第二段必须是数字序号
                let seq = seg2.parse::<u32>().ok()?;
                if it.next().is_some() {
                    return None;
                }
                Some((date.to_string(), None, seq))
            }
        }
    }
}

/// "YYYY-MM-DD" → (年, 月, 日)。非法输入归零（调用方已由 parse_name 把关）。
fn parse_date(s: &str) -> (i64, i64, i64) {
    let mut it = s.split('-');
    let y = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let m = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let d = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    (y, m, d)
}

/// 民用日期 → 距 1970-01-01 的天数（Howard Hinnant 算法；标准库无日期类型，
/// 零新依赖自持实现，只用于相对比较）。
fn days_since_epoch(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146097 + doe - 719468
}

/// 存储清理纯决策（Step 9 + 分级保留 spec 方案 A，可单测）：
/// entries = (文件名, 日期, 级别 None=旧平铺, 字节数)。三层规则：
/// ① 分级保留期超期删（ERROR 永久 / WARN 30 / INFO keep_days / DEBUG 1）；
/// ② 各级子限额（LEVEL_LIMITS）超量从该级最旧删（ERROR 软上限跳过不删）；
/// ③ 目录总限额（dir_limit）超量从最旧删（ERROR 跳过）。今天文件永不删。
/// 返回应删除文件名列表。
fn retention_plan(
    entries: &[(String, String, Option<u8>, u64)],
    today: &str,
    keep_days: u64,
    dir_limit: u64,
) -> Vec<String> {
    let (ty, tm, td) = parse_date(today);
    let today_days = days_since_epoch(ty, tm, td);
    // 分级保留期（天）：ERROR 永久 / WARN 30 / DEBUG 1 / INFO+旧格式 keep_days
    let retention_days = |level: Option<u8>| -> i64 {
        match level {
            Some(1) => i64::MAX,
            Some(2) => 30,
            Some(4) => 1,
            _ => keep_days as i64,
        }
    };
    let mut delete: Vec<String> = Vec::new();
    // ① 超期删；存活候选（未超期、非今天）进 ②③。今天字节单独累计（永不删）。
    let mut alive: Vec<(&str, &str, Option<u8>, u64)> = Vec::new();
    let mut today_bytes: u64 = 0;
    for (name, date, level, size) in entries {
        if date.as_str() == today {
            today_bytes += *size;
            continue;
        }
        let (y, m, d) = parse_date(date);
        let days = days_since_epoch(y, m, d);
        let rd = retention_days(*level);
        // ERROR 永久（rd=MAX）→ cutoff=MIN → days<cutoff 恒假 → 永不超期
        let cutoff = if rd == i64::MAX { i64::MIN } else { today_days - (rd - 1) };
        if days < cutoff {
            delete.push(name.clone());
        } else {
            alive.push((name.as_str(), date.as_str(), *level, *size));
        }
    }
    // 排序：按 (日期, 轮转序号) 从旧到新（限额删除最旧先删）
    alive.sort_by_key(|(name, date, _, _)| {
        // name 是 rel_path（子文件夹文件如 `info/nahida-…log`）——seq 从文件名段解析
        let fname = Path::new(name)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(name);
        let seq = parse_name(fname).map(|(_, _, s)| s).unwrap_or(u32::MAX);
        let (y, m, d) = parse_date(date);
        (days_since_epoch(y, m, d), seq)
    });
    // ② 各级子限额：从新→旧保留，超 LEVEL_LIMITS 的旧文件标记删（ERROR 只计量不删）
    let mut level_bytes = [0u64; 5];
    let mut keep = vec![true; alive.len()];
    for i in (0..alive.len()).rev() {
        let (_, _, level, size) = alive[i];
        let idx = level.map(|l| (l as usize).saturating_sub(1)).unwrap_or(2); // 旧格式归 INFO
        if idx == 0 {
            level_bytes[0] += size; // ERROR 计入总量，但子限额不删（软上限）
            continue;
        }
        if level_bytes[idx] + size > LEVEL_LIMITS[idx] {
            keep[i] = false;
        } else {
            level_bytes[idx] += size;
        }
    }
    // ③ 目录总限额：存活总量（今天 + 各级保留）超 dir_limit 从最旧删（ERROR 跳过）
    let mut kept = today_bytes + level_bytes.iter().sum::<u64>();
    for i in 0..alive.len() {
        if !keep[i] {
            delete.push(alive[i].0.to_string()); // ② 子限额删
            continue;
        }
        let (_, _, level, size) = alive[i];
        if kept > dir_limit && level != Some(1) {
            delete.push(alive[i].0.to_string()); // ③ 总量删
            kept -= size;
        }
    }
    delete
}

/// 轮转目标名：`{level}/nahida-{date}.{k}.log`，k 从 1 起递增避开已有文件。
/// 按类型分子文件夹（2026-10-14 用户裁定 D1）：级别入文件夹，文件名去 level 后缀。
fn rotated_path(dir: &Path, date: &str, level: u8) -> PathBuf {
    let sub = dir.join(level_suffix(level));
    let mut k = 1u32;
    loop {
        let cand = sub.join(format!("nahida-{date}.{k}.log"));
        if !cand.exists() {
            return cand;
        }
        k += 1;
    }
}

/// 遍历 logs_dir 下所有本工具日志文件（两层：`{level}/` 子文件夹 + 迁移期旧平铺），
/// 逐个回调 `(rel_path, date, level, seq, size)`。D1 分子文件夹后统一入口：
/// - 子文件夹（error/warn/info/debug）内文件 `nahida-{date}[.{N}].log`：level 从
///   文件夹名（文件名已去 level 后缀，parse_name 落 None 分支），date/seq 从文件名；
/// - 平铺文件（迁移期旧 `nahida-{date}.{level}.log` / `nahida-{date}.log`）：level/date/seq
///   全从文件名 parse_name。
///
/// rel_path 用 `/` 分隔（作 retention_plan 不透明标识 + `dir.join` 可解析）；非本工具
/// 命名（parse_name 失败）跳过——绝不误删用户文件。
fn for_each_log<F: FnMut(String, String, Option<u8>, u32, u64)>(mut f: F) {
    let Some(dir) = logs_dir() else { return };
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir {
            // 级别子文件夹：level 从文件夹名（非级别名的目录跳过——绝不误入）
            let Some(folder_lv) = level_of_suffix(&name) else { continue };
            let Ok(sub_rd) = std::fs::read_dir(e.path()) else { continue };
            for se in sub_rd.flatten() {
                let sname = se.file_name().to_string_lossy().into_owned();
                let Some((date, _, seq)) = parse_name(&sname) else { continue };
                let size = se.metadata().map(|m| m.len()).unwrap_or(0);
                f(format!("{name}/{sname}"), date, Some(folder_lv), seq, size);
            }
        } else {
            // 平铺文件（迁移期旧格式）：level 从文件名
            let Some((date, level, seq)) = parse_name(&name) else { continue };
            let size = e.metadata().map(|m| m.len()).unwrap_or(0);
            f(name, date, level, seq, size);
        }
    }
}

/// 目录存储治理（Step 9 + 分级保留）：按级差异化保留（ERROR 永久 / WARN 30 /
/// INFO 7 / DEBUG 1）+ 各级子限额 + 50MB 总上限；今天文件永不删。ERROR 累计超
/// 软上限时 WARN 留痕（永久保留不自动删，提示用户手动清除）。init + 跨天滚动调用。
fn cleanup_logs() {
    let Some(dir) = logs_dir() else { return };
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let today = format!("{:04}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay);
    // entries = (rel_path, 日期, 级别 None=旧平铺, 字节）——两层遍历（子文件夹 + 平铺）
    let mut entries: Vec<(String, String, Option<u8>, u64)> = Vec::new();
    for_each_log(|rel, date, level, _seq, size| {
        entries.push((rel, date, level, size));
    });
    // ERROR 软上限（spec §三②）：永久保留不因超量删，但累计超软上限 WARN 留痕
    let err_bytes: u64 = entries
        .iter()
        .filter(|(_, _, level, _)| *level == Some(1))
        .map(|(_, _, _, size)| *size)
        .sum();
    if err_bytes > LEVEL_LIMITS[0] {
        log_at(
            Level::Warn,
            format_args!(
                "[logger] ERROR 累计 {} KB 超软上限 {} KB（永久保留不自动删；如需清理用设置窗「清除日志」）",
                err_bytes / 1024,
                LEVEL_LIMITS[0] / 1024
            ),
        );
    }
    let plan = retention_plan(&entries, &today, KEEP_DAYS, DIR_LIMIT);
    if plan.is_empty() {
        return;
    }
    let mut freed: u64 = 0;
    let mut removed = 0usize;
    for name in &plan {
        let p = dir.join(name);
        if let Ok(md) = std::fs::metadata(&p) {
            freed += md.len();
        }
        if std::fs::remove_file(&p).is_ok() {
            removed += 1;
        }
    }
    log_at(
        Level::Warn,
        format_args!(
            "[logger] 存储治理：删除 {removed} 个旧日志（释放 {} KB；分级保留 ERROR永久·WARN30·INFO{KEEP_DAYS}·DEBUG1 天 / 总上限 {} MB）",
            freed / 1024,
            DIR_LIMIT / 1024 / 1024
        ),
    );
}

/// 行时间戳排序键（merge_logs 归并用）：prefix `[YYYY-MM-DD HH:MM:SS.mmm ...]`
/// 的时间戳段（1..24）——定宽零填充，字典序即时序，无需解析为 datetime。
/// 非标准前缀（无 `[` / 长度不足 / 分隔符错位）返回 None（归并时兜底追加末尾）。
fn line_ts_key(line: &str) -> Option<&str> {
    let b = line.as_bytes();
    if b.len() >= 24
        && b[0] == b'['
        && b[5] == b'-'
        && b[8] == b'-'
        && b[11] == b' '
        && b[14] == b':'
        && b[17] == b':'
        && b[20] == b'.'
    {
        Some(&line[1..24])
    } else {
        None
    }
}

/// 合并视图（spec 改动5）：读指定 date 的多个级别文件（含轮转 + 迁移期旧混写），
/// 按行前缀时间戳归并排序 → 恢复统一时间线文本（补足按级分文件的排查体验）。
/// levels 空 = 全部级别；否则只并入指定级别（旧混写 level=None 始终并入，迁移
/// 期不漏）。无时间戳的行兜底追加末尾（不丢）。只读工具，不触碰写出路径。
pub fn merge_logs(date: &str, levels: &[u8]) -> String {
    let Some(dir) = logs_dir() else { return String::new() };
    // 匹配文件（两层遍历；按 rel_path 排序 → 同刻行归并次序确定、可复现）
    let mut paths: Vec<PathBuf> = Vec::new();
    for_each_log(|rel, fdate, level, _seq, _size| {
        if fdate != date {
            return;
        }
        // levels 空 = 全部；旧混写（None）始终含；否则按级别过滤
        if !levels.is_empty() && !level.is_none_or(|l| levels.contains(&l)) {
            return;
        }
        paths.push(dir.join(&rel));
    });
    paths.sort();
    let mut keyed: Vec<(String, String)> = Vec::new(); // (时间戳键, 行)
    let mut tail: Vec<String> = Vec::new(); // 无时间戳行（兜底）
    for p in &paths {
        let Ok(bytes) = std::fs::read(p) else { continue };
        let content = String::from_utf8_lossy(&bytes);
        for line in content.lines() {
            if line.is_empty() {
                continue;
            }
            match line_ts_key(line) {
                Some(k) => keyed.push((k.to_string(), line.to_string())),
                None => tail.push(line.to_string()),
            }
        }
    }
    // 稳定排序：字典序即时序；同刻行保留文件收集序（sort_by 稳定）
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = String::new();
    for (_, l) in &keyed {
        out.push_str(l);
        out.push('\n');
    }
    // 无时间戳行兜底追加末尾（不丢）
    for l in &tail {
        out.push_str(l);
        out.push('\n');
    }
    out
}

/// 手动清除日志（spec 改动6）：按 scope 删除历史日志文件，返回删除数。
/// scope：`all`（全清含 ERROR）/ `debug`（仅 DEBUG）/ 其他（默认，清
/// WARN+INFO+DEBUG，**排除 ERROR** 故障证据）。**今天活动文件保留**——
/// write_loop 正持有其句柄，删除打开文件会致后续日志写入孤立 inode 不可见；
/// 今天文件本就小（日均 <1MB），跨天后自然纳入清理。只触碰 logs_dir（TRACE
/// 临时文件由 write_loop 退出自清，不在此列）。
pub fn clear_logs(scope: &str) -> usize {
    let Some(dir) = logs_dir() else { return 0 };
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let today = format!("{:04}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay);
    let want = |level: Option<u8>| -> bool {
        match scope {
            "all" => true,
            "debug" => level == Some(4),
            _ => matches!(level, Some(2) | Some(3) | Some(4)),
        }
    };
    // 先收集待删路径（两层遍历），再删——避免遍历 read_dir 时删文件（句柄/迭代失效）
    let mut targets: Vec<PathBuf> = Vec::new();
    for_each_log(|rel, date, level, _seq, _size| {
        if date == today || !want(level) {
            return;
        }
        targets.push(dir.join(&rel));
    });
    let mut removed = 0usize;
    for p in &targets {
        if std::fs::remove_file(p).is_ok() {
            removed += 1;
        }
    }
    log_at(
        Level::Info,
        format_args!("[logger] 手动清除日志（scope={scope}）：删除 {removed} 个历史文件（今天活动文件保留）"),
    );
    removed
}

/// 无阻塞日志（指定级别，可丢失）：限级过滤 → 入队即返回，队列满按级别计数丢弃。
/// **元数据在此处（调用方线程、事件发生时）采样**——时间戳/线程/单调耗时反映
/// 事件本身而非出队时刻，队列积压也不偏移。
///
/// Step 10 双通道路由：ERROR/WARN → 关键通道（满则同步写盘兑底，永不因主
/// 队列拥塞丢失）；INFO/DEBUG/TRACE → 主队列（保留现状：满则丢弃 + DROP 可见）。
/// 带稳定事件码的结构化日志：正文前缀 `[target][code]`，供日志/提示共用。
/// 不改变底层队列与格式；高频路径仍用普通 nlog!。
pub fn log_event(
    level: Level,
    target: &str,
    code: &str,
    args: std::fmt::Arguments<'_>,
) {
    let line = format!("[{target}][{code}] {args}");
    log_at(level, format_args!("{line}"));
}

pub fn log_at(level: Level, args: std::fmt::Arguments<'_>) {
    // 健康指标 3 采样（Step 11）：全路径测时（守卫随函数返回自动 drop 统计，
    // 含限级过滤早退）。QPC 两次 + 原子 ~100ns，热路径可接受。
    let _ct = CallTiming(Instant::now());
    let lv = level as u8;
    if lv > MIN_LEVEL.load(Ordering::Relaxed) {
        return; // 低于最小级别：不入队（默认滤掉 Debug/Trace 刷屏）
    }
    let Some(tx) = TX.get() else {
        return; // 未初始化（init 前）：静默丢弃
    };
    let meta = sample_meta(lv);
    let payload = args.to_string().into_boxed_str();
    if lv <= Level::Warn as u8 {
        enqueue_critical(tx, meta, payload, lv);
        return;
    }
    match tx.try_send((meta, payload)) {
        Ok(()) => {
            PENDING.fetch_add(1, Ordering::Relaxed);
        }
        Err(TrySendError::Full(_)) => {
            DROP[lv as usize].fetch_add(1, Ordering::Relaxed);
            DROP_TOTAL[lv as usize].fetch_add(1, Ordering::Relaxed);
        }
        Err(TrySendError::Disconnected(_)) => {}
    }
}

/// 日志调用耗时采样守卫（健康指标 3）：Drop 时并入总和/峰值/次数原子
/// ——log_at 全路径覆盖（含早退 return）。
struct CallTiming(Instant);
impl Drop for CallTiming {
    fn drop(&mut self) {
        let ns = self.0.elapsed().as_nanos() as u64;
        CALL_SUM_NANOS.fetch_add(ns, Ordering::Relaxed);
        CALL_MAX_NANOS.fetch_max(ns, Ordering::Relaxed);
        CALL_COUNT.fetch_add(1, Ordering::Relaxed);
    }
}

/// 事件元数据采样（调用方线程、事件发生时；与 log_at 同语义）。
fn sample_meta(level: u8) -> Meta {
    Meta {
        level,
        key: level <= Level::Warn as u8,
        tid: unsafe { windows::Win32::System::Threading::GetCurrentThreadId() },
        mono_ms: START
            .get()
            .map(|s| s.elapsed().as_millis() as u64)
            .unwrap_or(0),
        st: unsafe { windows::Win32::System::SystemInformation::GetLocalTime() },
    }
}

/// 关键通道投递（Step 10，纯逻辑可单测）：满 → 同步写盘（关键日志率极低，
/// 几乎不触发）；磁盘故障 → stderr 降级；双故障 → 诚实丢失（DROP 计数留痕）。
/// 通道断开（writer 已退）→ 退主队列兑底。
fn enqueue_critical(
    fallback_tx: &SyncSender<(Meta, Box<str>)>,
    meta: Meta,
    payload: Box<str>,
    lv: u8,
) {
    if let Some(crit_tx) = CRIT_TX.get() {
        match crit_tx.try_send((meta, payload)) {
            Ok(()) => {
                CRIT_PENDING.fetch_add(1, Ordering::Relaxed);
                return;
            }
            Err(TrySendError::Full(_)) => {
                // 不变量（2026-11-30）：**日志调用永不阻塞**。旧实现满→同步写盘，
                // 把调用方（热键/消息线程/主线程）挂到磁盘 IO 上——这正是
                // health「调用峰值 >1ms」告警的根因，限时清理永远治不好。
                // 满 = writer 已卡住；此时唯一正确动作是丢弃并计数（可见降级），
                // 而不是让调用方去替 writer 写盘。
                CRIT_FULL_DROPS.fetch_add(1, Ordering::Relaxed);
                DROP[lv as usize].fetch_add(1, Ordering::Relaxed);
                return;
            }
            Err(TrySendError::Disconnected((m, line))) => {
                // 关键通道断开（writer 已退）：退主队列兑底
                match fallback_tx.try_send((m, line)) {
                    Ok(()) => {
                        PENDING.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(TrySendError::Full(_)) => {
                        // 主队列满丢弃：DROP_TOTAL 同步累计（健康指标 ② 差分源一致）
                        DROP[lv as usize].fetch_add(1, Ordering::Relaxed);
                        DROP_TOTAL[lv as usize].fetch_add(1, Ordering::Relaxed);
                    }
                    Err(TrySendError::Disconnected(_)) => {}
                }
                return;
            }
        }
    }
    // 关键通道未初始化（init 前）：退主队列兑底
    match fallback_tx.try_send((meta, payload)) {
        Ok(()) => {
            PENDING.fetch_add(1, Ordering::Relaxed);
        }
        Err(TrySendError::Full(_)) => {
            // 主队列满丢弃：DROP_TOTAL 同步累计（与 log_at 主队列路径一致）
            DROP[lv as usize].fetch_add(1, Ordering::Relaxed);
            DROP_TOTAL[lv as usize].fetch_add(1, Ordering::Relaxed);
        }
        Err(TrySendError::Disconnected(_)) => {}
    }
}

/// 同步写盘核心（可注入 dir，供测试隔离）：直接构造当级文件路径 append + flush
/// （分级保留 spec 方案 A：`nahida-{date}.{level}.log`）。不依赖 write_loop 状态
/// ——关键通道满兜底、崩溃取证均可用。写成功返回 true。
fn sync_write_to(dir: &Path, meta: &Meta, line: &str) -> bool {
    let (date, stamp) = fmt_st(&meta.st);
    // 按类型分子文件夹（2026-10-14 用户裁定 D1）：{level}/nahida-{date}.log。
    // 关键通道满/panic 同步写盘仅 ≤Warn，子文件夹不存在则建（create_dir_all）。
    let sub = dir.join(level_suffix(meta.level));
    if std::fs::create_dir_all(&sub).is_err() {
        return false;
    }
    let p = sub.join(format!("nahida-{date}.log"));
    let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&p) else {
        return false;
    };
    let prefix = format!(
        "[{stamp} +{}ms t{} {} {}]",
        meta.mono_ms,
        meta.tid,
        tag_of(meta.level),
        id_part_str()
    );
    let text = format!("{prefix} {}", single_line(line));
    writeln!(f, "{text}").is_ok() && f.flush().is_ok()
}

/// 关键通道满时的同步写盘兜底（Step 10）：调用方线程直接写 logs_dir 下当级文件
/// （绕过异步队列，与 panic hook 同哲学）。目录不可用/写失败返回 false（降级 stderr）。
/// L1 测试隔离（2026-10-20）：sync_write_critical 的目录 override——生产态 None
/// （走 logs_dir），单测注入 tmp dir 避免污染真实 logs/error/。恢复「sync 路径可
/// 注入」能力（FILE_PATH 移除后丧失·导致 critical_channel_full 单测写真实文件·
/// 且还原路径用平铺旧格式与 D1 子文件夹格式不匹配→还原失效→测试文案残留）。
#[cfg(test)]
static SYNC_DIR_OVERRIDE: std::sync::Mutex<Option<std::path::PathBuf>> =
    std::sync::Mutex::new(None);

/// SYNC_DIR_OVERRIDE 的 RAII 守卫（L1·assert 失败 panic 也还原全局态·防污染后续测试）。
#[cfg(test)]
struct SyncDirGuard;
#[cfg(test)]
impl Drop for SyncDirGuard {
    fn drop(&mut self) {
        *SYNC_DIR_OVERRIDE.lock().unwrap() = None;
    }
}

fn sync_write_critical(meta: &Meta, line: &str) -> bool {
    // L1 测试隔离：测试态优先用注入的 tmp dir（不碰真实 logs）。
    #[cfg(test)]
    if let Some(dir) = SYNC_DIR_OVERRIDE.lock().unwrap().clone() {
        return sync_write_to(&dir, meta, line);
    }
    let Some(dir) = logs_dir() else { return false };
    sync_write_to(&dir, meta, line)
}

/// 行前缀的 ID 段（进程）：write_loop / panic_flush / 同步写盘三处
/// 格式化复用。
fn id_part_str() -> String {
    PROCESS_ID.get().map(|s| s.as_str()).unwrap_or("p-????").to_string()
}

/// 无阻塞日志（INFO 级；向后兼容既有 `nlog!` 全量调用点）。
pub fn log(args: std::fmt::Arguments<'_>) {
    log_at(Level::Info, args);
}

/// 关键 INFO：语义仍是 INFO 级（颜色/级别不变），但**走关键通道**，
/// 保证"启动 / 会话边界 / 链路就绪"这类开发必须看见的行在终端不丢。
///
/// 背景（2026-12-06）：终端 = 文件主路 + 有界 stdout 镜像；主队列 INFO 在
/// 终端管道慢时整批丢弃（文件仍有）。关键通道只承载 ERROR/WARN，容量 512、
/// 速率极低；把个位数的生命周期行放进去不构成压力。
pub fn log_key(args: std::fmt::Arguments<'_>) {
    let _ct = CallTiming(Instant::now());
    let lv = Level::Info as u8;
    if lv > MIN_LEVEL.load(Ordering::Relaxed) {
        return;
    }
    let Some(tx) = TX.get() else {
        return;
    };
    let mut meta = sample_meta(lv);
    meta.key = true; // 关键 INFO：终端必须可见
    let payload = args.to_string().into_boxed_str();
    enqueue_critical(tx, meta, payload, lv);
}

/// 无阻塞日志宏（`nlog!("...", args)` = INFO 级）：所有主线程/输入路径日志统一
/// 走这里。队列满时按级别计数丢弃——与 `println!` 的差异是**永不阻塞调用方**。
#[macro_export]
macro_rules! nlog {
    ($($arg:tt)*) => {
        $crate::logger::log(format_args!($($arg)*))
    };
}

/// 关键 INFO：走关键通道（终端可见性有保障），用于启动/会话边界/就绪这类
/// 开发需要稳定看到的少量生命周期行。
#[macro_export]
macro_rules! nlog_key {
    ($($arg:tt)*) => {
        $crate::logger::log_key(format_args!($($arg)*))
    };
}

/// ERROR 级：功能失效/崩溃/数据丢失等必须归因的严重问题。
#[macro_export]
macro_rules! nlog_err {
    ($($arg:tt)*) => {
        $crate::logger::log_at($crate::logger::Level::Error, format_args!($($arg)*))
    };
}

/// WARN 级：降级/兜底/异常但功能未失效（回退、丢帧、低置信、超限）。
#[macro_export]
macro_rules! nlog_warn {
    ($($arg:tt)*) => {
        $crate::logger::log_at($crate::logger::Level::Warn, format_args!($($arg)*))
    };
}

/// DEBUG 级：逐拍/逐帧细粒度追踪（默认滤除，NAHIDA_LOG=debug 放行）。
#[macro_export]
macro_rules! nlog_debug {
    ($($arg:tt)*) => {
        $crate::logger::log_at($crate::logger::Level::Debug, format_args!($($arg)*))
    };
}

/// 带事件码的结构化日志：`[target][code]`，与用户提示共享 code。
#[macro_export]
macro_rules! nlog_event {
    ($level:ident, $target:literal, $code:literal, $($arg:tt)*) => {
        $crate::logger::log_event(
            $crate::logger::Level::$level,
            $target,
            $code,
            format_args!($($arg)*),
        )
    };
}

/// `log` 库全局日志器（r15 可归因性兜底）：wry/tauri 内部错误只走
/// `log::error!`——无日志器时静默吞掉（设置窗建窗失败长期无迹可查的元凶）。
/// 注册后所有 log 库输出按级别路由进本项目日志通道（文件 + stdout，与 nlog 同路）。
struct LogCrateLogger;

impl ::log::Log for LogCrateLogger {
    fn enabled(&self, md: &::log::Metadata) -> bool {
        // 独立限级（Step 8 B4）：第三方按 NAHIDA_LOG_LIBS 过滤（缺省 WARN），
        // 与项目 NAHIDA_LOG 闸门分离——深调开闸不放大第三方 Debug/Trace 噪声；
        // 格式化前短路，滤除零成本。
        (md.level() as u8) <= LIBS_MIN_LEVEL.load(Ordering::Relaxed)
    }
    fn log(&self, record: &::log::Record) {
        let level = match record.level() {
            ::log::Level::Error => Level::Error,
            ::log::Level::Warn => Level::Warn,
            ::log::Level::Info => Level::Info,
            ::log::Level::Debug => Level::Debug,
            ::log::Level::Trace => Level::Trace,
        };
        log_at(
            level,
            format_args!("[{}] {}: {}", record.level(), record.target(), record.args()),
        );
    }
    fn flush(&self) {}
}

static LOG_CRATE_LOGGER: LogCrateLogger = LogCrateLogger;

/// 短 ID 生成（4 位十六进制）：会话/进程标识用（日志 Step 6）——只需同文件内
/// 可区分（时间戳共同定位），碰撞概率无关紧要。xorshift 打散 subsec_nanos
/// 低熵位（低 8 位常为 0/重复，直接取会产生大量相同 ID）。
pub fn gen_short_id() -> u32 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let mut x = nanos.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    (x & 0xFFFF) as u32
}

/// panic hook（日志 Step 4）：崩溃现场**同步写盘**（绕过异步队列）+ 排干在途
/// 日志。在 panic 线程执行——不依赖任何可能已中毒的异步路径：文件直接
/// append + flush（FILE_PATH 由写出线程维护，读时防中毒锁）。排干最多等
/// 500ms（panic 前的事件全部落盘），随后放行默认 panic 行为。
pub fn panic_flush(info: &std::panic::PanicHookInfo<'_>) {
    let loc = info
        .location()
        .map(|l| format!("{}:{}", l.file(), l.line()))
        .unwrap_or_else(|| "未知位置".into());
    let payload = info.payload();
    let msg_raw = if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "非字符串 panic（Box<dyn Any> 载荷）".into()
    };
    // 压单行（Step 8 B2 / V6）：panic 载荷可能含换行——落盘换 `\n`，stderr 保留原样
    let msg = single_line(&msg_raw);
    // 直接构造 error.log 路径（分级保留 spec 方案 A）：panic = ERROR 级，不依赖
    // FILE_PATH/write_loop 状态——崩溃取证绝不断（即使 write_loop 未起/ERROR 文件
    // 尚未懒打开，也能同步 append）。
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let (date, stamp) = fmt_st(&st);
    if let Some(dir) = logs_dir() {
        let p = dir.join(format!("nahida-{date}.error.log"));
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&p) {
            let mono_ms = START
                .get()
                .map(|s| s.elapsed().as_millis() as u64)
                .unwrap_or(0);
            let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
            let _ = writeln!(
                f,
                "[{stamp} +{mono_ms}ms t{tid} ERROR {}] [PANIC] {msg} @ {loc}",
                id_part_str()
            );
            let _ = f.flush();
        }
    }
    // 终端即时可见（dev 调试）；写失败静默（panic 路径自身绝不 panic）
    let _ = writeln!(std::io::stderr().lock(), "[PANIC] {msg_raw} @ {loc}");
    // 排干在途日志（主队列 + 关键通道）：panic 前的事件全部落盘后，才放行
    // 默认 panic 行为
    for _ in 0..50 {
        if PENDING.load(Ordering::Acquire) == 0 && CRIT_PENDING.load(Ordering::Acquire) == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// 安装 log 库日志器（run() 内调用一次；重复调用幂等——set_logger 失败即
/// 已安装，静默忽略）。任何线程 log 调用均不阻塞（走无阻塞队列）。
pub fn init_log_crate() {
    let _ = ::log::set_logger(&LOG_CRATE_LOGGER);
    ::log::set_max_level(::log::LevelFilter::Trace);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_line_flattens_newlines() {
        assert_eq!(single_line("a\nb\rc"), "a\\nb\\nc");
        assert_eq!(single_line("multi\nline\r\nend"), "multi\\nline\\n\\nend");
        // 无换行零拷贝（内容不变）
        assert_eq!(single_line("plain"), "plain");
    }

    #[test]
    fn parse_name_base_and_rotated() {
        // 旧平铺格式（level=None）：迁移期兼容，按 INFO 保留期自然过期
        assert_eq!(
            parse_name("nahida-2026-09-28.log"),
            Some(("2026-09-28".to_string(), None, u32::MAX))
        );
        assert_eq!(
            parse_name("nahida-2026-09-28.2.log"),
            Some(("2026-09-28".to_string(), None, 2))
        );
        // 新分级格式（spec 方案 A）：nahida-{date}.{level}[.{N}].log
        assert_eq!(
            parse_name("nahida-2026-09-28.info.log"),
            Some(("2026-09-28".to_string(), Some(3), u32::MAX))
        );
        assert_eq!(
            parse_name("nahida-2026-09-28.error.1.log"),
            Some(("2026-09-28".to_string(), Some(1), 1))
        );
        assert_eq!(
            parse_name("nahida-2026-09-28.warn.log"),
            Some(("2026-09-28".to_string(), Some(2), u32::MAX))
        );
        // 非本工具命名/非标准日期 → None（清理绝不误删）
        assert_eq!(parse_name("other.log"), None);
        assert_eq!(parse_name("nahida-backup.log"), None);
        assert_eq!(parse_name("nahida-2026-9-28.log"), None);
        assert_eq!(parse_name("nahida-2026-09-28.log.1"), None);
        // 级别名后再跟非数字 → None（新轮转序号必须数字）
        assert_eq!(parse_name("nahida-2026-09-28.info.x.log"), None);
    }

    #[test]
    fn line_ts_key_extracts_fixed_width_stamp() {
        // 标准前缀 `[YYYY-MM-DD HH:MM:SS.mmm ...]` → 时间戳段（1..24）
        assert_eq!(
            line_ts_key("[2026-10-14 15:30:45.123 +7ms t1234 INFO  p-abcd] msg"),
            Some("2026-10-14 15:30:45.123")
        );
        // 定宽零填充 → 字典序即时序（merge_logs 归并正确性核心）
        assert!(
            line_ts_key("[2026-10-14 09:00:00.000 +0ms t1 INFO  p-1] a").unwrap()
                < line_ts_key("[2026-10-14 15:30:45.123 +0ms t1 INFO  p-1] b").unwrap()
        );
        // 跨天：日期段主导排序
        assert!(
            line_ts_key("[2026-10-13 23:59:59.999 +0ms t1 INFO  p-1] a").unwrap()
                < line_ts_key("[2026-10-14 00:00:00.000 +0ms t1 INFO  p-1] b").unwrap()
        );
        // 非标准前缀（无 `[` / 长度不足 / 空）→ None（归并兜底追加末尾）
        assert_eq!(line_ts_key("plain line without prefix"), None);
        assert_eq!(line_ts_key("[short]"), None);
        assert_eq!(line_ts_key(""), None);
    }

    #[test]
    fn days_since_epoch_known_dates() {
        // 2026-09-29 与 2026-09-21 相差 8 天；2026-09-29 与 2026-09-23 相差 6 天
        let a = days_since_epoch(2026, 9, 29);
        assert_eq!(a - days_since_epoch(2026, 9, 21), 8);
        assert_eq!(a - days_since_epoch(2026, 9, 23), 6);
        // 跨年：2026-01-01 与 2025-12-31 相差 1 天
        let b = days_since_epoch(2026, 1, 1);
        assert_eq!(b - days_since_epoch(2025, 12, 31), 1);
        // 闰年：2028-03-01 与 2028-02-28 相差 2 天（2028 为闰年）
        let c = days_since_epoch(2028, 3, 1);
        assert_eq!(c - days_since_epoch(2028, 2, 28), 2);
    }

    #[test]
    fn retention_deletes_expired_first() {
        // 8 天前文件超保留期（今天 + 前 6 天 = 7 天窗口）；6 天前文件保留
        // （旧平铺格式 level=None，按 INFO 保留期 7 天）
        let entries = vec![
            ("nahida-2026-09-21.log".to_string(), "2026-09-21".to_string(), None, 1_000_000),
            ("nahida-2026-09-23.log".to_string(), "2026-09-23".to_string(), None, 1_000_000),
            ("nahida-2026-09-29.log".to_string(), "2026-09-29".to_string(), None, 500_000),
        ];
        let plan = retention_plan(&entries, "2026-09-29", 7, 50 * 1024 * 1024);
        assert_eq!(plan, vec!["nahida-2026-09-21.log".to_string()]);
    }

    #[test]
    fn retention_caps_dir_total() {
        // 总量超限额：超期删完后仍超 → 从最旧（非今天）删起，直到回限额内
        let entries = vec![
            ("nahida-2026-09-22.log".to_string(), "2026-09-22".to_string(), None, 30),
            ("nahida-2026-09-28.log".to_string(), "2026-09-28".to_string(), None, 30),
            ("nahida-2026-09-29.log".to_string(), "2026-09-29".to_string(), None, 30),
        ];
        // 限额 60：09-22 超期删除后总量恰好 60 → 不再删
        let plan = retention_plan(&entries, "2026-09-29", 7, 60);
        assert_eq!(plan, vec!["nahida-2026-09-22.log".to_string()]);
        // 限额 50：09-22 超期 + 09-28 最旧兜底
        let plan2 = retention_plan(&entries, "2026-09-29", 7, 50);
        assert_eq!(
            plan2,
            vec![
                "nahida-2026-09-22.log".to_string(),
                "nahida-2026-09-28.log".to_string()
            ]
        );
    }

    #[test]
    fn retention_keeps_today_always() {
        // 今天文件再大也不删（当日证据神圣不可侵犯）：超限额只删旧文件
        let entries = vec![
            ("nahida-2026-09-29.log".to_string(), "2026-09-29".to_string(), None, 100),
            ("nahida-2026-09-28.log".to_string(), "2026-09-28".to_string(), None, 10),
        ];
        let plan = retention_plan(&entries, "2026-09-29", 7, 50);
        assert_eq!(plan, vec!["nahida-2026-09-28.log".to_string()]);
    }

    #[test]
    fn retention_deletes_oldest_rotated_first() {
        // 同日轮转文件按序号从旧到新删（.1 在 .2 前；基文件 seq=MAX 视为最新）
        let entries = vec![
            ("nahida-2026-09-28.2.log".to_string(), "2026-09-28".to_string(), None, 10),
            ("nahida-2026-09-28.log".to_string(), "2026-09-28".to_string(), None, 10),
            ("nahida-2026-09-28.1.log".to_string(), "2026-09-28".to_string(), None, 10),
        ];
        let plan = retention_plan(&entries, "2026-09-29", 7, 25);
        assert_eq!(plan, vec!["nahida-2026-09-28.1.log".to_string()]);
    }

    #[test]
    fn judge_beat_two_misses_then_died_once_then_revived() {
        // 缺口 5 死检纯函数：连续 2 拍无更新（>20s）→ 首次死亡返回 "died"；
        // 后续继续无更新不再重复报；心跳恢复 → "revived" 并复位。
        let mut miss = 0u32;
        let mut was_dead = false;
        // 第一拍无更新：miss=1，未达阈值
        assert_eq!(judge_beat(100, 100, &mut miss, &mut was_dead), None);
        assert_eq!(miss, 1);
        // 第二拍仍无更新：miss=2 → 判死（只报一次）
        assert_eq!(judge_beat(100, 100, &mut miss, &mut was_dead), Some("died"));
        assert!(was_dead);
        // 死亡后继续无更新：不重复报 died
        assert_eq!(judge_beat(100, 100, &mut miss, &mut was_dead), None);
        // 心跳恢复：revived + 复位（miss 清零、was_dead 清除）
        assert_eq!(judge_beat(200, 100, &mut miss, &mut was_dead), Some("revived"));
        assert_eq!(miss, 0);
        assert!(!was_dead);
        // 恢复后再次连续无更新：重新走完整判死周期
        assert_eq!(judge_beat(200, 200, &mut miss, &mut was_dead), None);
        assert_eq!(judge_beat(200, 200, &mut miss, &mut was_dead), Some("died"));
    }

    #[test]
    fn judge_beat_interleaved_update_never_dies() {
        // 每拍都有更新（哪怕值相同周期的错开）：永不判死
        let mut miss = 0u32;
        let mut was_dead = false;
        assert_eq!(judge_beat(100, 0, &mut miss, &mut was_dead), None);
        assert_eq!(judge_beat(200, 100, &mut miss, &mut was_dead), None);
        assert_eq!(judge_beat(300, 200, &mut miss, &mut was_dead), None);
        assert_eq!(miss, 0);
        assert!(!was_dead);
    }

    #[test]
    fn judge_beat_zero_initial_never_heartbeat_counts_as_miss() {
        // 启动后从未心跳（b==last==0）：同样按 miss 累计判死（从未心跳 = 死）
        let mut miss = 0u32;
        let mut was_dead = false;
        assert_eq!(judge_beat(0, 0, &mut miss, &mut was_dead), None);
        assert_eq!(judge_beat(0, 0, &mut miss, &mut was_dead), Some("died"));
    }

    #[test]
    fn critical_channel_full_drops_without_blocking() {
        // 不变量（2026-11-30）：关键通道满 → **丢弃 + 计数**，绝不同步写盘、
        // 绝不让调用方阻塞。旧实现「满 → 同步写盘」已删除（它正是日志调用
        // 峰值告警的根因）。
        let _guard = SyncDirGuard;
        let tmp_dir = std::env::temp_dir()
            .join(format!("nahida-critchannel-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).expect("测试目录应可创建");
        *SYNC_DIR_OVERRIDE.lock().unwrap() = Some(tmp_dir.clone());

        let (crit_tx, _crit_rx) = mpsc::sync_channel::<(Meta, Box<str>)>(1);
        let _ = CRIT_TX.set(crit_tx);
        let (fb_tx, fb_rx) = mpsc::sync_channel::<(Meta, Box<str>)>(8);
        let meta = sample_meta(Level::Error as u8);
        let pending_before = CRIT_PENDING.load(Ordering::Relaxed);
        let drops_before = CRIT_FULL_DROPS.load(Ordering::Relaxed);

        // 第一条：入关键通道（容量 1，成功）
        enqueue_critical(
            &fb_tx,
            meta,
            "第一条关键告警".to_string().into_boxed_str(),
            Level::Error as u8,
        );
        assert_eq!(
            CRIT_PENDING.load(Ordering::Relaxed),
            pending_before + 1,
            "容量内应正常入队"
        );
        // 第二条：通道满 → 丢弃 + 计数（不写盘、不退主队列、不阻塞）
        enqueue_critical(
            &fb_tx,
            meta,
            "第二条关键告警（满则丢弃）".to_string().into_boxed_str(),
            Level::Error as u8,
        );
        assert!(fb_rx.try_recv().is_err(), "满时不应退主队列");
        assert_eq!(
            CRIT_FULL_DROPS.load(Ordering::Relaxed),
            drops_before + 1,
            "满应计入丢弃计数"
        );
        let (date, _) = fmt_st(&meta.st);
        let err_file = tmp_dir.join("error").join(format!("nahida-{date}.log"));
        assert!(!err_file.exists(), "满时不得同步写盘");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
    #[test]
    fn sync_write_to_leveled_file() {
        // 分级保留 spec 方案 A + D1 按类型分文件夹：sync_write_to 构造 {level}/nahida-{date}.log。
        // 用 tmp 目录隔离（不污染真实 logs）；验证按级路由 + 内容。
        let tmp_dir =
            std::env::temp_dir().join(format!("nahida-syncwrite-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        std::fs::create_dir_all(&tmp_dir).expect("测试目录应可创建");
        // ERROR 级 → error/nahida-{date}.log
        let meta_err = sample_meta(Level::Error as u8);
        assert!(sync_write_to(&tmp_dir, &meta_err, "崩溃现场关键证词"));
        let (date, _) = fmt_st(&meta_err.st);
        let err_file = tmp_dir.join("error").join(format!("nahida-{date}.log"));
        let content = std::fs::read_to_string(&err_file).expect("应产出 error/ 子文件夹分级日志");
        assert!(content.contains("ERROR"), "行应带级别标签：{content}");
        assert!(content.contains("崩溃现场关键证词"), "行应含正文：{content}");
        // WARN 级 → 独立 warn/nahida-{date}.log（验证按级路由，不混写）
        let meta_warn = sample_meta(Level::Warn as u8);
        assert!(sync_write_to(&tmp_dir, &meta_warn, "降级告警"));
        let warn_file = tmp_dir.join("warn").join(format!("nahida-{date}.log"));
        assert!(warn_file.exists(), "WARN 应写到独立 warn/ 子文件夹");
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
    
    #[test]
    fn retention_level_differentiated() {
        // 分级保留核心：ERROR 永久（30 天前也不删）/ DEBUG 1 天（2 天前即删）/
        // WARN 30 天（保留）/ INFO 7 天（8 天前删）——同日期不同级别差异化。
        let entries = vec![
            // 30 天前：ERROR 永久保留，INFO/DEBUG 均超各自保留期
            ("nahida-2026-08-30.error.log".to_string(), "2026-08-30".to_string(), Some(1), 100),
            ("nahida-2026-08-30.info.log".to_string(), "2026-08-30".to_string(), Some(3), 100),
            ("nahida-2026-08-30.debug.log".to_string(), "2026-08-30".to_string(), Some(4), 100),
            // 5 天前：WARN(30天)保留、INFO(7天)保留、DEBUG(1天)删
            ("nahida-2026-09-24.warn.log".to_string(), "2026-09-24".to_string(), Some(2), 100),
            ("nahida-2026-09-24.info.log".to_string(), "2026-09-24".to_string(), Some(3), 100),
            ("nahida-2026-09-24.debug.log".to_string(), "2026-09-24".to_string(), Some(4), 100),
        ];
        let plan = retention_plan(&entries, "2026-09-29", 7, 50 * 1024 * 1024);
        // 应删：08-30 的 info/debug（超期）+ 09-24 的 debug（超 1 天）
        assert!(plan.contains(&"nahida-2026-08-30.info.log".to_string()));
        assert!(plan.contains(&"nahida-2026-08-30.debug.log".to_string()));
        assert!(plan.contains(&"nahida-2026-09-24.debug.log".to_string()));
        // 应留：08-30 error（永久）+ 09-24 warn/info（未超期）
        assert!(!plan.contains(&"nahida-2026-08-30.error.log".to_string()), "ERROR 永久不删");
        assert!(!plan.contains(&"nahida-2026-09-24.warn.log".to_string()), "WARN 30 天内保留");
        assert!(!plan.contains(&"nahida-2026-09-24.info.log".to_string()), "INFO 7 天内保留");
    }
}
