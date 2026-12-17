//! 设置持久化（2026-09-02 设置重写；2026-09-01 对齐文档 v12.4 第六部分）：
//! 三标签页七项设置全部真实生效、改即落盘。
//!
//! 存储位置 `%APPDATA%\com.nanashot.screenshot\settings.json`（serde_json；
//! APPDATA 不可用时回退系统临时目录，降级可观测）。加载失败/字段非法
//! 回退默认值（默认值 = 文档第六部分口径：Shift+F1、图片目录、16-bit、
//! 两者输出、不含光标、无延迟、面板保持、{日期}_{时间}_{序号}）——
//! 配置坏文件不得拖垮启动（降级必须可观测铁律）。
//!
//! 设计克制（用户要求「设置项克制、每项都真实生效」——铁律 4：
//! UI 与功能一一对应，禁止空壳占位）：
//! - 热键：A-Z / 0-9 / F1-F12 主键 + Ctrl/Alt/Shift 组合（录制时过滤，见前端）
//! - 保存目录：空串 = 默认 `%USERPROFILE%\Pictures\Screenshots`
//! - PNG 色深：16（默认，高光渐变平滑）/ 8（体积更小）
//! - HDR 输出模式：两者（默认）/ 仅SDR / 仅HDR（文档 §3.3/第六部分）
//! - 包含鼠标指针：默认关（ShareX/Win11 默认语义）
//! - 截图完成后：保持面板打开（默认）/ 自动关闭
//! - 文件名模板：{日期}{时间}{年}{月}{日}{时}{分}{秒}{应用名}{窗口标题}{显示器名}{序号}
//! - 色调映射模式：枚举四档自动/明亮/自然/自定义，默认自动；四档 UI 已恢复
//!   （2026-10 用户反馈「怎么只有自动」；历史：2026-09-02 曾恢复四档，后收敛回
//!   裁定#6「仅自动」隐藏其余档，本次按用户反馈再恢复——后端枚举与实现一直保留）
//! - EV 曝光补偿：-2.0~+2.0（步长 0.5），后端仅自定义档生效（明亮档内部固定
//!   +1.0）；UI 在色调映射选自定义档时显示滑杆
//! - 对比度 0~3、饱和度 0~2（步长 0.05，1.0 = 无调整），仅自定义档生效（尾段线性
//!   pivot + luma-mix，查证门⑤ 2026-10-19 裁定）；UI 同 EV 在自定义档显示滑杆

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::core::hdr::tonemap::ToneAdj;

/// HDR 保存格式多选（批10，2026-10-07 输出标签页「HDR 保存」多选，至少一项）：
/// - png：色调映射后 SDR PNG（随 png_depth）；
/// - jxr：Windows 原生 HDR 存档（WIC FP16，不径色调映射）；
/// - tiff：跨平台 HDR 交换/编辑（scRGB IEEEFP，位深随 tiff_depth；与 JXR 互补
///   非重叠——JXR=Windows 原生、TIFF=跨平台）。默认 PNG+JXR（用户裁定：TIFF
///   默认不勾，f32 体积太大）。
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub struct HdrFormats {
    pub png: bool,
    pub jxr: bool,
    pub tiff: bool,
}

impl Default for HdrFormats {
    fn default() -> Self {
        Self {
            png: true,
            jxr: true,
            tiff: false,
        }
    }
}

impl HdrFormats {
    /// 是否至少勾选一项（update 钳位依据；全 false 钳回默认）。
    pub fn any(&self) -> bool {
        self.png || self.jxr || self.tiff
    }
}

/// TIFF 位深（批10，2026-10-07；仅 TIFF 勾选时在 UI 显示的二级项）：
/// f32（默认，通用性最强、体积最大）/ f16（IEEEFP 半精度，体积减半，
/// 精度对截图存档仍绰绰有余）。
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub enum TiffDepth {
    #[default]
    F32,
    F16,
}

