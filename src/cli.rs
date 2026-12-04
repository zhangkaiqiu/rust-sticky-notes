//! 隐藏调试命令行：解析 argv，产出 [`Invocation`] 交给 app 层执行。
//!
//! 这些参数不是面向用户的入口（UI 里没有按钮），只服务于回归脚本和手工排查：
//!
//! ```text
//! --dump                      导出窗口 + 数据状态，默认 %TEMP%\sticky-dump.json
//! --check                     断言 6 条层级不变量，写 %TEMP%\sticky-check.txt / .json
//! --out <路径>                 --dump / --check 的输出路径（相对路径按发起者的 cwd 解析）
//! --set-pin <note_id|auto> <true|false>
//! --new-note                  按 UI 相同路径新建一张便签
//! --delete-note <note_id>     删除指定便签
//! --sink-notes                把所有未置顶便签重新垫底
//! --raise-all                 把所有便签抬到前台应用之上（等价于点托盘左键）
//! --exit-after-dump           dump / check 完成后退出进程，退出码 = 断言结果
//! ```
//!
//! **本模块只做三件事**：手写参数解析、定义 `--dump` 的 JSON 契约类型、把检查结果写成文件。
//! 窗口数据采集由 win 层实现 [`WindowProbe`] 塞进来，命令的实际执行由 app 层做。
//! 这样 cli.rs 可以脱离 UI 单独编译和测试（零 UI 依赖）。
//!
//! `--dump` 的键名严格对齐 `docs/slint-rewrite/02-contract.md` 第 4 节，一个都不能改：
//! 回归脚本按字段名解析。

use crate::log::{logerr, logln};

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use serde::{Deserialize, Serialize};

use crate::store::{Store, WindowGeometry};

/// `--check` 全部通过
pub const EXIT_OK: i32 = 0;
/// `--check` 有违反
pub const EXIT_VIOLATION: i32 = 1;
/// 结果文件写不出去
pub const EXIT_WRITE_FAILURE: i32 = 2;

// ---------------------------------------------------------------- 参数解析

/// `--set-pin` 的目标
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinTarget {
    /// `auto`：当前 z 序最靠前的那张便签
    Auto,
    Id(String),
}

/// 一条待执行的命令。按 argv 出现顺序排队，由 app 层逐条执行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `--dump`：导出状态
    Dump,
    /// `--check`：断言层级不变量（内部会顺带写一份 dump）
    Check,
    /// `--set-pin`
    SetPin { target: PinTarget, pinned: bool },
    /// `--sink-notes`
    SinkNotes,
    /// `--raise-all`
    RaiseAll,
    /// `--new-note`
    NewNote,
    /// `--delete-note`
    DeleteNote(String),
}

impl Command {
    /// 供日志用的一行描述
    pub fn describe(&self) -> String {
        match self {
            Command::Dump => "--dump".to_string(),
            Command::Check => "--check".to_string(),
            Command::SetPin { target, pinned } => format!("--set-pin {target:?} {pinned}"),
            Command::SinkNotes => "--sink-notes".to_string(),
            Command::RaiseAll => "--raise-all".to_string(),
            Command::NewNote => "--new-note".to_string(),
            Command::DeleteNote(id) => format!("--delete-note {id}"),
        }
    }
}

/// 一次命令行的完整解析结果
#[derive(Debug, Clone, Default)]
pub struct Invocation {
    /// 按 argv 顺序排列的动作
    pub commands: Vec<Command>,
    /// `--out`：dump / check 的落点
    pub out: Option<PathBuf>,
    /// `--exit-after-dump`：执行完就退出
    pub exit_after_dump: bool,
}

impl Invocation {
    /// 是否带了要执行的动作（只有 `--out` / `--exit-after-dump` 不算）
    pub fn has_command(&self) -> bool {
        !self.commands.is_empty()
    }

    pub fn has(&self, command: &Command) -> bool {
        self.commands.iter().any(|item| item == command)
    }

    /// 有没有 dump / check 这类诊断动作
#[allow(dead_code)] // 公共查询便利方法：脚本/后续调用方按需用
    pub fn has_diagnostic(&self) -> bool {
        self.has(&Command::Dump) || self.has(&Command::Check)
    }

    /// `--check` 优先于 `--dump`（check 自己也会写一份 dump）
    pub fn wants_check(&self) -> bool {
        self.has(&Command::Check)
    }

