//! `store.json`（version 2）：便签、设置与窗口几何的唯一持久化入口。
//!
//! 文件格式见 `docs/slint-rewrite/02-contract.md` 第 1 节，字段名逐字对齐旧版，
//! 老用户数据可以直接读：
//!
//! ```json
//! {
//!   "version": 2,
//!   "settings": { "autostart": true, "defaultStyle": { "color": "cream", "theme": "light", "fontSize": "md", "opacity": 0.97 } },
//!   "notes": [
//!     { "id": "uuid", "title": "便签", "text": "", "todos": [{"id":"uuid","text":"","done":false}],
//!       "color": "cream", "theme": "light", "fontSize": "md", "opacity": 0.97,
//!       "pinned": false, "collapsed": false, "splitRatio": 0.0, "visible": true,
//!       "bounds": { "x": 0, "y": 0, "width": 640, "height": 840 } }
//!   ]
//! }
//! ```
//!
//! 三条不变量：
//!
//! 1. **所有写操作走同一把锁**（[`update`] / [`update_note`] / [`update_settings`] …），
//!    持锁改内存 → 归一化 → 整文件原子落盘。便签之间不会互相覆盖。
//! 2. **落盘原子**：临时文件写完 `sync_all` 再 rename 顶替，崩溃 / 掉电不会留下半截 JSON。
//! 3. **迁移与备份幂等**：v1 迁移前先备份 `store.v1.bak.json`（已存在则不覆盖）、迁完立刻写 v2；
//!    每日备份 `store.YYYYMMDD.json` 只留最近 7 份。任何备份失败只记日志，绝不阻断保存。
//!
//! 结构上分两层：
//!
//! - 纯函数（[`load_from`] / [`save_to`] / [`resolve_location`]）拿路径直接干活，单元测试只碰这层；
//! - 全局单例（[`init`] + 上面那批无路径参数的函数）给 UI 层用，内部就是 `Mutex<Store>`。
//!
//! 本模块不依赖 `windows` crate 的任何 feature（本地日期用 kernel32 的 `GetLocalTime`
//! 直接声明，见 [`local_date_stamp`]），以免数据层被 Cargo 特性开关牵连。

use crate::log::{logerr, logln};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

// ---------------------------------------------------------------- 常量

/// 当前数据格式版本
pub const CURRENT_VERSION: u32 = 2;
/// AppData 下的目录名 = Tauri identifier，**不得改**，否则老用户数据丢
pub const APP_DATA_DIR: &str = "com.ruststicky.notes";
/// 数据文件名
pub const STORE_FILE_NAME: &str = "store.json";
/// 存在于 exe 同目录时切换便携模式
pub const PORTABLE_MARKER: &str = "portable.txt";
/// 每日备份保留份数（含当天）
pub const BACKUP_KEEP: usize = 7;
/// 标题长度上限（字符数）
pub const MAX_TITLE_CHARS: usize = 60;
/// 透明度下限 / 默认值
pub const MIN_OPACITY: f64 = 0.35;
pub const DEFAULT_OPACITY: f64 = 0.97;
/// 分割比例合法区间（待办区占比）；`0` 是"没拖过"的哨兵值
pub const MIN_SPLIT_RATIO: f64 = 0.02;
pub const MAX_SPLIT_RATIO: f64 = 0.98;

const COLORS: [&str; 6] = ["cream", "mint", "rose", "sky", "sand", "graphite"];
const FONT_SIZES: [&str; 3] = ["sm", "md", "lg"];

// ---------------------------------------------------------------- 数据模型

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TodoItem {
    pub id: String,
    pub text: String,
    pub done: bool,
}

/// 便签外观（只有 `settings.defaultStyle` 用它；便签本身的样式是平铺字段）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NoteStyle {
    pub color: String,
    pub theme: String,
    pub font_size: String,
    /// 卡片表面透明度（0.35–1），只影响底色和边框，不影响文字
    pub opacity: f64,
}

impl Default for NoteStyle {
    fn default() -> Self {
        Self {
            color: "cream".to_string(),
            theme: "light".to_string(),
            font_size: "md".to_string(),
            opacity: DEFAULT_OPACITY,
        }
    }
}