/// 色调映射模式（文档 v12.4 第六部分「输出标签页」：自动/明亮/自然/自定义，
/// 默认自动）。四档 UI 已恢复（2026-10 用户反馈；历史：2026-09-02 恢复四档、
/// 后收敛回裁定#6 隐藏其余档，本次再恢复——枚举与实现全程保留未删）。
/// 语义定义（tonemap.rs build_inv_map）：
/// - 自动：内容识别（PureSdr 直通 / HDR 统一 INV），EV 0
/// - 明亮：内容识别 + 曝光 +1.0 EV（预设提亮，暗部细节增强）
/// - 自然：G3 曲线（G4 幂肩 + Mantiuk 色度校正 + 白热化暖化 + 软剪，POC #70/#72 定稿）
/// - 自定义：内容识别 + 用户自选 EV（-2.0~+2.0，步长 0.5）+ 对比度/饱和度
///   （0~3/0~2，步长 0.05，尾段线性变换 T(x)=A·x+B·luma+b——见 tonemap.rs cs_ab）
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub enum ToneMapping {
    #[default]
    Auto,
    Bright,
    Natural,
    Custom,
}

impl ToneMapping {
    /// 档位中文名（前端展示 / 日志共用）。
    pub fn desc(&self) -> &'static str {
        match self {
            ToneMapping::Auto => "自动",
            ToneMapping::Bright => "明亮",
            ToneMapping::Natural => "自然",
            ToneMapping::Custom => "自定义",
        }
    }
}

/// INV 名单名称条目（v9.0 双管线收敛 2026-10-21）：白名单/不映射名单/候选
/// 清单统一二态条目（旧 InvSub 细分 AHDR/THDR 已删——处理层双管线收敛后细分
/// 无消费方）。exe 为匹配键（真实 exe 文件名，运行时进程识别
/// window_process_name 同口径），alias 为显示别名（None=未改名，UI 显示 exe）
/// ——匹配恒用 exe，别名纯展示。
#[derive(Serialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub struct InvName {
    pub exe: String,
    pub alias: Option<String>,
}

impl<'de> serde::Deserialize<'de> for InvName {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        // 兼容旧配置：黑名单/候选旧格式为纯字符串数组（"微信"），新格式为对象。
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Str(String),
            Obj {
                exe: String,
                #[serde(default)]
                alias: Option<String>,
            },
        }
        match Repr::deserialize(deserializer)? {
            Repr::Str(exe) => Ok(InvName { exe, alias: None }),
            Repr::Obj { exe, alias } => Ok(InvName { exe, alias }),
        }
    }
}