    /// dump / check 的输出路径（相对路径按调用方 cwd 解析，由 app 层负责）
    pub fn dump_path(&self) -> PathBuf {
        self.out
            .clone()
            .unwrap_or_else(default_dump_path)
    }
}

/// 从完整 argv（第 0 项是 exe 自己）解析。一个动作都没有时返回 `None`。
pub fn parse(argv: &[String]) -> Option<Invocation> {
    let mut invocation = Invocation::default();
    let mut args = argv.iter().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dump" => invocation.commands.push(Command::Dump),
            "--check" => invocation.commands.push(Command::Check),
            "--new-note" => invocation.commands.push(Command::NewNote),
            "--sink-notes" => invocation.commands.push(Command::SinkNotes),
            "--raise-all" => invocation.commands.push(Command::RaiseAll),
            "--exit-after-dump" => invocation.exit_after_dump = true,
            "--out" => match args.next() {
                Some(value) => invocation.out = Some(PathBuf::from(value)),
                None => logerr!("[diag] --out 用法：--out <路径>"),
            },
            "--set-pin" => {
                let target = args.next().cloned();
                let pinned = args.next().cloned().as_deref().and_then(parse_bool);
                match (target, pinned) {
                    (Some(target), Some(pinned)) => invocation.commands.push(Command::SetPin {
                        target: if target == "auto" {
                            PinTarget::Auto
                        } else {
                            PinTarget::Id(target)
                        },
                        pinned,
                    }),
                    // 参数不完整不静默吞：脚本拼错了要一眼看到
                    _ => logerr!("[diag] --set-pin 用法：--set-pin <note_id|auto> <true|false>"),
                }
            }
            "--delete-note" => match args.next() {
                Some(id) => invocation.commands.push(Command::DeleteNote(id.clone())),
                None => logerr!("[diag] --delete-note 用法：--delete-note <note_id>"),
            },
            other => {
                // 兼容 `--out=<路径>` 写法
                if let Some(value) = other.strip_prefix("--out=") {
                    invocation.out = Some(PathBuf::from(value));
                }
            }
        }
    }

    invocation.has_command().then_some(invocation)
}

/// `true/false` 也接受 1/0、on/off、yes/no（脚本里两种写法都常见）
fn parse_bool(raw: &str) -> Option<bool> {
    match raw.to_ascii_lowercase().as_str() {
        "true" | "1" | "on" | "yes" => Some(true),
        "false" | "0" | "off" | "no" => Some(false),
        _ => None,
    }
}

// ---------------------------------------------------------------- 输出路径

/// `--dump` 的默认路径：`%TEMP%\sticky-dump.json`
pub fn default_dump_path() -> PathBuf {
    std::env::temp_dir().join("sticky-dump.json")
}

/// `--check` 的两份输出：人读 txt + 机器读 json（契约固定路径）
pub fn check_paths() -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir();
    (dir.join("sticky-check.txt"), dir.join("sticky-check.json"))
}

// ---------------------------------------------------------------- dump 契约

/// 窗口矩形（物理像素）。字段名按契约是 `w` / `h`，别改成 width/height。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientSize {
    pub w: i32,
    pub h: i32,
}

/// 数据侧的几何：键名是 `width` / `height`（和 store.json 的 `bounds` 完全一致）
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl From<WindowGeometry> for Bounds {
    fn from(geometry: WindowGeometry) -> Self {
        Self {
            x: geometry.x,
            y: geometry.y,
            width: geometry.width,
            height: geometry.height,
        }
    }
}

/// 前台窗口
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Foreground {
    /// 窗口句柄；没有前台窗口时是 0
    pub hwnd: isize,
    pub class: String,
    pub title: String,
    /// 是否属于本进程
    pub is_ours: bool,
    /// 在可见顶层窗口 z 序里的序号（0 = 最前）；不在枚举里时为 null
    pub z: Option<usize>,
}

/// 数据侧的便签条目（只放脚本断言需要的字段）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NoteEntry {
    pub id: String,
    pub title: String,
    pub pinned: bool,
    pub collapsed: bool,
    pub visible: bool,
    pub bounds: Option<Bounds>,
}

impl NoteEntry {
    /// 从 store 里的便签生成本条目
    pub fn from_note(note: &crate::store::Note) -> Self {
        Self {
            id: note.id.clone(),
            title: note.title.clone(),
            pinned: note.pinned,
            collapsed: note.collapsed,
            visible: note.visible,
            bounds: note.bounds.map(Bounds::from),
        }
    }
}