impl NoteStyle {
    /// 归一化非法值：配色 / 主题 / 字号走白名单，透明度 clamp 到 35%–100%
    pub fn normalized(mut self) -> Self {
        if !COLORS.contains(&self.color.as_str()) {
            self.color = "cream".to_string();
        }
        if self.theme != "light" && self.theme != "dark" {
            self.theme = "light".to_string();
        }
        if !FONT_SIZES.contains(&self.font_size.as_str()) {
            self.font_size = "md".to_string();
        }
        self.opacity = normalize_opacity(self.opacity);
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// 开机自启；启动时会以系统真实状态为准覆盖
    pub autostart: bool,
    /// 新建便签时的默认外观
    pub default_style: NoteStyle,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            autostart: false,
            default_style: NoteStyle::default(),
        }
    }
}

/// 窗口位置 / 大小，单位是**物理像素**
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WindowGeometry {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// 单张便签：标题 / 内容 / 外观 / 置顶 / 可见性 / 几何全部独立
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Note {
    pub id: String,
    pub title: String,
    pub text: String,
    pub todos: Vec<TodoItem>,
    pub color: String,
    pub theme: String,
    pub font_size: String,
    pub opacity: f64,
    pub pinned: bool,
    /// 折叠成条：窗口只留标题栏高度。`bounds` 始终保存**展开态**几何，折叠不往里面写矮高度。
    pub collapsed: bool,
    /// 正文区 / 待办区的分割比例 = 待办区高度 ÷ 正文区总高度。`0` = 用户没调过（自适应）。
    pub split_ratio: f64,
    /// 启动时只恢复 `visible = true` 的便签
    pub visible: bool,
    pub bounds: Option<WindowGeometry>,
}

impl Default for Note {
    fn default() -> Self {
        Self {
            id: new_id(),
            title: "便签".to_string(),
            text: String::new(),
            todos: Vec::new(),
            color: "cream".to_string(),
            theme: "light".to_string(),
            font_size: "md".to_string(),
            opacity: DEFAULT_OPACITY,
            pinned: false,
            collapsed: false,
            split_ratio: 0.0,
            visible: true,
            bounds: None,
        }
    }
}

impl Note {
    pub fn style(&self) -> NoteStyle {
        NoteStyle {
            color: self.color.clone(),
            theme: self.theme.clone(),
            font_size: self.font_size.clone(),
            opacity: self.opacity,
        }
    }

    pub fn apply_style(&mut self, style: &NoteStyle) {
        self.color = style.color.clone();
        self.theme = style.theme.clone();
        self.font_size = style.font_size.clone();
        self.opacity = style.opacity;
    }

    /// 兜底被手改坏的 JSON：白名单 + clamp。真正的像素上下限在前端按窗口高度算。
    pub fn normalize(&mut self) {
        self.title = normalize_title(&self.title);
        let style = self.style().normalized();
        self.apply_style(&style);
        self.split_ratio = normalize_split_ratio(self.split_ratio);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Store {
    pub version: u32,
    pub settings: Settings,
    pub notes: Vec<Note>,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            version: CURRENT_VERSION,
            settings: Settings::default(),
            notes: Vec::new(),
        }
    }
}

impl Store {
    /// 每次写盘前统一归一化：版本、样式白名单、分割比例、id 非空且唯一
    pub fn normalize(&mut self) {
        self.version = CURRENT_VERSION;
        self.settings.default_style = self.settings.default_style.clone().normalized();

        let mut seen = std::collections::HashSet::with_capacity(self.notes.len());
        for note in &mut self.notes {
            note.normalize();
            if note.id.trim().is_empty() || !seen.insert(note.id.clone()) {
                note.id = new_id();
                seen.insert(note.id.clone());
            }
        }
    }

    pub fn note(&self, id: &str) -> Option<&Note> {
        self.notes.iter().find(|note| note.id == id)
    }

    pub fn note_mut(&mut self, id: &str) -> Option<&mut Note> {
        self.notes.iter_mut().find(|note| note.id == id)
    }
}

/// 归一化标题：去首尾空白、截断到上限，全空回落「便签」
pub fn normalize_title(raw: &str) -> String {
    let limited: String = raw.trim().chars().take(MAX_TITLE_CHARS).collect();
    if limited.is_empty() {
        "便签".to_string()
    } else {
        limited
    }
}

pub fn normalize_opacity(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(MIN_OPACITY, 1.0)
    } else {
        DEFAULT_OPACITY
    }
}