/// 用户设置（七项，全部真实生效）。字段全部 camelCase（前端 invoke 契约）。
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// 全局热键字符串（"Shift+F1" / "Ctrl+Alt+A" / "F5"）——hotkey_win::parse 解析
    pub hotkey: String,
    /// 连拍独立热键（连拍全案 §4）：默认 "Shift+F2"；注册时与主 `hotkey`
    /// 相同则拒绝注册 + WARN 防撞（hotkey_win::register_burst）。
    pub burst_hotkey: String,
    /// 统一强制退出（应急解套）热键（2026-10-28 用户裁定）：默认 "Ctrl+Alt+Esc"。
    /// **常驻**——进程启动即注册、永不自动注销（区别于滚动会话期临时 Esc）；触发
    /// 仅隐藏自家全部顶层窗解套屏幕，不杀进程不自愈。必须带修饰键（裸 Esc 会劫持
    /// 全系统 Esc 语义，hotkey_win::apply_emergency_hotkey 硬拒）。
    pub emergency_hotkey: String,
    /// 包含鼠标指针（快照背景与成品图带光标；窗口模式恒不含——ShareX/Win11 语义）
    pub capture_cursor: bool,
    /// 截图完成后：true = 保存成功后自动关闭面板（文档「截图完成后」）
    pub close_after_save: bool,
    /// 保存目录（空串 = 默认图片目录）
    pub save_dir: String,
    /// 日志目录（空串 = 默认：dev 项目根 logs/ · release exe 同目录 logs/）
    pub log_dir: String,
    /// PNG 色深：16 / 8
    pub png_depth: u8,
    /// HDR 保存格式多选（至少一项）
    pub hdr_formats: HdrFormats,
    /// 快速截屏（连拍）HDR 输出格式（独立于普通截图 hdr_formats；默认仅 PNG 省空间）
    pub burst_formats: HdrFormats,
    /// TIFF 位深（HDR 存档 IEEEFP：f32/f16）
    pub tiff_depth: TiffDepth,
    /// 色调映射模式（自动/明亮/自然/自定义）
    pub tone_mapping: ToneMapping,
    /// EV 曝光补偿（仅自定义档生效；明亮档内部固定 +1.0 不读此值）
    pub ev: f32,
    /// 对比度（仅自定义档生效；1.0 = 无调整，范围 0~3）
    pub contrast: f32,
    /// 饱和度（仅自定义档生效；1.0 = 无调整，范围 0~2）
    pub saturation: f32,
    /// 暗部提升（3.4c·仅自定义档生效；0 = 无调整，范围 -1~1）
    pub shadows: f32,
    /// 高光压缩（3.4c·仅自定义档生效；0 = 无调整，范围 -1~1）
    pub highlights: f32,
    /// 文件名模板（含变量；空串回退默认 {日期}_{时间}_{序号}）
    pub filename_template: String,
    /// 保存子目录模板（空 = 平铺；变量与文件名模板同一套，可含 / 分层）
    pub subfolder_template: String,
    /// INV 映射名单（v9.0 双管线收敛 2026-10-21：强制走 INV 映射；InvName
    /// 二态条目，alias 显示别名）
    pub inv_whitelist: Vec<InvName>,
    /// INV 不映射名单（v9.0 二态：强制 SDR 直通；InvName 条目，alias 显示别名）
    pub inv_blacklist: Vec<InvName>,
    /// 候选清单（新方案 7.4：截图完成后区域内应用自动记录，exe 去重；
    /// 只在设置页展示/移入名单/删除，截图判定完全不消费；支持显示别名）
    pub candidates: Vec<InvName>,
    /// 预览样本路径（设置窗预览区；关闭设置窗/退出程序保留——2026-10-22 用户
    /// 要求「预览图设置保留」，退出时快照写盘、启动时解码恢复）
    pub preview_samples: Vec<String>,
    /// 预览当前样本路径（"" = 无）
    pub preview_current: String,
    /// 预览方式（true = 原图 PQ 直出）
    pub preview_mode_original: bool,
    /// 连拍按格式分子文件夹（Part B）：true = save_dir/{PNG,JXR,TIFF,保底}/ 各归各格式
    /// （保底 TIFF 单独一夹、与格式夹同级）；false（默认）= 全部平铺回 save_dir。
    /// **仅连拍 burst.rs 读取**——单张/窗口/全屏不受影响（零污染）。
    pub organize_by_format: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hotkey: "Shift+F1".to_string(),
            burst_hotkey: "Shift+F2".to_string(),
            emergency_hotkey: "Ctrl+Alt+Esc".to_string(),
            capture_cursor: false,
            close_after_save: false,
            save_dir: String::new(),
            log_dir: String::new(),
            png_depth: 16,
            hdr_formats: HdrFormats::default(),
            burst_formats: HdrFormats {
                png: true,
                jxr: false,
                tiff: false,
            },
            tiff_depth: TiffDepth::F32,
            tone_mapping: ToneMapping::Auto,
            ev: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            shadows: 0.0,
            highlights: 0.0,
            filename_template: "{日期}_{时间}_{序号}".to_string(),
            subfolder_template: String::new(),
            inv_whitelist: Vec::new(),
            inv_blacklist: Vec::new(),
            candidates: Vec::new(),
            preview_samples: Vec::new(),
            preview_current: String::new(),
            preview_mode_original: false,
            organize_by_format: false,
        }
    }
}

impl Settings {
    /// 3.4b：打包为色调映射调整参数（快照传递载体）——mode/ev 原有语义 +
    /// contrast/saturation（自定义档尾段·与 EV 同族「仅自定义档生效」）+
    /// shadows/highlights（3.4c 暗部/高光·同族「仅自定义档生效」）。
    /// 各消费点（build_inv_map / tonemap_* / partial / GPU 标注跟随）统一
    /// 从本方法取参数，避免散传 (tone_mapping, ev) 对漏掉新维度。
    pub fn tone_adj(&self) -> ToneAdj {
        ToneAdj {
            mode: self.tone_mapping,
            ev: self.ev,
            contrast: self.contrast,
            saturation: self.saturation,
            shadows: self.shadows,
            highlights: self.highlights,
        }
    }
}