/// 窗口侧的一条记录
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WindowEntry {
    /// `note-<id>` / `settings-<id>`
    pub label: String,
    pub note_id: String,
    pub hwnd: isize,
    /// 十六进制字符串，形如 `0x40118`
    pub exstyle: String,
    pub topmost: bool,
    pub noactivate: bool,
    pub toolwindow: bool,
    pub owner_hwnd: isize,
    pub owner_class: String,
    /// owner 的 owner 类名。
    ///
    /// 契约第 4 节的样例没写这个键，但旧版 dump 一直有它（影子 owner 模型下
    /// 便签 owner 是 `Static`、影子的 owner 才是 `Progman`），回归脚本可能按它断言，
    /// 且 win 层 `diag::WindowInfo` 也明确按这个名字给数据 —— 所以保留，别删。
    pub owner_owner_class: String,
    pub class: String,
    pub title: String,
    pub visible: bool,
    pub iconic: bool,
    pub focused: bool,
    pub rect: Rect,
    pub client: ClientSize,
    /// z 序序号（0 = 最前）；隐藏窗口为 null
    pub z: Option<usize>,
    pub z_total: usize,
}

/// 窗口采集结果：win 层填这三块，`Dump::from_parts` 负责拼到数据侧上。
///
/// 字段一一对应 `win::diag` 的产出，app 层只需做一次 `map`：
///
/// ```ignore
/// use crate::win::diag;
/// let (windows, foreground) = diag::collect(&hws);           // (Vec<WindowInfo>, ForegroundInfo)
/// let parts = cli::WindowParts {
///     dpi_awareness: diag::dpi_awareness(),
///     foreground: cli::Foreground {
///         hwnd: foreground.hwnd, class: foreground.class, title: foreground.title,
///         is_ours: foreground.is_ours, z: foreground.z,
///     },
///     windows: windows.into_iter().map(|w| cli::WindowEntry {
///         label: w.label, note_id: w.note_id, hwnd: w.hwnd, exstyle: w.exstyle,
///         topmost: w.topmost, noactivate: w.noactivate, toolwindow: w.toolwindow,
///         owner_hwnd: w.owner_hwnd, owner_class: w.owner_class,
///         owner_owner_class: w.owner_owner_class, class: w.class, title: w.title,
///         visible: w.visible, iconic: w.iconic, focused: w.focused,
///         rect: cli::Rect { x: w.rect.x, y: w.rect.y, w: w.rect.w, h: w.rect.h },
///         client: cli::ClientSize { w: w.client.w, h: w.client.h },
///         z: w.z, z_total: w.z_total,
///     }).collect(),
/// };
/// let dump = cli::Dump::from_parts(&store, &store_path, portable, parts);
/// ```
#[derive(Debug, Clone, Default)]
pub struct WindowParts {
    pub dpi_awareness: String,
    pub foreground: Foreground,
    pub windows: Vec<WindowEntry>,
}

/// `--dump` 的完整输出。构造后交给 app 层填窗口数据。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Dump {
    /// 本地时间 + 时区偏移，形如 `2026-11-21T01:53:03+08:00`
    pub timestamp: String,
    pub pid: u32,
    /// 例如 `per-monitor-v2`
    pub dpi_awareness: String,
    pub store_path: String,
    pub portable: bool,
    /// 矩形单位；恒为 `"physical"`
    pub units: String,
    pub foreground: Foreground,
    pub notes: Vec<NoteEntry>,
    pub windows: Vec<WindowEntry>,
    /// 失败的断言摘要（`--check` 与它同源）
    pub violations: Vec<String>,
}

impl Dump {
    /// 只填数据侧；窗口数据由 [`WindowProbe`] 或 [`Dump::set_windows`] 补
    pub fn from_store(store: &Store, store_path: &Path, portable: bool) -> Self {
        Self {
            timestamp: crate::store::local_timestamp_iso8601(),
            pid: std::process::id(),
            dpi_awareness: String::new(),
            store_path: store_path.display().to_string(),
            portable,
            units: "physical".to_string(),
            foreground: Foreground::default(),
            notes: store.notes.iter().map(NoteEntry::from_note).collect(),
            windows: Vec::new(),
            violations: Vec::new(),
        }
    }