/// `0` / 负数 / NaN = 没拖过，保持自适应；其余夹到可用区间
pub fn normalize_split_ratio(value: f64) -> f64 {
    if !value.is_finite() || value <= 0.0 {
        0.0
    } else {
        value.clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO)
    }
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

// ---------------------------------------------------------------- v1 迁移

/// 改造前的单便签格式
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct LegacyStore {
    text: String,
    todos: Vec<TodoItem>,
    settings: LegacySettings,
    window: Option<WindowGeometry>,
    style: Option<NoteStyle>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct LegacySettings {
    always_on_top: bool,
    autostart: bool,
}

/// [`load_from`] 的结果
pub struct Loaded {
    pub store: Store,
    /// 本次是否执行了 v1 → v2 迁移（调用方据此决定要不要立刻落盘 / 打日志）
    pub migrated: bool,
}

fn is_v2(value: &Value) -> bool {
    // 只认 `notes` 是不是数组：v1 没有该字段，不依赖 `version` 是否合法
    value.get("notes").map(Value::is_array).unwrap_or(false)
}

fn migrate(legacy: LegacyStore) -> Store {
    let style = legacy.style.unwrap_or_default().normalized();
    let note = Note {
        id: new_id(),
        title: "便签".to_string(),
        text: legacy.text,
        todos: legacy.todos,
        color: style.color.clone(),
        theme: style.theme.clone(),
        font_size: style.font_size.clone(),
        opacity: style.opacity,
        pinned: legacy.settings.always_on_top,
        collapsed: false,
        split_ratio: 0.0,
        visible: true,
        bounds: legacy.window,
    };

    let mut store = Store {
        version: CURRENT_VERSION,
        settings: Settings {
            autostart: legacy.settings.autostart,
            default_style: style,
        },
        notes: vec![note],
    };
    store.normalize();
    store
}

/// 迁移前备份旧文件；已存在备份不覆盖，保证原始 v1 数据可回溯
fn backup_v1(path: &Path) -> std::io::Result<PathBuf> {
    let backup = path.with_file_name("store.v1.bak.json");
    if backup.exists() {
        return Ok(backup);
    }
    std::fs::copy(path, &backup)?;
    Ok(backup)
}

// ---------------------------------------------------------------- 读取 / 落盘

/// 读 `store.json`：v2 直接解析，v1 备份后迁移；读不到或坏了回落默认值（不覆盖原文件）。
pub fn load_from(path: &Path) -> Loaded {
    let default = || Loaded {
        store: Store::default(),
        migrated: false,
    };

    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) => {
            if err.kind() != std::io::ErrorKind::NotFound {
                logerr!("[store] 读取 {} 失败：{err}", path.display());
            }
            return default();
        }
    };

    let value: Value = match serde_json::from_str(&raw) {
        Ok(value) => value,
        Err(err) => {
            logerr!("[store] 解析 {} 失败，使用默认数据：{err}", path.display());
            return default();
        }
    };

    if !is_v2(&value) {
        let legacy: LegacyStore = serde_json::from_value(value).unwrap_or_default();
        match backup_v1(path) {
            Ok(backup) => logln!("[store] 已备份 v1 数据：{}", backup.display()),
            Err(err) => logerr!("[store] 备份 v1 数据失败（继续迁移）：{err}"),
        }
        return Loaded {
            store: migrate(legacy),
            migrated: true,
        };
    }

    match serde_json::from_value::<Store>(value) {
        Ok(mut store) => {
            store.normalize();
            Loaded {
                store,
                migrated: false,
            }
        }
        Err(err) => {
            logerr!("[store] v2 数据解析失败，使用默认数据：{err}");
            default()
        }
    }
}

