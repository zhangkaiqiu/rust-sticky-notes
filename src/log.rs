//! 诊断日志：GUI 子系统没有控制台，所以诊断信息只写文件。
//!
//! # 为什么需要它
//!
//! 不声明 windows_subsystem = "windows" 时，PE 子系统是 WINDOWS_CUI(3)，
//! 从资源管理器双击 exe 会先弹一个 cmd 黑框再把进程塞进去。1.0.0 公告版正是这个形态。
//!
//! 但切到 windows 子系统之后，println! / eprintln! 写出的字节没有任何人接收：
//!
//! * 资源管理器双击：std 句柄无效，输出被直接丢弃 —— 诊断信息随之消失；
//! * 从 cmd / PowerShell 启动：std 句柄被继承，日志甚至 --dump 的 JSON 都会混进
//!   调用方的管道（--dump > out.json 得到的是一份脏文件）。这条比黑框更难查。
//!
//! 所以本 crate 里不再出现 println! / eprintln!，统一用 logln! / logerr! 追加到
//! %APPDATA%\\com.ruststicky.notes\\app.log（与 store.json 同目录）。
//! 便携模式下日志仍写 AppData：日志是排查本机问题的，跟着 U 盘走没有意义。
//!
//! # 约定
//!
//! * 一行一条，格式 "2026-11-28 17:26:02 [info] 内容"；超过 MAX_BYTES 轮转成
//!   app.log.1，只保留一份。
//! * 写失败一律吞掉：日志写不出去不是应用该崩的理由。
//! * 每次 append 重新 open：进程只在启动 / 落盘时写几十行，不值得常驻句柄，
//!   也免得把 exe 所在目录占住。

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

/// 日志文件名
pub const FILE_NAME: &str = "app.log";
/// 超过这个大小就轮转（只保留一份 app.log.1）
pub const MAX_BYTES: u64 = 512 * 1024;

/// 日志文件路径：与 store.json 同目录。
///
/// 不缓存：crate::store::default_dir 只读环境变量、不碰全局状态，
/// 因此即便在 store::init 失败、STATE 还没挂上的时候也能安全调用。
pub fn path() -> PathBuf {
    crate::store::default_dir().join(FILE_NAME)
}

/// 追加一行诊断。level 取 "info" / "error"。
pub fn line(level: &str, message: &str) {
    // 写失败静默：日志是辅助手段，不能反过来把应用搞崩
    let Ok(mut file) = open() else { return };
    let _ = writeln!(file, "{} [{level}] {message}", timestamp());
}

fn open() -> std::io::Result<std::fs::File> {
    let path = path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // 轮转：把旧的挪成 .1，新的从空文件开始。挪不动就算了，继续往旧文件里追加。
    if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) >= MAX_BYTES {
        let mut rotated = path.clone().into_os_string();
        rotated.push(".1");
        let _ = std::fs::rename(&path, PathBuf::from(rotated));
    }
    OpenOptions::new().create(true).append(true).open(&path)
}

/// 本地时间 "2026-11-28 17:26:02"（不带时区：日志只用于人眼对照本机时钟）
#[cfg(windows)]
fn timestamp() -> String {
    // 与 store.rs 同样刻意不引 chrono：只要一个本地时间字符串，
    // 直接声明 kernel32 的 GetLocalTime 比拖一个日期库便宜。
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(system_time: *mut SystemTime);
    }

    let mut now = SystemTime::default();
    unsafe { GetLocalTime(&mut now) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        now.year, now.month, now.day, now.hour, now.minute, now.second
    )
}

#[cfg(not(windows))]
fn timestamp() -> String {
    String::new()
}

/// 一条普通诊断，写进 app.log。替代原来的 println!。
///
/// 用 `pub(crate) use` 重导出而不是 `#[macro_export]`：后者会把宏塞进 crate 根，
/// 根模块再 `use` 一次就撞名，而这里只有本 crate 需要它。
macro_rules! logln {
    ($($arg:tt)*) => {
        $crate::log::line("info", &format!($($arg)*))
    };
}

/// 一条错误诊断，写进 app.log。替代原来的 eprintln!。
macro_rules! logerr {
    ($($arg:tt)*) => {
        $crate::log::line("error", &format!($($arg)*))
    };
}

pub(crate) use logerr;
pub(crate) use logln;