    /// 从 win 层采集器一次性组装（app 层推荐用这个）
#[allow(dead_code)] // 基于 WindowProbe 的组装入口；app 走 from_parts，两者并存
    pub fn collect(
        store: &Store,
        store_path: &Path,
        portable: bool,
        probe: &dyn WindowProbe,
    ) -> Self {
        let mut dump = Self::from_store(store, store_path, portable);
        dump.dpi_awareness = probe.dpi_awareness();
        dump.foreground = probe.foreground();
        dump.windows = probe.windows();
        dump
    }

    /// 直接把 win 层 [`WindowParts`] 拼到数据侧上（不需要实现 trait 的场合用这个）
    pub fn from_parts(
        store: &Store,
        store_path: &Path,
        portable: bool,
        parts: WindowParts,
    ) -> Self {
        let mut dump = Self::from_store(store, store_path, portable);
        dump.dpi_awareness = parts.dpi_awareness;
        dump.foreground = parts.foreground;
        dump.windows = parts.windows;
        dump
    }

#[allow(dead_code)] // 分步组装入口，与 from_parts 二选一
    pub fn set_windows(&mut self, windows: Vec<WindowEntry>) {
        self.windows = windows;
    }

    pub fn with_violations(mut self, violations: Vec<String>) -> Self {
        self.violations = violations;
        self
    }

    /// 序列化成 JSON 值（键名即契约，顺序无关）
#[allow(dead_code)] // 测试断言用；落盘走 write_to
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    /// 序列化成两空格缩进的 JSON 文本（人为可读，脚本无所谓）
#[allow(dead_code)] // 调试/手工排查用
    pub fn to_json_string(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_string())
    }

    /// 写到文件（目录不存在会自动创建）
    pub fn write_to(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| format!("序列化失败：{e}"))?;
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                std::fs::create_dir_all(dir)
                    .map_err(|e| format!("创建目录 {} 失败：{e}", dir.display()))?;
            }
        }
        std::fs::write(path, json).map_err(|e| format!("写入 {} 失败：{e}", path.display()))
    }
}

/// win 层实现这个 trait，app 层就能一行组装出完整 dump。
///
/// 边界：**窗口枚举 / z 序 / exstyle 解码全在 win 层**（那边有 HWND 与 EnumWindows），
/// cli.rs 只定义数据结构、不碰任何 Win32 API。
#[allow(dead_code)] // 给 win 层的可选实现入口；当前 app 走 from_parts
pub trait WindowProbe {
    /// DPI 感知级别，例如 `per-monitor-v2`
    fn dpi_awareness(&self) -> String;
    fn foreground(&self) -> Foreground;
    fn windows(&self) -> Vec<WindowEntry>;
}

// ---------------------------------------------------------------- 检查结果

/// 单条不变量的结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckItem {
    /// 稳定 slug，脚本按它取结果
    pub id: String,
    pub name: String,
    /// `"pass"` | `"fail"` | `"skip"`
    pub status: String,
    pub detail: String,
}

impl CheckItem {
    pub fn new(id: &str, name: &str, status: &str, detail: impl Into<String>) -> Self {
        Self {
            id: id.to_string(),
            name: name.to_string(),
            status: status.to_string(),
            detail: detail.into(),
        }
    }

#[allow(dead_code)] // 与 fail/skip 对称的构造器，测试在用
    pub fn pass(id: &str, name: &str, detail: impl Into<String>) -> Self {
        Self::new(id, name, "pass", detail)
    }

#[allow(dead_code)] // 同上
    pub fn fail(id: &str, name: &str, detail: impl Into<String>) -> Self {
        Self::new(id, name, "fail", detail)
    }

#[allow(dead_code)] // 同上
    pub fn skip(id: &str, name: &str, detail: impl Into<String>) -> Self {
        Self::new(id, name, "skip", detail)
    }

    fn is_fail(&self) -> bool {
        self.status == "fail"
    }
}

/// `--check` 的汇总结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckReport {
    pub ok: bool,
    pub passed: usize,
    pub total: usize,
    pub checks: Vec<CheckItem>,
}

impl CheckReport {
    /// `skip` 不算失败（与旧版一致：skip 计入 passed）
    pub fn new(checks: Vec<CheckItem>) -> Self {
        let total = checks.len();
        let passed = checks.iter().filter(|item| !item.is_fail()).count();
        Self {
            ok: passed == total,
            passed,
            total,
            checks,
        }
    }