/// 前端 update_settings 载荷：全 Option = partial 更新语义（前端「改即生效」，
/// 无确定按钮；只传改动字段）。
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SettingsPatch {
    pub hotkey: Option<String>,
    pub burst_hotkey: Option<String>,
    pub emergency_hotkey: Option<String>,
    pub capture_cursor: Option<bool>,
    pub close_after_save: Option<bool>,
    pub save_dir: Option<String>,
    pub log_dir: Option<String>,
    pub png_depth: Option<u8>,
    pub hdr_formats: Option<HdrFormats>,
    pub burst_formats: Option<HdrFormats>,
    pub tiff_depth: Option<TiffDepth>,
    pub tone_mapping: Option<ToneMapping>,
    pub ev: Option<f32>,
    pub contrast: Option<f32>,
    pub saturation: Option<f32>,
    pub shadows: Option<f32>,
    pub highlights: Option<f32>,
    pub filename_template: Option<String>,
    pub subfolder_template: Option<String>,
    pub inv_whitelist: Option<Vec<InvName>>,
    pub inv_blacklist: Option<Vec<InvName>>,
    pub candidates: Option<Vec<InvName>>,
    pub preview_samples: Option<Vec<String>>,
    pub preview_current: Option<String>,
    pub preview_mode_original: Option<bool>,
    pub organize_by_format: Option<bool>,
}

/// 配置运行时状态（.manage 注册）：Mutex<Settings> 读写 + 即时落盘。
pub struct ConfigState {
    settings: Mutex<Settings>,
}


impl ConfigState {
    /// 用已读好的 Settings 构造（S1 启动收敛 · 2026-11-29）：run() 只读一次盘，
    /// 热键 preinit 与 `.manage()` 进来的运行时状态共用同一份，避免启动期三次读盘。
    pub fn with_settings(settings: Settings) -> Self {
        Self {
            settings: Mutex::new(settings),
        }
    }