/// 整文件原子落盘（写前先做每日备份）
pub fn save_to(path: &Path, store: &Store) -> Result<(), String> {
    backup_daily(path);
    let json = serde_json::to_string_pretty(store).map_err(|e| format!("序列化失败：{e}"))?;
    write_atomic(path, json.as_bytes())
}

fn tmp_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| STORE_FILE_NAME.to_string());
    path.with_file_name(format!("{name}.tmp"))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;

    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("创建数据目录 {} 失败：{e}", dir.display()))?;
        }
    }

    let tmp = tmp_path(path);
    {
        let mut file =
            std::fs::File::create(&tmp).map_err(|e| format!("创建临时文件失败：{e}"))?;
        file.write_all(bytes)
            .map_err(|e| format!("写入临时文件失败：{e}"))?;
        // 先把数据压到盘上再 rename：否则 rename 成功后掉电仍可能丢内容
        file.sync_all()
            .map_err(|e| format!("刷新临时文件失败：{e}"))?;
    }

    // Windows 上 std::fs::rename 内部是 MoveFileExW(MOVEFILE_REPLACE_EXISTING)，
    // 目标存在也能原子替换；下面只是兜底（目标被别的进程占用到 rename 失败时）。
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(err) => {
            if std::fs::remove_file(path).is_ok() && std::fs::rename(&tmp, path).is_ok() {
                return Ok(());
            }
            Err(format!(
                "替换 {} 失败：{err}（新数据仍保留在 {}）",
                path.display(),
                tmp.display()
            ))
        }
    }
}

// ---------------------------------------------------------------- 每日备份

fn is_backup_name(name: &str) -> bool {
    // 只认 `store.YYYYMMDD.json`，别误删 `store.v1.bak.json` 或用户自己的文件
    let Some(rest) = name.strip_prefix("store.") else {
        return false;
    };
    let Some(stem) = rest.strip_suffix(".json") else {
        return false;
    };
    stem.len() == 8 && stem.bytes().all(|b| b.is_ascii_digit())
}

/// 每天第一次写盘前把当前文件复制成 `store.YYYYMMDD.json`；失败只记日志
fn backup_daily(path: &Path) {
    if !path.exists() {
        return; // 首次运行没有旧数据可备份
    }
    let backup = path.with_file_name(format!("store.{}.json", local_date_stamp()));
    if backup.exists() {
        return; // 当天已经备份过
    }
    match std::fs::copy(path, &backup) {
        Ok(_) => {
            logln!("[store] 已创建每日备份：{}", backup.display());
            prune_backups(path);
        }
        Err(err) => logerr!("[store] 每日备份失败（忽略，不影响保存）：{err}"),
    }
}

/// 只保留最近 `BACKUP_KEEP` 份 `store.YYYYMMDD.json`（文件名定长，字典序即时间序）
fn prune_backups(store_path: &Path) {
    let Some(dir) = store_path.parent() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };

    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .filter(|name| is_backup_name(name))
        .collect();

    if names.len() <= BACKUP_KEEP {
        return;
    }
    names.sort();
    let excess = names.len() - BACKUP_KEEP;
    for name in names.into_iter().take(excess) {
        match std::fs::remove_file(dir.join(&name)) {
            Ok(_) => logln!("[store] 已清理过期备份：{name}"),
            Err(err) => logerr!("[store] 清理备份 {name} 失败（忽略）：{err}"),
        }
    }
}

// ---------------------------------------------------------------- 本地时间（零依赖）

/// 一个墙钟时刻（本地历法分量）
#[derive(Debug, Clone, Copy, Default)]
struct Clock {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
}

#[cfg(windows)]
mod sys_time {
    /// Win32 `SYSTEMTIME`
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct SystemTime {
        pub year: u16,
        pub month: u16,
        pub day_of_week: u16,
        pub day: u16,
        pub hour: u16,
        pub minute: u16,
        pub second: u16,
        pub millis: u16,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(out: *mut SystemTime);
        fn GetSystemTime(out: *mut SystemTime);
    }