    pub fn violations(&self) -> Vec<String> {
        self.checks
            .iter()
            .filter(|item| item.is_fail())
            .map(|item| format!("{}：{}", item.name, item.detail))
            .collect()
    }

    /// 退出码
    pub fn exit_code(&self) -> i32 {
        if self.ok {
            EXIT_OK
        } else {
            EXIT_VIOLATION
        }
    }
}

/// 写 `%TEMP%\sticky-check.txt` + `.json`（契约第 4 节）。
///
/// 同时把这份 dump 一并落盘，失败时能直接贴 JSON。
pub fn write_check_files(
    dump: &Dump,
    report: &CheckReport,
    dump_path: &Path,
) -> Result<(), String> {
    dump.write_to(dump_path)?;

    let (txt_path, json_path) = check_paths();
    let violations = report.violations();

    // 人读版本
    let mut text = String::new();
    text.push_str("rust-sticky-notes 窗口层级不变量检查\n");
    text.push_str(&format!("时间：{}\n", dump.timestamp));
    text.push_str(&format!("进程：{}\n", dump.pid));
    text.push_str(&format!("数据：{}\n", dump.store_path));
    text.push_str(&format!(
        "前台：hwnd={} class=\"{}\" title=\"{}\" is_ours={} z={}\n",
        dump.foreground.hwnd,
        dump.foreground.class,
        dump.foreground.title,
        dump.foreground.is_ours,
        dump.foreground
            .z
            .map(|z| z.to_string())
            .unwrap_or_else(|| "null".to_string())
    ));
    text.push_str(&format!("dump：{}\n\n", dump_path.display()));
    for (index, item) in report.checks.iter().enumerate() {
        text.push_str(&format!(
            "[{}] {}/{} {}：{}\n",
            item.status.to_uppercase(),
            index + 1,
            report.total,
            item.name,
            item.detail
        ));
    }
    text.push('\n');
    if report.ok {
        text.push_str(&format!("PASS {}/{}\n", report.passed, report.total));
    } else {
        text.push_str(&format!("FAIL: {}\n", violations.join("；")));
    }
    std::fs::write(&txt_path, text)
        .map_err(|e| format!("写入 {} 失败：{e}", txt_path.display()))?;

    // 机器读版本
    let json = serde_json::json!({
        "timestamp": dump.timestamp,
        "pid": dump.pid,
        "ok": report.ok,
        "passed": report.passed,
        "total": report.total,
        "store_path": dump.store_path,
        "dump_path": dump_path.display().to_string(),
        "checks": report.checks,
        "violations": violations,
    });
    let pretty = serde_json::to_string_pretty(&json).map_err(|e| format!("序列化失败：{e}"))?;
    std::fs::write(&json_path, pretty)
        .map_err(|e| format!("写入 {} 失败：{e}", json_path.display()))?;

    Ok(())
}

// ---------------------------------------------------------------- 提示

/// `--check` / `--dump` 完成后的提示。
///
/// 先写 `app.log`（[`crate::log`]），再**尽力**回显到调用方终端。
///
/// 回显走 `AttachConsole(ATTACH_PARENT_PROCESS)` 而不是 stdout：exe 是 windows
/// 子系统，没有自己的控制台，但父进程（cmd / PowerShell / 脚本）有。附不上
/// （从资源管理器双击、或命令被转发给已在跑的实例）就安静返回——判定依据始终
/// 是结果文件，不是这行字。
///
/// **不要改成 MessageBox**：`--exit-after-dump` 会等它点掉才退出，
/// 脚本和回归用例会被一个模态框卡死。
#[cfg(windows)]
pub fn console_notice(line: &str) {
    logln!("{line}");

    mod console {
        pub type Handle = *mut core::ffi::c_void;

        pub const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
        pub const STD_OUTPUT_HANDLE: u32 = 0xFFFF_FFF5;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            pub fn AttachConsole(process_id: u32) -> i32;
            pub fn FreeConsole() -> i32;
            pub fn GetStdHandle(stdhandle: u32) -> Handle;
            pub fn WriteConsoleW(
                handle: Handle,
                buffer: *const u16,
                length: u32,
                written: *mut u32,
                reserved: *mut core::ffi::c_void,
            ) -> i32;
        }
    }

    let wide: Vec<u16> = line.encode_utf16().collect();
    unsafe {
        if console::AttachConsole(console::ATTACH_PARENT_PROCESS) == 0 {
            return;
        }
        let handle = console::GetStdHandle(console::STD_OUTPUT_HANDLE);
        if !handle.is_null() {
            let mut written = 0u32;
            let _ = console::WriteConsoleW(
                handle,
                wide.as_ptr(),
                wide.len() as u32,
                &mut written,
                core::ptr::null_mut(),
            );
        }
        let _ = console::FreeConsole();
    }
}