    fn path() -> PathBuf {
        let base = std::env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir().join("nanashot"));
        base.join("com.nanashot.screenshot").join("settings.json")
    }

    /// 早期读盘（N1 修复用）：Tauri 建窗之前就要知道热键文本——此时 ConfigState
    /// 尚未 .manage()，不能走 state()，故暴露一个只读入口；run() 只读这一次盘，
    /// 结果同时交给 with_settings()（不再有 Default 二次读盘）。
    pub fn load_from_disk() -> Settings {
        Self::load()
    }

    /// 启动加载：坏文件/坏字段回退默认（个别字段非法时 serde default 逐字段兑底，
    /// 色深/EV/延迟非法值在此钳回合法域）。旧版配置迁移（批10，2026-10-07）：
    /// 无 hdrFormats 字段的旧配置按旧 hdrOutput 三态 / saveJxr 开关转换为
    /// hdr_formats：both→hdr{png,jxr} / sdrOnly→hdr{png} / hdrOnly→hdr{jxr}；
    /// saveJxr=false→hdr{png}。旧 sdrFormat=tiff 静默回退 PNG（SDR TIFF 已砍）。
    fn load() -> Settings {
        match std::fs::read_to_string(Self::path()) {
            Ok(text) => match serde_json::from_str::<Settings>(&text) {
                Ok(mut s) => {
                    // 旧版迁移：无新两组字段 → 按旧 hdrOutput/saveJxr 语义转换
                    if !text.contains("\"hdrFormats\"") {
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                            let old = v
                                .get("hdrOutput")
                                .and_then(|x| x.as_str())
                                .unwrap_or("both");
                            let jxr_off = v
                                .get("saveJxr")
                                .and_then(|x| x.as_bool())
                                == Some(false);
                            s.hdr_formats = match (old, jxr_off) {
                                ("sdrOnly", _) | (_, true) => HdrFormats {
                                    png: true,
                                    jxr: false,
                                    tiff: false,
                                },
                                ("hdrOnly", false) => HdrFormats {
                                    png: false,
                                    jxr: true,
                                    tiff: false,
                                },
                                _ => HdrFormats {
                                    png: true,
                                    jxr: true,
                                    tiff: false,
                                },
                            };
                            crate::nlog!("[config] 旧版配置迁移：hdrOutput={old} saveJxr={jxr_off} → hdr={:?}", s.hdr_formats);
                        }
                    }
                    // SDR TIFF 已取消（2026-10-07 裁定）：旧配置 sdrFormat=tiff 静默回退 PNG（可观测）
                    if text.contains("\"sdrFormat\":\"tiff\"") || text.contains("\"sdrFormat\": \"tiff\"") {
                        crate::nlog!("[config] 旧配置 sdrFormat=tiff——SDR TIFF 已取消，已回退为 PNG");
                    }
                    if s.png_depth != 8 {
                        s.png_depth = 16;
                    }
                    // EV 钳回合法域（-5.0~+5.0 步长 0.1）
                    s.ev = clamp_ev(s.ev);
                    // 3.4b 旧配置迁移：缺 contrast/saturation 字段补 1.0（容器级
                    // serde default 对 f32 填 0.0——对比度 0 恒灰，非预期）
                    migrate_missing_cs(&mut s, &text);
                    // 对比度 0~3、饱和度 0~2，步长 0.05
                    s.contrast = clamp_contrast(s.contrast);
                    s.saturation = clamp_sat(s.saturation);
                    crate::nlog!("[config] 设置已加载（{text}）");
                    s
                }
                Err(e) => {
                    crate::nlog!("[config] settings.json 解析失败，回退默认: {e}");
                    Settings::default()
                }
            },
            Err(_) => Settings::default(),
        }
    }

    /// 全量落盘（update 路径：partial 合并后写回）。
    fn save(settings: &Settings) -> Result<(), String> {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {e}"))?;
        }
        let text = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
        std::fs::write(&path, text).map_err(|e| format!("写配置文件失败: {e}"))
    }

    /// 读当前设置快照（克隆：锁内无跨线程长持有）。
    pub fn read(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    /// partial 更新 + 即时落盘；返回更新后的完整设置（前端回读刷新 UI）。
    pub fn update(&self, patch: SettingsPatch) -> Result<Settings, String> {
        let mut s = self.settings.lock().unwrap();
        if let Some(hotkey) = patch.hotkey {
            s.hotkey = hotkey;
        }
        if let Some(burst_hotkey) = patch.burst_hotkey {
            s.burst_hotkey = burst_hotkey;
        }
        if let Some(emergency_hotkey) = patch.emergency_hotkey {
            s.emergency_hotkey = emergency_hotkey;
        }
        if let Some(capture_cursor) = patch.capture_cursor {
            s.capture_cursor = capture_cursor;
        }
        if let Some(close_after_save) = patch.close_after_save {
            s.close_after_save = close_after_save;
        }
        if let Some(save_dir) = patch.save_dir {
            s.save_dir = save_dir;
        }
        if let Some(log_dir) = patch.log_dir {
            s.log_dir = log_dir;
        }
        if let Some(png_depth) = patch.png_depth {
            s.png_depth = if png_depth == 8 { 8 } else { 16 };
        }
        if let Some(hdr_formats) = patch.hdr_formats {
            // 钳位：至少一项（多选 UI 取消最后一项时前端钳回 PNG；后端兑底防坏载荷）
            s.hdr_formats = if hdr_formats.any() {
                hdr_formats
            } else {
                HdrFormats {
                    png: true,
                    jxr: false,
                    tiff: false,
                }
            };
        }
        if let Some(burst_formats) = patch.burst_formats {
            // 快速截屏独立格式：全不勾时钳回 PNG（默认省空间；与普通截图 hdr_formats 互不影响）。
            s.burst_formats = if burst_formats.any() {
                burst_formats
            } else {
                HdrFormats {
                    png: true,
                    jxr: false,
                    tiff: false,
                }
            };
        }
        if let Some(tiff_depth) = patch.tiff_depth {
            s.tiff_depth = tiff_depth;
        }
        if let Some(tone_mapping) = patch.tone_mapping {
            s.tone_mapping = tone_mapping;
        }
        if let Some(ev) = patch.ev {
            s.ev = clamp_ev(ev);
        }
        if let Some(contrast) = patch.contrast {
            s.contrast = clamp_contrast(contrast);
        }
        if let Some(saturation) = patch.saturation {
            s.saturation = clamp_sat(saturation);
        }
        if let Some(shadows) = patch.shadows {
            s.shadows = clamp_sh(shadows);
        }
        if let Some(highlights) = patch.highlights {
            s.highlights = clamp_sh(highlights);
        }
        if let Some(filename_template) = patch.filename_template {
            s.filename_template = filename_template;
        }
        if let Some(subfolder_template) = patch.subfolder_template {
            s.subfolder_template = subfolder_template;
        }
        if let Some(inv_whitelist) = patch.inv_whitelist {
            // 只存 exe 文件名（安全边界 7.5：不存路径）；空 exe 条目滤除；别名归一
            s.inv_whitelist = inv_whitelist
                .into_iter()
                .map(|mut e| {
                    e.exe = exe_basename(&e.exe);
                    e.alias = normalize_alias(e.alias.as_deref(), &e.exe);
                    e
                })
                .filter(|e| !e.exe.is_empty())
                .collect();
        }
        if let Some(inv_blacklist) = patch.inv_blacklist {
            // 同白名单归一（InvName 无 sub）
            s.inv_blacklist = inv_blacklist
                .into_iter()
                .map(|mut e| {
                    e.exe = exe_basename(&e.exe);
                    e.alias = normalize_alias(e.alias.as_deref(), &e.exe);
                    e
                })
                .filter(|e| !e.exe.is_empty())
                .collect();
        }
        if let Some(candidates) = patch.candidates {
            // 候选清单只存 exe 文件名 + 别名归一 + 去重（大小写不敏感，保留旧序）
            let mut seen: Vec<String> = Vec::new();
            s.candidates = candidates
                .into_iter()
                .map(|mut e| {
                    e.exe = exe_basename(&e.exe);
                    e.alias = normalize_alias(e.alias.as_deref(), &e.exe);
                    e
                })
                .filter(|e| {
                    if e.exe.is_empty() {
                        false
                    } else {
                        let key = e.exe.to_lowercase();
                        if seen.contains(&key) {
                            false
                        } else {
                            seen.push(key);
                            true
                        }
                    }
                })
                .collect();
        }
        if let Some(preview_samples) = patch.preview_samples {
            s.preview_samples = preview_samples;
        }
        if let Some(preview_current) = patch.preview_current {
            s.preview_current = preview_current;
        }
        if let Some(preview_mode_original) = patch.preview_mode_original {
            s.preview_mode_original = preview_mode_original;
        }
        if let Some(organize_by_format) = patch.organize_by_format {
            s.organize_by_format = organize_by_format;
        }
        // 三态守恒（2026-10-12 用户裁定「加到名单就把候选清除，咋还留着」）：
        // 候选清单与白/黑名单互斥——任何 update 后统一剔除候选里已配置名单的
        // 条目（各入口联动不可靠时的兜底 + 存量脏数据一次性清理）；移出名单时
        // 由设置页 removeWhitelist/removeBlacklist 回填候选，此层不再回灌。
        let wl: Vec<String> = s
            .inv_whitelist
            .iter()
            .map(|e| e.exe.to_lowercase())
            .collect();
        let bl: Vec<String> = s
            .inv_blacklist
            .iter()
            .map(|e| e.exe.to_lowercase())
            .collect();
        let cand_before = s.candidates.len();
        s.candidates.retain(|c| {
            let k = c.exe.to_lowercase();
            !wl.contains(&k) && !bl.contains(&k)
        });
        if s.candidates.len() != cand_before {
            crate::nlog!(
                "[inv] 候选清单清理 {} 条（已配置名单的应用不再保留候选）",
                cand_before - s.candidates.len()
            );
        }
        Self::save(&s)?;
        Ok(s.clone())
    }
}