    pub fn local() -> SystemTime {
        let mut time = SystemTime::default();
        unsafe { GetLocalTime(&mut time) };
        time
    }

    pub fn utc() -> SystemTime {
        let mut time = SystemTime::default();
        unsafe { GetSystemTime(&mut time) };
        time
    }
}

#[cfg(windows)]
fn from_system_time(t: sys_time::SystemTime) -> Clock {
    Clock {
        year: i64::from(t.year),
        month: i64::from(t.month),
        day: i64::from(t.day),
        hour: i64::from(t.hour),
        minute: i64::from(t.minute),
        second: i64::from(t.second),
    }
}

#[cfg(windows)]
fn local_now() -> Clock {
    from_system_time(sys_time::local())
}

#[cfg(windows)]
fn utc_now() -> Clock {
    from_system_time(sys_time::utc())
}

/// 非 Windows（只为开发期能编译）：按 UTC 算，没有时区偏移
#[cfg(not(windows))]
fn local_now() -> Clock {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (year, month, day) = civil_from_days((secs / 86_400) as i64);
    Clock {
        year,
        month: i64::from(month),
        day: i64::from(day),
        hour: ((secs % 86_400) / 3_600) as i64,
        minute: ((secs % 3_600) / 60) as i64,
        second: (secs % 60) as i64,
    }
}

#[cfg(not(windows))]
fn utc_now() -> Clock {
    local_now()
}

/// 当天的本地日期戳 `YYYYMMDD`（用户眼里的"今天"，每日备份用）
pub fn local_date_stamp() -> String {
    let now = local_now();
    format!("{:04}{:02}{:02}", now.year, now.month, now.day)
}

/// 本地时区偏移（分钟）= 本地墙钟 - UTC 墙钟，折回 [-12h, +14h]
pub fn local_offset_minutes() -> i64 {
    let offset = minutes_since_epoch(local_now()) - minutes_since_epoch(utc_now());
    let mut offset = offset;
    while offset > 14 * 60 {
        offset -= 24 * 60;
    }
    while offset < -12 * 60 {
        offset += 24 * 60;
    }
    offset
}

/// 本地时间 + 时区偏移，形如 `2026-11-21T01:53:03+08:00`（`--dump` 的 timestamp）
pub fn local_timestamp_iso8601() -> String {
    let now = local_now();
    let offset = local_offset_minutes();
    let sign = if offset < 0 { '-' } else { '+' };
    let abs = offset.abs();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}{:02}:{:02}",
        now.year, now.month, now.day, now.hour, now.minute, now.second, sign, abs / 60, abs % 60
    )
}

/// 某一时刻距 1970-01-01 的分钟数（纯墙钟，不含时区）
fn minutes_since_epoch(time: Clock) -> i64 {
    let (year, month, day) = (time.year, time.month, time.day);
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146_097 + doe - 719_468) * 1_440 + time.hour * 60 + time.minute
}

/// 公历 → 距 1970-01-01 的天数（Howard Hinnant 算法），仅非 Windows 兜底用
#[cfg(not(windows))]
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

// ---------------------------------------------------------------- 路径解析

/// 数据文件位置
#[derive(Debug, Clone)]
pub struct Location {
    pub path: PathBuf,
    /// 便携模式：exe 同目录有 `portable.txt`，数据跟着 exe 走
    pub portable: bool,
}

/// AppData 下的默认数据目录
pub fn default_dir() -> PathBuf {
    match std::env::var_os("APPDATA") {
        Some(base) => PathBuf::from(base).join(APP_DATA_DIR),
        // 没有 APPDATA 的环境（理论上不存在）：退化到当前目录，绝不 panic
        None => PathBuf::from(APP_DATA_DIR),
    }
}