#[cfg(not(windows))]
pub fn console_notice(line: &str) {
    logln!("{line}");
}

// ---------------------------------------------------------------- 单实例转发用的小工具

/// 让 app 层能把"单实例转发过来的 argv"统一走同一套解析。
///
/// 转发的是**原始 argv**（不是解析后的命令），因为相对路径 `--out` 必须按
/// 发起命令那个进程的 cwd 解析，已运行实例的 cwd 可能完全不同（比如从资源管理器启动）。
pub fn relocate_relative_out(invocation: &mut Invocation, caller_cwd: &Path) {
    if let Some(out) = invocation.out.take() {
        invocation.out = Some(if out.is_absolute() {
            out
        } else {
            caller_cwd.join(out)
        });
    }
}

/// 把 IPC 收到的 argv 交给解析器，等价于"另一台进程帮我按了回车"
pub fn parse_forwarded(argv: &[String]) -> Option<Invocation> {
    parse(argv)
}

/// 测试/调试用：把参数列表直接当 argv 解析（不含 exe 名）
#[cfg(test)] // 只服务于单元测试
pub fn parse_args(args: &[&str]) -> Option<Invocation> {
    let mut argv: Vec<String> = vec!["slint-notes".to_string()];
    argv.extend(args.iter().map(|arg| arg.to_string()));
    parse(&argv)
}