/// EV 钳位：-5.0~+5.0，步长 0.1（非法值就近取整）。
fn clamp_ev(ev: f32) -> f32 {
    ((ev * 10.0).round() / 10.0).clamp(-5.0, 5.0)
}

/// 对比度钳位：0~3；步长 0.05。
fn clamp_contrast(v: f32) -> f32 {
    ((v * 20.0).round() / 20.0).clamp(0.0, 3.0)
}

/// 饱和度钳位：0~2；步长 0.05。
fn clamp_sat(v: f32) -> f32 {
    ((v * 20.0).round() / 20.0).clamp(0.0, 2.0)
}

/// 暗部/高光钳位：-2~+2，步长 0.05（非法值就近取整）。
fn clamp_sh(v: f32) -> f32 {
    ((v * 20.0).round() / 20.0).clamp(-2.0, 2.0)
}

/// 3.4b 旧配置迁移（纯函数·可测）：缺 contrast/saturation 字段补 1.0（容器级
/// serde default 对 f32 填 0.0——对比度 0 恒灰，非预期）。显式存过的值（含
/// 合法的 0）一律保留——仅「缺字段」才补默认。
fn migrate_missing_cs(s: &mut Settings, raw_text: &str) {
    if !raw_text.contains("\"contrast\"") {
        s.contrast = 1.0;
    }
    if !raw_text.contains("\"saturation\"") {
        s.saturation = 1.0;
    }
}