/// 解析数据文件路径：exe 同目录有 `portable.txt` → 便携模式，否则用 AppData。
///
/// 便携模式首次切换（exe 同目录还没有 `store.json`）会把 AppData 那份复制过来，
/// 避免从安装版切过去丢数据；反向不做任何同步。
pub fn resolve_location() -> Location {
    let appdata_store = default_dir().join(STORE_FILE_NAME);

    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));

    let Some(exe_dir) = exe_dir else {
        return Location {
            path: appdata_store,
            portable: false,
        };
    };

    if !exe_dir.join(PORTABLE_MARKER).is_file() {
        return Location {
            path: appdata_store,
            portable: false,
        };
    }

    let portable_store = exe_dir.join(STORE_FILE_NAME);
    if !portable_store.exists() && appdata_store.exists() {
        match std::fs::copy(&appdata_store, &portable_store) {
            Ok(_) => logln!(
                "[store] 便携模式首次启动：已从 {} 复制数据",
                appdata_store.display()
            ),
            Err(err) => logerr!("[store] 便携模式复制数据失败：{err}"),
        }
    }

    Location {
        path: portable_store,
        portable: true,
    }
}

// ---------------------------------------------------------------- 全局单例

struct State {
    location: Location,
    store: Mutex<Store>,
}

static STATE: OnceLock<State> = OnceLock::new();

/// [`init`] 的结果
pub struct Init {
    pub path: PathBuf,
    pub portable: bool,
    pub migrated: bool,
}

fn state() -> &'static State {
    STATE.get().expect("store::init() 必须在 main 开头调用一次")
}

/// 持锁访问；锁中毒（某个回调 panic 过）也继续用，不把整个程序拖崩
fn lock() -> std::sync::MutexGuard<'static, Store> {
    state()
        .store
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 解析路径 → 读盘（必要时迁移）→ 立刻按 v2 写回。**必须在 main 开头调用一次。**
///
/// 迁移幂等靠这一次写回：下次启动读到的就是 v2，不会再走迁移分支。
pub fn init() -> Result<Init, String> {
    let location = resolve_location();
    let loaded = load_from(&location.path);
    let migrated = loaded.migrated;

    // 先落盘再挂全局状态：保证初始化失败时 STATE 仍是空的，不会半死不活
    {
        let mut store = loaded.store;
        store.normalize();
        save_to(&location.path, &store)?;
        let init = Init {
            path: location.path.clone(),
            portable: location.portable,
            migrated,
        };
        STATE
            .set(State {
                location,
                store: Mutex::new(store),
            })
            .map_err(|_| "store 已初始化".to_string())?;
        logln!(
            "[store] 数据文件：{}{}",
            init.path.display(),
            if init.portable { "（便携模式）" } else { "" }
        );
        Ok(init)
    }
}

#[allow(dead_code)] // 公共 API：留给后续调用方 / 手工排查
pub fn is_ready() -> bool {
    STATE.get().is_some()
}

/// 当前数据文件路径
pub fn path() -> PathBuf {
    state().location.path.clone()
}

/// 是否便携模式
pub fn portable() -> bool {
    state().location.portable
}

/// 只读快照（UI 批量取数据时用，比逐条 `note()` 少加锁）
pub fn snapshot() -> Store {
    lock().clone()
}

/// 只读访问
pub fn read<T>(f: impl FnOnce(&Store) -> T) -> T {
    let guard = lock();
    f(&guard)
}

/// 写访问：改内存 → 归一化 → 原子落盘。**所有写操作的唯一入口。**
pub fn update<T>(f: impl FnOnce(&mut Store) -> T) -> Result<T, String> {
    let mut guard = lock();
    let out = f(&mut guard);
    guard.normalize();
    save_to(&state().location.path, &guard)?;
    Ok(out)
}

/// 只落盘不改数据（退出前 / 迁移后）
pub fn flush() -> Result<(), String> {
    update(|_| ())
}

// ---------------------------------------------------------------- 便签

pub fn notes() -> Vec<Note> {
    read(|store| store.notes.clone())
}

pub fn note(id: &str) -> Option<Note> {
    read(|store| store.note(id).cloned())
}

/// 按 id 改一张便签并落盘；返回 `false` 表示没有这张
pub fn update_note(id: &str, f: impl FnOnce(&mut Note)) -> Result<bool, String> {
    update(|store| match store.note_mut(id) {
        Some(note) => {
            f(note);
            true
        }
        None => false,
    })
}