/// 单实例通道里传的是 argv，这里做一个空实现的类型别名，避免 app 层重复写 mpsc 类型
#[allow(dead_code)] // 保留给 app 层将来直接引用 mpsc 通道类型
pub type ArgvReceiver = mpsc::Receiver<Vec<String>>;

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Option<Invocation> {
        parse_args(list)
    }

    #[test]
    fn no_command_returns_none() {
        assert!(args(&[]).is_none());
        // 只有输出路径不算命令
        assert!(args(&["--out", "x.json"]).is_none());
        assert!(args(&["--exit-after-dump"]).is_none());
    }

    #[test]
    fn parses_dump_and_check() {
        let dump = args(&["--dump"]).unwrap();
        assert_eq!(dump.commands, vec![Command::Dump]);
        assert_eq!(dump.dump_path(), default_dump_path());

        let dump = args(&["--dump", "--out", r"C:\tmp\d.json"]).unwrap();
        assert_eq!(dump.out.as_deref(), Some(Path::new(r"C:\tmp\d.json")));
        assert!(dump.has_diagnostic());

        // --out= 写法
        let dump = args(&["--dump", "--out=a.json"]).unwrap();
        assert_eq!(dump.out.as_deref(), Some(Path::new("a.json")));

        let check = args(&["--check", "--exit-after-dump"]).unwrap();
        assert!(check.wants_check());
        assert!(check.exit_after_dump);
    }

    #[test]
    fn parses_set_pin_variants() {
        let invocation = args(&["--set-pin", "auto", "true"]).unwrap();
        assert_eq!(
            invocation.commands,
            vec![Command::SetPin {
                target: PinTarget::Auto,
                pinned: true
            }]
        );

        for (raw, expected) in [("1", true), ("on", true), ("no", false), ("FALSE", false)] {
            let invocation = args(&["--set-pin", "abc-123", raw]).unwrap();
            assert_eq!(
                invocation.commands,
                vec![Command::SetPin {
                    target: PinTarget::Id("abc-123".to_string()),
                    pinned: expected
                }]
            );
        }

        // 参数不全：不产生命令（stderr 有提示），不能静默变成半条
        assert!(args(&["--set-pin", "auto"]).is_none());
        assert!(args(&["--set-pin", "auto", "maybe"]).is_none());
    }

    #[test]
    fn keeps_argv_order_for_batches() {
        let invocation = args(&[
            "--new-note",
            "--set-pin",
            "auto",
            "true",
            "--delete-note",
            "n2",
            "--dump",
            "--exit-after-dump",
        ])
        .unwrap();
        assert_eq!(
            invocation.commands,
            vec![
                Command::NewNote,
                Command::SetPin {
                    target: PinTarget::Auto,
                    pinned: true
                },
                Command::DeleteNote("n2".to_string()),
                Command::Dump,
            ]
        );
        assert!(invocation.exit_after_dump);
    }

    #[test]
    fn relocates_relative_out_against_caller_cwd() {
        let mut invocation = args(&["--dump", "--out", "rel.json"]).unwrap();
        relocate_relative_out(&mut invocation, Path::new(r"D:\work"));
        assert_eq!(invocation.out.as_deref(), Some(Path::new(r"D:\work\rel.json")));

        // 绝对路径保持原样
        let mut absolute = args(&["--dump", "--out", r"C:\abs.json"]).unwrap();
        relocate_relative_out(&mut absolute, Path::new(r"D:\work"));
        assert_eq!(absolute.out.as_deref(), Some(Path::new(r"C:\abs.json")));
    }

    #[test]
    fn dump_json_uses_contract_keys() {
        let mut store = Store::default();
        let mut note = crate::store::Note::default();
        note.id = "n1".to_string();
        note.title = "标题".to_string();
        note.pinned = true;
        note.bounds = Some(WindowGeometry {
            x: 1,
            y: 2,
            width: 640,
            height: 840,
        });
        store.notes.push(note);

        let mut dump = Dump::from_store(&store, Path::new(r"C:\store.json"), false);
        dump.foreground = Foreground {
            hwnd: 42,
            class: "Chrome_WidgetWin_1".to_string(),
            title: "前台".to_string(),
            is_ours: false,
            z: Some(0),
        };
        dump.set_windows(vec![WindowEntry {
            label: "note-n1".to_string(),
            note_id: "n1".to_string(),
            hwnd: 7,
            exstyle: "0x40118".to_string(),
            topmost: true,
            noactivate: false,
            toolwindow: false,
            owner_hwnd: 1,
            owner_class: "Progman".to_string(),
            owner_owner_class: String::new(),
            class: "SlintNote".to_string(),
            title: "标题".to_string(),
            visible: true,
            iconic: false,
            focused: false,
            rect: Rect {
                x: 1,
                y: 2,
                w: 640,
                h: 840,
            },
            client: ClientSize { w: 640, h: 840 },
            z: Some(1),
            z_total: 25,
        }]);

        let value = dump.to_json();
        let text = serde_json::to_string(&value).unwrap();

        // 顶层键名
        for key in [
            "timestamp",
            "pid",
            "dpi_awareness",
            "store_path",
            "portable",
            "units",
            "foreground",
            "notes",
            "windows",
            "violations",
        ] {
            assert!(text.contains(&format!("\"{key}\"")), "缺顶层键 {key}");
        }
        assert_eq!(value["units"], "physical");
        // 便签条目键名：bounds 用 width/height
        assert_eq!(value["notes"][0]["bounds"]["width"], 640);
        assert_eq!(value["notes"][0]["pinned"], true);
        // 窗口条目：rect 用 w/h，client 也是 w/h
        assert_eq!(value["windows"][0]["rect"]["w"], 640);
        assert_eq!(value["windows"][0]["client"]["h"], 840);
        assert_eq!(value["windows"][0]["note_id"], "n1");
        assert_eq!(value["windows"][0]["exstyle"], "0x40118");
        assert_eq!(value["windows"][0]["z_total"], 25);
        assert_eq!(value["foreground"]["is_ours"], false);
    }

    #[test]
    fn check_report_counts_skip_as_passed() {
        let report = CheckReport::new(vec![
            CheckItem::pass("a", "甲", "ok"),
            CheckItem::skip("b", "乙", "没有可比的窗口"),
        ]);
        assert!(report.ok);
        assert_eq!(report.exit_code(), EXIT_OK);

        let failed = CheckReport::new(vec![
            CheckItem::pass("a", "甲", "ok"),
            CheckItem::fail("b", "乙", "置顶不一致"),
        ]);
        assert!(!failed.ok);
        assert_eq!(failed.exit_code(), EXIT_VIOLATION);
        assert_eq!(failed.violations(), vec!["乙：置顶不一致".to_string()]);
    }
}