/// exe 归一（安全边界 7.5）：只存文件名不含路径/扩展名（"C:\\a\\微信.exe" → "微信"）。
/// 传入已归一值（无路径分隔符）时原样返回（带扩展名则剥掉）。
pub(crate) fn exe_basename(raw: &str) -> String {
    let stem = raw.rsplit(['\\', '/']).next().unwrap_or(raw);
    stem.strip_suffix(".exe")
        .or_else(|| stem.strip_suffix(".EXE"))
        .unwrap_or(stem)
        .to_string()
}

/// 别名归一：trim 后空串或与 exe 同名 → None（UI 只显示原名，不弱化显示）。
fn normalize_alias(alias: Option<&str>, exe: &str) -> Option<String> {
    alias
        .map(str::trim)
        .filter(|a| !a.is_empty() && *a != exe)
        .map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 旧配置缺 cs 字段 → 补 1.0（模拟 serde 容器级 default 已填 0.0 的场景）
    #[test]
    fn missing_cs_fields_migrate_to_identity() {
        // serde 容器级 default：缺字段时 f32 填 0.0——对比度 0 恒灰，非预期
        let mut s = Settings {
            contrast: 0.0,
            saturation: 0.0,
            ..Settings::default()
        };
        migrate_missing_cs(&mut s, "{\"ev\":0.0}");
        assert_eq!(s.contrast, 1.0);
        assert_eq!(s.saturation, 1.0);
    }

    /// 显式存过的 0（合法极端值）不迁移——仅「缺字段」才补默认
    #[test]
    fn explicit_cs_zero_kept() {
        let mut s = Settings {
            contrast: 0.0,
            saturation: 0.0,
            ..Settings::default()
        };
        migrate_missing_cs(&mut s, "{\"contrast\":0.0,\"saturation\":0.0}");
        assert_eq!(s.contrast, 0.0);
        assert_eq!(s.saturation, 0.0);
    }

    /// 只缺其一：缺 saturation 补 1.0，显存 contrast 0.5 保留
    #[test]
    fn only_missing_one_field_migrated() {
        let mut s = Settings {
            contrast: 0.5,
            saturation: 0.0,
            ..Settings::default()
        };
        migrate_missing_cs(&mut s, "{\"contrast\":0.5}");
        assert_eq!(s.contrast, 0.5);
        assert_eq!(s.saturation, 1.0);
    }

    /// 钳位域：EV ±5 / 对比度 0~3 / 饱和度 0~2 / 暗部高光 ±2。
    #[test]
    fn clamp_domains() {
        assert_eq!(clamp_ev(6.0), 5.0);
        assert_eq!(clamp_contrast(5.0), 3.0);
        assert_eq!(clamp_sat(5.0), 2.0);
        assert_eq!(clamp_sh(-3.0), -2.0);
        assert_eq!(clamp_sh(3.0), 2.0);
    }

    /// 出厂默认热键：主 Shift+F1 / 连拍 Shift+F2 / 急停 Ctrl+Alt+Esc。
    #[test]
    fn default_hotkeys_unified() {
        let s = Settings::default();
        assert_eq!(s.hotkey, "Shift+F1");
        assert_eq!(s.burst_hotkey, "Shift+F2");
        assert_eq!(s.emergency_hotkey, "Ctrl+Alt+Esc");
    }

    /// 快速截屏格式独立且默认只 PNG（普通截图的 hdrFormats 不变）。
    #[test]
    fn burst_formats_default_png_only() {
        let s = Settings::default();
        assert!(s.burst_formats.png);
        assert!(!s.burst_formats.jxr);
        assert!(!s.burst_formats.tiff);
        assert!(s.hdr_formats.png && s.hdr_formats.jxr, "普通截图默认仍保留 PNG+JXR");
    }
}