/// 追加一张便签并落盘
#[allow(dead_code)] // 公共 API：留给后续调用方 / 手工排查
pub fn add_note(note: Note) -> Result<(), String> {
    update(|store| store.notes.push(note))
}

/// 按 `settings.defaultStyle` 造一张便签、追加落盘（几何由 app 层填）
pub fn create_note() -> Result<Note, String> {
    update(|store| {
        let mut note = Note::default();
        note.apply_style(&store.settings.default_style.clone().normalized());
        let created = note.clone();
        store.notes.push(note);
        created
    })
}

/// 删除一张便签并落盘；返回 `false` 表示本来就没有
pub fn remove_note(id: &str) -> Result<bool, String> {
    update(|store| {
        let before = store.notes.len();
        store.notes.retain(|note| note.id != id);
        store.notes.len() != before
    })
}

// ---------------------------------------------------------------- 设置

#[allow(dead_code)] // 公共 API：留给后续调用方 / 手工排查
pub fn settings() -> Settings {
    read(|store| store.settings.clone())
}

pub fn update_settings(f: impl FnOnce(&mut Settings)) -> Result<Settings, String> {
    update(|store| {
        f(&mut store.settings);
        store.settings.clone()
    })
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "slint-notes-store-{}-{}-{}",
            std::process::id(),
            seq,
            tag
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn legacy_json() -> &'static str {
        r#"{
            "text": "旧便签正文",
            "todos": [{"id":"t1","text":"买牛奶","done":true}],
            "settings": {"alwaysOnTop": true, "autostart": true},
            "window": {"x": 12, "y": 34, "width": 640, "height": 840},
            "style": {"color": "mint", "theme": "dark", "fontSize": "lg", "opacity": 0.5}
        }"#
    }

    #[test]
    fn migrates_v1_once_and_keeps_backup() {
        let dir = temp_dir("v1");
        let path = dir.join(STORE_FILE_NAME);
        std::fs::write(&path, legacy_json()).unwrap();

        let first = load_from(&path);
        assert!(first.migrated, "v1 应触发迁移");
        assert_eq!(first.store.version, CURRENT_VERSION);
        assert_eq!(first.store.notes.len(), 1);

        let note = &first.store.notes[0];
        assert_eq!(note.text, "旧便签正文");
        assert_eq!(note.todos.len(), 1);
        assert!(note.pinned, "alwaysOnTop 要迁成 pinned");
        assert_eq!(note.color, "mint");
        assert_eq!(note.theme, "dark");
        assert_eq!(note.font_size, "lg");
        assert_eq!(note.opacity, 0.5);
        assert_eq!(note.bounds.map(|b| b.width), Some(640));
        assert!(first.store.settings.autostart);

        // 备份是原始 v1 内容，且只写一次
        let backup = dir.join("store.v1.bak.json");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), legacy_json());

        // 迁移后立刻落盘 → 再读就是 v2，不再迁移
        save_to(&path, &first.store).unwrap();
        let second = load_from(&path);
        assert!(!second.migrated, "第二次不应再迁移");
        assert_eq!(second.store.notes.len(), 1);

        // 备份已存在时不覆盖
        std::fs::write(&backup, "sentinel").unwrap();
        std::fs::write(&path, legacy_json()).unwrap();
        let third = load_from(&path);
        assert!(third.migrated);
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "sentinel");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clamps_split_ratio() {
        let mut note = Note::default();
        assert_eq!(note.split_ratio, 0.0);

        note.split_ratio = 5.0;
        note.normalize();
        assert_eq!(note.split_ratio, MAX_SPLIT_RATIO);

        note.split_ratio = 0.001;
        note.normalize();
        assert_eq!(note.split_ratio, MIN_SPLIT_RATIO);

        note.split_ratio = 0.5;
        note.normalize();
        assert_eq!(note.split_ratio, 0.5);

        // 0 与负数都是"没拖过"，保持哨兵值而不是被抬到下限
        for sentinel in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            note.split_ratio = sentinel;
            note.normalize();
            assert_eq!(note.split_ratio, 0.0, "{sentinel} 应归一成 0");
        }

        // 透明度同样有上下限
        note.opacity = 0.0;
        note.normalize();
        assert_eq!(note.opacity, MIN_OPACITY);
    }

    #[test]
    fn rotates_daily_backups() {
        let dir = temp_dir("backup");
        let path = dir.join(STORE_FILE_NAME);
        save_to(&path, &Store::default()).unwrap();

        // 造 10 份历史备份（含一份不该被删的 v1 备份）
        for day in 1..=10 {
            std::fs::write(dir.join(format!("store.202601{day:02}.json")), "{}").unwrap();
        }
        std::fs::write(dir.join("store.v1.bak.json"), "{}").unwrap();
        std::fs::write(dir.join("store.2026.json"), "{}").unwrap();

        // 再存一次会顺手创建当天的备份并触发轮转
        let mut store = Store::default();
        store.notes.push(Note::default());
        save_to(&path, &store).unwrap();

        let mut backups: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter_map(|e| e.file_name().to_str().map(str::to_owned))
            .filter(|name| is_backup_name(name))
            .collect();
        backups.sort();
        // 10 份历史 + 当天 1 份 = 11 份，只留 7 份 → 删掉最旧的 4 份
        assert_eq!(backups.len(), BACKUP_KEEP, "只保留最近 7 份：{backups:?}");
        assert_eq!(backups[0], "store.20260105.json", "最旧 4 份应被删掉");
        // 非备份文件一律不碰
        assert!(dir.join("store.v1.bak.json").exists());
        assert!(dir.join("store.2026.json").exists());

        // 当天已有备份 → 不再重复创建
        let before = std::fs::read_dir(&dir).unwrap().count();
        save_to(&path, &store).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), before);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_save_replaces_existing_file() {
        let dir = temp_dir("atomic");
        let path = dir.join(STORE_FILE_NAME);

        let mut store = Store::default();
        store.notes.push(Note::default());
        save_to(&path, &store).unwrap();

        let mut second = store.clone();
        second.notes[0].text = "第二次写入".to_string();
        save_to(&path, &second).unwrap();

        let reloaded = load_from(&path);
        assert_eq!(reloaded.store.notes[0].text, "第二次写入");
        assert!(!tmp_path(&path).exists(), "临时文件不应残留");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalizes_bad_ids_and_style() {
        let mut store = Store::default();
        let mut note = Note::default();
        note.id = "  ".to_string();
        note.title = "   ".to_string();
        note.color = "purple".to_string();
        note.font_size = "xl".to_string();
        store.notes.push(note);
        let dup = store.notes[0].clone();
        store.notes.push(dup);
        store.normalize();

        assert!(!store.notes[0].id.trim().is_empty());
        assert_ne!(store.notes[0].id, store.notes[1].id, "重复 id 要重新生成");
        assert_eq!(store.notes[0].title, "便签");
        assert_eq!(store.notes[0].color, "cream");
        assert_eq!(store.notes[0].font_size, "md");
    }

    #[test]
    fn accepts_legacy_camel_case_fields() {
        // 契约里的样例必须能原样反序列化，字段名一个字都不能差
        let raw = r#"{
            "version": 2,
            "settings": {"autostart": true, "defaultStyle": {"color":"cream","theme":"light","fontSize":"md","opacity":0.97}},
            "notes": [{"id":"n1","title":"便签","text":"","todos":[{"id":"t","text":"","done":false}],
                       "color":"cream","theme":"light","fontSize":"md","opacity":0.97,
                       "pinned":false,"collapsed":false,"splitRatio":0.0,"visible":true,
                       "bounds":{"x":0,"y":0,"width":640,"height":840}}]
        }"#;
        let store: Store = serde_json::from_str(raw).unwrap();
        assert_eq!(store.settings.default_style.font_size, "md");
        assert_eq!(store.notes[0].split_ratio, 0.0);
        assert_eq!(store.notes[0].bounds.unwrap().width, 640);

        let back: Value = serde_json::to_value(&store).unwrap();
        for key in ["defaultStyle", "splitRatio", "bounds", "fontSize"] {
            assert!(
                serde_json::to_string(&back).unwrap().contains(key),
                "序列化必须保留 {key}"
            );
        }
    }
}
