//! 窗口 / 数据状态快照与层级不变量断言（`--dump` / `--check` 的实现）。
//!
//! 目标：把"窗口层级对不对"从"人眼看截图"变成**机器可读的 JSON + 可断言的布尔值**。
//! 这里只**读**状态，绝不改层级——改层级统一走 `super::window` / `super::layer`。
//!
//! 采集口径（脚本依赖这些约定，改之前先看 02-contract.md 第 4 节）：
//! - `z` 来自 `EnumWindows` 的**全体可见顶层窗口**序号，0 = 最前；
//!   不在该枚举里的窗口（被隐藏 / 最小化到托盘）写 `None`（序列化成 `null`）；
//! - `exstyle` 是十六进制字符串，同时把 TOPMOST / NOACTIVATE / TOOLWINDOW 解成布尔字段；
//! - `owner_class` 用 `GetClassNameW` 取，用来确认 owner 仍是 `Progman`；
//! - 所有矩形都是**物理像素**（顶层 `"units": "physical"`）。
//!
//! **本模块不做序列化**：只返回结构体，JSON 由 `cli` 层负责。字段名以 02-contract.md
//! 第 4 节为准，改字段名会直接打挂回归脚本。
//!
//! 结构分层：数据类型与 6 条不变量判定是**纯 Rust**（任何平台都能编译、也能单测），
//! 只有 Win32 采集部分 `#[cfg(windows)]`；非 Windows 给空采集结果。

use std::collections::HashMap;

/// 几何容差（物理像素）：`--check` 第 5 条允许的误差
pub const GEOMETRY_TOLERANCE: i32 = 2;

/// 折叠态高度（逻辑像素）——折叠态高度不变量的比对基准。
///
/// ⚠️ **三处必须同源**（改一处就要改另外两处，契约 02 §2 第 1 条）：
/// - 这里（`--check` 的判据）
/// - `ui/theme.slint` 的 `Metrics.bar-height: 40px`（视觉：标题栏 = 折叠态高度）
/// - `src/app.rs` 的 `COLLAPSED_HEIGHT_PX: f32 = 40.0`（建窗时的实际尺寸）
///
/// 当前三处都是 40，一致；但 Slint 常量无法跨语言引用，只能靠注释 + 本断言兜底
/// （真跑起来折叠态高度对不上时，第 5 条会直接 FAIL 指出来）。
pub const COLLAPSED_HEIGHT_PX: i32 = 40;

// ---------------------------------------------------------------- 数据结构

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClientRect {
    pub w: i32,
    pub h: i32,
}

/// `store.json` 里保存的几何（物理像素）
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// 一条便签窗口的完整现场。
///
/// 字段名 = 02-contract.md 第 4 节 `windows[]` 里的键名（`diag` 只负责给数据，
/// `cli` 按这些名字序列化）。
#[derive(Debug, Clone, Default)]
pub struct WindowInfo {
    /// `note-<uuid>`；标签前缀由调用方给，这里不猜
    pub label: String,
    pub note_id: String,
    pub hwnd: isize,
    /// 十六进制字符串，形如 `"0x40118"`
    pub exstyle: String,
    pub topmost: bool,
    pub noactivate: bool,
    pub toolwindow: bool,
    pub owner_hwnd: isize,
    pub owner_class: String,
    /// owner 的 owner 类名（影子模型下便签 owner 是 `Static` 影子，影子的 owner 才是 `Progman`）
    pub owner_owner_class: String,
    pub class: String,
    pub title: String,
    pub visible: bool,
    pub iconic: bool,
    pub focused: bool,
    pub rect: Rect,
    pub client: ClientRect,
    /// 该窗口自己的 DPI 缩放（`GetDpiForWindow(hwnd) / 96.0`）。
    ///
    /// **按窗口各取各的**：混合 DPI 的多显示器上，两个便签可能分处 150% / 200% 屏，
    /// 用进程级单一 scale 会把折叠态高度断言算错。采集不到（非 Windows / 窗口已销毁）
    /// 时是 `0.0`，判定侧按 1.0 兜底。
    ///
    /// 注意：这个字段**不进** `--dump` 的 JSON（`cli::WindowEntry` 有自己的字段映射，
    /// 契约 §4 的键名不得改），只服务于 `--check`。
    pub scale: f64,
    /// 可见顶层窗口枚举里的序号（0 = 最前）；不在枚举里就是 `None`
    pub z: Option<usize>,
    pub z_total: usize,
}

/// 前台窗口现场
#[derive(Debug, Clone, Default)]
pub struct ForegroundInfo {
    /// 没有前台窗口时是 0
    pub hwnd: isize,
    pub class: String,
    pub title: String,
    /// 是否属于本进程（自己的便签窗口）
    pub is_ours: bool,
    /// 在 z 序里的序号；不在可见顶层窗口枚举里时为 `None`
    pub z: Option<usize>,
}

/// 数据侧的便签（字段刻意保持精简：脚本只断言这几个）
///
/// `visible` 是给第 6 条不变量用的：`visible=false` 的便签（启动时被隐藏、没建窗口）
/// 允许没有窗口，其余便签必须恰好有一个窗口。
#[derive(Debug, Clone, Default)]
pub struct NoteInfo {
    pub id: String,
    pub title: String,
    pub pinned: bool,
    pub collapsed: bool,
    pub visible: bool,
    pub bounds: Option<Bounds>,
}

/// 单条不变量的结果
#[derive(Debug, Clone)]
pub struct CheckItem {
    /// 稳定 slug，脚本按它取结果
    pub id: &'static str,
    pub name: &'static str,
    /// "pass" | "fail" | "skip"
    pub status: &'static str,
    pub detail: String,
}

/// 一份完整快照：`--dump` 原样写进 JSON，`--check` 用它做断言。
///
/// `store_path` / `portable` / `notes` 由调用方填（`diag` 不碰数据层）。
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub timestamp: String,
    pub pid: u32,
    pub dpi_awareness: String,
    pub store_path: String,
    pub portable: bool,
    pub units: &'static str,
    pub foreground: ForegroundInfo,
    pub notes: Vec<NoteInfo>,
    pub windows: Vec<WindowInfo>,
    /// 失败的断言摘要（`--check` 的 violations 与它同源）
    pub violations: Vec<String>,
}

impl Snapshot {
    /// 新建一个只填了窗口采集部分的空壳（`notes` / `store_path` 由调用方补）。
    pub fn empty() -> Self {
        Self {
            timestamp: String::new(),
            pid: std::process::id(),
            dpi_awareness: String::new(),
            store_path: String::new(),
            portable: false,
            units: "physical",
            foreground: ForegroundInfo::default(),
            notes: Vec::new(),
            windows: Vec::new(),
            violations: Vec::new(),
        }
    }

    /// 把「便签窗口列表」灌进快照（`(label, note_id, hwnd)`），并采集全部只读字段。
#[allow(dead_code)] // 一步式灌入助手；app 分步填以便复用同一份采集结果
    pub fn fill_windows(&mut self, windows: &[(String, String, isize)]) {
        let (collected, foreground) = collect(windows);
        self.windows = collected;
        self.foreground = foreground;
    }
}

/// `--check` 的汇总：总条数、通过条数（skip 也算通过）、是否全过。
#[derive(Debug, Clone)]
pub struct CheckOutcome {
    pub ok: bool,
    pub passed: usize,
    pub total: usize,
    pub checks: Vec<CheckItem>,
}

impl CheckOutcome {
    pub fn from_checks(checks: Vec<CheckItem>) -> Self {
        let total = checks.len();
        // 契约：SKIP 也计入通过（例如前台恰好是便签自己）
        let passed = checks.iter().filter(|item| item.status != "fail").count();
        Self {
            ok: passed == total,
            passed,
            total,
            checks,
        }
    }

    /// 失败项的人类可读摘要，写进 `--dump` 的 `violations` 或 `--check` 的 txt。
    pub fn violations(&self) -> Vec<String> {
        self.checks
            .iter()
            .filter(|item| item.status == "fail")
            .map(|item| format!("{}：{}", item.name, item.detail))
            .collect()
    }
}

/// 跑一遍断言并把 `violations` 填进快照（原地）。
pub fn run_checks(snapshot: &mut Snapshot) -> CheckOutcome {
    let outcome = CheckOutcome::from_checks(evaluate(snapshot));
    snapshot.violations = outcome.violations();
    outcome
}

// ---------------------------------------------------------------- 不变量（纯逻辑）

/// 6 条层级不变量。任何一条 fail 都会进 `violations`。
///
/// 契约见 02-contract.md 第 3 节。
pub fn evaluate(snapshot: &Snapshot) -> Vec<CheckItem> {
    vec![
        check_pin_consistency(snapshot),
        check_owner_progman(snapshot),
        check_no_cover_foreground(snapshot),
        check_pinned_on_top(snapshot),
        check_geometry(snapshot),
        check_window_data_match(snapshot),
    ]
}

/// 按 id 取便签
fn note_of<'a>(snapshot: &'a Snapshot, id: &str) -> Option<&'a NoteInfo> {
    snapshot.notes.iter().find(|note| note.id == id)
}

/// 1. 置顶一致：数据里的 pinned 必须等于窗口上真实的 `WS_EX_TOPMOST`
fn check_pin_consistency(snapshot: &Snapshot) -> CheckItem {
    let mut bad = Vec::new();
    let mut checked = 0;

    for window in &snapshot.windows {
        let Some(note) = note_of(snapshot, &window.note_id) else {
            continue;
        };
        checked += 1;
        if note.pinned != window.topmost {
            bad.push(format!(
                "{} 数据 pinned={} 但窗口 topmost={}（exstyle={}）",
                window.label, note.pinned, window.topmost, window.exstyle
            ));
        }
    }

    if !bad.is_empty() {
        return fail("pin_consistency", "置顶一致", bad.join("；"));
    }
    CheckItem {
        id: "pin_consistency",
        name: "置顶一致",
        status: if checked == 0 { "skip" } else { "pass" },
        detail: if checked == 0 {
            "没有可校验的便签窗口".to_string()
        } else {
            format!("{checked} 张便签的 pinned 与 WS_EX_TOPMOST 一致")
        },
    }
}

/// 2. owner 链正确：owner 必须是 `Progman`，或「影子窗口 → Progman」。
///
/// 影子 owner 是旧工程的备选模型（每条便签挂各自的 1×1 屏幕外 `Static` 以图拆开 owner 组）。
/// 新实现沿用「直挂 Progman + `WM_WINDOWPOSCHANGING` 冻结」（旧工程最终选的是这条），
/// 但断言保留两种形态，免得以后真要换模型时脚本全红。
fn check_owner_progman(snapshot: &Snapshot) -> CheckItem {
    let mut bad = Vec::new();
    let mut direct = 0;
    let mut shadowed = 0;

    for window in &snapshot.windows {
        if window.owner_class == "Progman" {
            direct += 1;
        } else if window.owner_class == "Static" && window.owner_owner_class == "Progman" {
            shadowed += 1;
        } else {
            bad.push(format!(
                "{} owner=\"{}\"（owner 的 owner=\"{}\"），期望 Progman 或 Static→Progman",
                window.label, window.owner_class, window.owner_owner_class
            ));
        }
    }

    if !bad.is_empty() {
        return fail("owner_progman", "owner 链正确", bad.join("；"));
    }
    CheckItem {
        id: "owner_progman",
        name: "owner 链正确",
        status: if snapshot.windows.is_empty() {
            "skip"
        } else {
            "pass"
        },
        detail: format!(
            "{} 个便签窗口：{shadowed} 个走影子 Static→Progman，{direct} 个直挂 Progman",
            snapshot.windows.len()
        ),
    }
}

/// 3. 不越界：**未置顶便签不得压住前台窗口**
///
/// 例外：
/// - 这张窗口自己就是前台窗口；
/// - 前台是本进程窗口（便签被激活）；
/// - **前台是桌面本身**（`Progman` / `WorkerW`）——这正是按 Win+D 之后的状态，
///   此时便签浮在桌面上是**期望行为**（抗 Win+D 生效的证据），不是越界。
///
/// 第三条是本工程相对旧实现补的：旧版没有这个例外，实测按 Win+D 后跑 `--check`
/// 会把「抗 Win+D 正常工作」误报成违约。
fn check_no_cover_foreground(snapshot: &Snapshot) -> CheckItem {
    let fg = &snapshot.foreground;
    if fg.hwnd == 0 {
        return skip("no_cover_foreground", "不越界", "没有前台窗口，跳过");
    }
    if fg.is_ours {
        return skip(
            "no_cover_foreground",
            "不越界",
            "前台是本进程的窗口（便签被激活），本条不适用",
        );
    }
    if is_desktop_class(&fg.class) {
        return skip(
            "no_cover_foreground",
            "不越界",
            format!(
                "前台是桌面本身（{}），便签浮在桌面上正是抗 Win+D 的期望结果，本条不适用",
                fg.class
            ),
        );
    }
    let Some(fg_z) = fg.z else {
        return skip(
            "no_cover_foreground",
            "不越界",
            format!("前台窗口 {} 不在可见顶层窗口枚举里，无法比较 z", fg.class),
        );
    };

    let mut bad = Vec::new();
    let mut checked = Vec::new();
    for window in &snapshot.windows {
        let Some(note) = note_of(snapshot, &window.note_id) else {
            continue;
        };
        if note.pinned || !window.visible {
            continue;
        }
        match window.z {
            Some(z) if z > fg_z => checked.push(format!("{} z={z}", window.label)),
            Some(z) => bad.push(format!(
                "{} 未置顶但 z={z} 比前台窗口 z={fg_z} 更靠前（会盖住前台应用）",
                window.label
            )),
            None => {}
        }
    }

    if !bad.is_empty() {
        return fail("no_cover_foreground", "不越界", bad.join("；"));
    }
    CheckItem {
        id: "no_cover_foreground",
        name: "不越界",
        status: if checked.is_empty() { "skip" } else { "pass" },
        detail: if checked.is_empty() {
            "没有可见的未置顶便签窗口".to_string()
        } else {
            format!(
                "未置顶便签 {} 均在前台窗口（{} z={fg_z}）之下",
                checked.join("、"),
                fg.class
            )
        },
    }
}

/// 4. 置顶在最前：所有置顶窗口的 z 都小于所有未置顶窗口的 z
fn check_pinned_on_top(snapshot: &Snapshot) -> CheckItem {
    let mut pinned = Vec::new();
    let mut unpinned = Vec::new();

    for window in &snapshot.windows {
        let Some(note) = note_of(snapshot, &window.note_id) else {
            continue;
        };
        let Some(z) = window.z else {
            continue;
        };
        if note.pinned {
            pinned.push((z, window.label.clone()));
        } else {
            unpinned.push((z, window.label.clone()));
        }
    }

    if pinned.is_empty() || unpinned.is_empty() {
        return skip(
            "pinned_on_top",
            "置顶在最前",
            format!(
                "只有{}置顶便签窗口，无法比较两段 z 序",
                if pinned.is_empty() { "未" } else { "" }
            ),
        );
    }

    let max_pinned = pinned.iter().max_by_key(|(z, _)| *z).unwrap().clone();
    let min_unpinned = unpinned.iter().min_by_key(|(z, _)| *z).unwrap().clone();
    if max_pinned.0 < min_unpinned.0 {
        CheckItem {
            id: "pinned_on_top",
            name: "置顶在最前",
            status: "pass",
            detail: format!(
                "置顶最靠后 z={}（{}）< 未置顶最靠前 z={}（{}）",
                max_pinned.0, max_pinned.1, min_unpinned.0, min_unpinned.1
            ),
        }
    } else {
        fail(
            "pinned_on_top",
            "置顶在最前",
            format!(
                "置顶窗口 {} z={} 落在未置顶窗口 {} z={} 之后",
                max_pinned.1, max_pinned.0, min_unpinned.1, min_unpinned.0
            ),
        )
    }
}

/// 5. 几何一致：展开态窗口的 rect 宽高 == bounds 宽高；折叠态高度 == 40 逻辑像素 × scale。
///
/// 只校验便签窗口（label 前缀 `note-`）：`settings-<id>` 面板窗口是另一套尺寸契约
/// （契约 02 §2 第 4 条，折叠成 40px 时面板仍需完整显示），拿便签 bounds 比它只会误报。
fn check_geometry(snapshot: &Snapshot) -> CheckItem {
    let mut bad = Vec::new();
    let mut expanded = 0;
    let mut collapsed = 0;
    let mut missing = Vec::new();

    for window in &snapshot.windows {
        if !window.label.starts_with("note-") {
            continue;
        }
        let Some(note) = note_of(snapshot, &window.note_id) else {
            continue;
        };

        // 折叠态：契约 §3 第 5 条 —— 高度必须是 40 逻辑像素对应的物理值。
        // 基准用 `rect.h` 而不是 `client.h`：无边框窗口实测两者相等，rect 更宽松，
        // 不会因为 1px 边缘差误报（旧版 collapsed_height_ok 也是 rect）。
        if note.collapsed {
            let scale = window_scale(window);
            let expected = expected_collapsed_height(scale);
            if collapsed_height_ok(window, scale) {
                collapsed += 1;
            } else {
                bad.push(format!(
                    "{} 折叠态 rect.h={} 与期望 {}px（{} 逻辑像素 × {:.2}）相差超过 {}px（client.h={}）",
                    window.label,
                    window.rect.h,
                    expected,
                    COLLAPSED_HEIGHT_PX,
                    scale,
                    GEOMETRY_TOLERANCE,
                    window.client.h
                ));
            }
            continue;
        }

        let Some(bounds) = note.bounds.as_ref() else {
            missing.push(window.label.clone());
            continue;
        };
        expanded += 1;
        let dw = (window.rect.w - bounds.width as i32).abs();
        let dh = (window.rect.h - bounds.height as i32).abs();
        if dw > GEOMETRY_TOLERANCE || dh > GEOMETRY_TOLERANCE {
            bad.push(format!(
                "{} rect={}x{} 与 bounds={}x{} 相差超过 {}px",
                window.label,
                window.rect.w,
                window.rect.h,
                bounds.width,
                bounds.height,
                GEOMETRY_TOLERANCE
            ));
        }
    }

    if !bad.is_empty() {
        return fail("geometry_match", "几何一致", bad.join("；"));
    }
    if expanded == 0 && collapsed == 0 {
        return skip("geometry_match", "几何一致", "没有可取几何的便签窗口");
    }
    let mut detail = format!(
        "{expanded} 张展开态 rect 与 bounds 一致（±{GEOMETRY_TOLERANCE}px），\
         {collapsed} 张折叠态高度符合 {COLLAPSED_HEIGHT_PX} 逻辑像素"
    );
    if !missing.is_empty() {
        detail.push_str(&format!("；{} 无 bounds 已跳过", missing.join("、")));
    }
    CheckItem {
        id: "geometry_match",
        name: "几何一致",
        status: "pass",
        detail,
    }
}

/// 6. 窗口与数据对得上：每个 id 恰好一个窗口，不多不少
///
/// `visible=false` 的便签允许没有窗口（启动时被隐藏、没建窗口），
/// 但它们也不能凭空多出窗口来；窗口指向未知便签一律算错。
fn check_window_data_match(snapshot: &Snapshot) -> CheckItem {
    let mut bad = Vec::new();
    let mut counts: HashMap<&str, usize> = HashMap::new();

    for window in &snapshot.windows {
        *counts.entry(window.note_id.as_str()).or_insert(0) += 1;
        if note_of(snapshot, &window.note_id).is_none() {
            bad.push(format!(
                "窗口 {} 指向的便签 {} 不在数据里",
                window.label, window.note_id
            ));
        }
    }
    for (id, count) in &counts {
        if *count > 1 {
            bad.push(format!("便签 {id} 对应 {count} 个窗口（应恰好 1 个）"));
        }
    }
    for note in &snapshot.notes {
        if note.visible && !counts.contains_key(note.id.as_str()) {
            bad.push(format!("便签 {}（{}）可见但没有窗口", note.id, note.title));
        }
    }

    if !bad.is_empty() {
        return fail("window_data_match", "窗口与数据对得上", bad.join("；"));
    }
    CheckItem {
        id: "window_data_match",
        name: "窗口与数据对得上",
        status: if snapshot.notes.is_empty() {
            "skip"
        } else {
            "pass"
        },
        detail: format!(
            "{} 张便签对应 {} 个窗口，id 一一对应",
            snapshot.notes.len(),
            snapshot.windows.len()
        ),
    }
}

/// 折叠态期望高度（物理像素）= `40 逻辑像素 × scale`（四舍五入）。
pub fn expected_collapsed_height(scale: f64) -> i32 {
    (COLLAPSED_HEIGHT_PX as f64 * scale).round() as i32
}

/// 取窗口自己的 DPI 缩放；采集失败（`scale <= 0`）时按 1.0 兜底。
fn window_scale(window: &WindowInfo) -> f64 {
    if window.scale.is_finite() && window.scale > 0.0 {
        window.scale
    } else {
        1.0
    }
}

/// 折叠态高度（物理像素）应等于 `40 逻辑像素 × scale`。
///
/// 判据口径（契约 §3 第 5 条）：
/// - 基准是窗口 **`rect.h`**（不是 `client.h`）。无边框窗口实测两者相等，
///   用 rect 更宽松：不因玻璃边缘 1px 差误报。
/// - `scale` 按**窗口自己**的 DPI 取（多显示器混合 DPI 下各窗不同），
///   不用进程级单一值——否则 150% 屏上的折叠便签会被 200% 屏的 scale 判错。
/// - 容差 [`GEOMETRY_TOLERANCE`]（2px），吸收 DPI 取整误差。
pub fn collapsed_height_ok(window: &WindowInfo, scale: f64) -> bool {
    let expected = expected_collapsed_height(scale);
    (window.rect.h - expected).abs() <= GEOMETRY_TOLERANCE
}

/// 这个窗口类名是不是「桌面本身」。
///
/// `Progman` 是桌面窗口；`WorkerW` 是 Win+D / 壁纸轮播时承载桌面的兄弟窗口。
/// 两者出现在前台 = 用户按了 Win+D 或点了桌面，此时便签浮在桌面上是**期望行为**。
pub fn is_desktop_class(class: &str) -> bool {
    class == "Progman" || class == "WorkerW"
}

fn fail(id: &'static str, name: &'static str, detail: impl Into<String>) -> CheckItem {
    CheckItem {
        id,
        name,
        status: "fail",
        detail: detail.into(),
    }
}

fn skip(id: &'static str, name: &'static str, detail: impl Into<String>) -> CheckItem {
    CheckItem {
        id,
        name,
        status: "skip",
        detail: detail.into(),
    }
}

// ---------------------------------------------------------------- Win32 采集

#[cfg(windows)]
mod platform {
    use windows::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows::Win32::UI::HiDpi::{
        AreDpiAwarenessContextsEqual, GetAwarenessFromDpiAwarenessContext, GetDpiForWindow,
        GetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetClientRect, GetForegroundWindow, GetWindow,
        GetWindowLongPtrW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible, GWL_EXSTYLE, GW_OWNER,
    };

    use super::{ClientRect, ForegroundInfo, Rect, WindowInfo};

    /// `WS_EX_TOPMOST`：真正在置顶层
    const EX_TOPMOST: isize = 0x0000_0008;
    /// `WS_EX_TOOLWINDOW`：不占任务栏的辅助窗口
    const EX_TOOLWINDOW: isize = 0x0000_0080;
    /// `WS_EX_NOACTIVATE`：点击不抢焦点
    const EX_NOACTIVATE: isize = 0x0800_0000;

    /// 采集一组窗口的现场，并按 z 排序（`None` 排最后）。
    pub fn collect_windows(windows: &[(String, String, isize)]) -> Vec<WindowInfo> {
        let zorder = top_level_windows();
        let fg = unsafe { GetForegroundWindow() };

        let mut out: Vec<WindowInfo> = windows
            .iter()
            .map(|(label, note_id, hwnd)| {
                build_window_info(
                    label,
                    note_id,
                    HWND(*hwnd as *mut core::ffi::c_void),
                    &zorder,
                    fg,
                )
            })
            .collect();

        // 按 z 排序（0 = 最前），隐藏窗口排最后：脚本可以直接取第一条当"最前面那张"
        out.sort_by(|a, b| match (a.z, b.z) {
            (Some(x), Some(y)) => x.cmp(&y).then_with(|| a.label.cmp(&b.label)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.label.cmp(&b.label),
        });
        out
    }

    /// 采集前台窗口。`ours` 是本进程内所有窗口的 hwnd（辅助判 `is_ours`，pid 更准）。
    pub fn collect_foreground(ours: &[isize]) -> ForegroundInfo {
        let zorder = top_level_windows();
        let fg = unsafe { GetForegroundWindow() };
        let our_pid = std::process::id();
        let is_ours = !fg.is_invalid()
            && (process_id_of(fg) == our_pid || ours.contains(&(fg.0 as isize)));

        ForegroundInfo {
            hwnd: fg.0 as isize,
            class: class_name(fg),
            title: window_title(fg),
            is_ours,
            z: zorder.iter().position(|h| *h == fg),
        }
    }

    fn build_window_info(
        label: &str,
        note_id: &str,
        hwnd: HWND,
        zorder: &[HWND],
        fg: HWND,
    ) -> WindowInfo {
        let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
        let owner = unsafe { GetWindow(hwnd, GW_OWNER) }.unwrap_or_default();

        let mut rect = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
            rect = RECT::default();
        }
        let mut client = RECT::default();
        let _ = unsafe { GetClientRect(hwnd, &mut client) };

        WindowInfo {
            label: label.to_string(),
            note_id: note_id.to_string(),
            hwnd: hwnd.0 as isize,
            exstyle: format!("0x{ex:X}"),
            topmost: ex & EX_TOPMOST != 0,
            noactivate: ex & EX_NOACTIVATE != 0,
            toolwindow: ex & EX_TOOLWINDOW != 0,
            owner_hwnd: owner.0 as isize,
            owner_class: class_name(owner),
            owner_owner_class: class_name(unsafe { GetWindow(owner, GW_OWNER) }.unwrap_or_default()),
            class: class_name(hwnd),
            title: window_title(hwnd),
            visible: unsafe { IsWindowVisible(hwnd).as_bool() },
            iconic: unsafe { IsIconic(hwnd).as_bool() },
            focused: hwnd == fg,
            rect: Rect {
                x: rect.left,
                y: rect.top,
                w: rect.right - rect.left,
                h: rect.bottom - rect.top,
            },
            client: ClientRect {
                w: client.right - client.left,
                h: client.bottom - client.top,
            },
            scale: scale_of(hwnd),
            z: zorder.iter().position(|h| *h == hwnd),
            z_total: zorder.len(),
        }
    }

    /// 窗口自己的 DPI 缩放 = `GetDpiForWindow(hwnd) / 96.0`。
    ///
    /// 取**每个窗口各自的值**：混合 DPI 多显示器下同一进程的窗口 scale 可以不同
    /// （150% 屏 + 200% 屏），折叠态高度断言必须按各自 scale 算。
    /// `GetDpiForWindow` 失败或返回 0 时返回 `0.0`，判定侧按 1.0 兜底。
    ///
    /// 为什么不用 `rect.h / 逻辑高度` 反推：那是循环论证——反推出的 scale 永远
    /// 让断言成立，等于没校验。
    fn scale_of(hwnd: HWND) -> f64 {
        if hwnd.is_invalid() {
            return 0.0;
        }
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        if dpi == 0 {
            0.0
        } else {
            dpi as f64 / 96.0
        }
    }

    /// 全体可见顶层窗口，`EnumWindows` 顺序（0 = 最前）。
    ///
    /// `EnumWindows` 从 z 序最前枚举到最末，所以下标就是 `z`。
    pub fn top_level_windows() -> Vec<HWND> {
        struct Scan {
            found: Vec<isize>,
        }

        unsafe extern "system" fn callback(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
            let ctx = &mut *(lparam.0 as *mut Scan);
            if IsWindowVisible(hwnd).as_bool() {
                ctx.found.push(hwnd.0 as isize);
            }
            true.into()
        }

        let mut ctx = Scan { found: Vec::new() };
        unsafe {
            let _ = EnumWindows(Some(callback), LPARAM(&mut ctx as *mut Scan as isize));
        }
        ctx.found
            .into_iter()
            .map(|v| HWND(v as *mut core::ffi::c_void))
            .collect()
    }

    /// 用 `GetWindow(hwnd, GW_HWNDPREV)` 链算 z 序（备用实现）。
    ///
    /// `top_level_windows()` 的 `EnumWindows` 下标已经是权威口径；
    /// 这个留给「只想知道单个窗口的相对位置、不想枚举全桌面」的场景。
#[allow(dead_code)] // z 序备用算法（GW_HWNDPREV 链），排查时用
    pub fn z_via_prev_chain(hwnd: HWND) -> usize {
        use windows::Win32::UI::WindowsAndMessaging::{GetWindow, GW_HWNDPREV};
        let mut z = 0usize;
        let mut current = hwnd;
        while let Ok(prev) = unsafe { GetWindow(current, GW_HWNDPREV) } {
            if prev.is_invalid() || prev == hwnd {
                break;
            }
            z += 1;
            current = prev;
            if z > 4096 {
                break; // 兜底，防止异常链
            }
        }
        z
    }

    pub fn class_name(hwnd: HWND) -> String {
        if hwnd.is_invalid() {
            return String::new();
        }
        let mut buf = [0u16; 256];
        let len = unsafe { GetClassNameW(hwnd, &mut buf) };
        if len > 0 {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        }
    }

    pub fn window_title(hwnd: HWND) -> String {
        if hwnd.is_invalid() {
            return String::new();
        }
        let mut buf = [0u16; 512];
        let len = unsafe { GetWindowTextW(hwnd, &mut buf) };
        if len > 0 {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        }
    }

    pub fn process_id_of(hwnd: HWND) -> u32 {
        if hwnd.is_invalid() {
            return 0;
        }
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        pid
    }

    /// DPI 感知级别：Slint 的 winit 后端在 Windows 上是 per-monitor-v2。
    pub fn dpi_awareness() -> String {
        unsafe {
            let ctx = GetThreadDpiAwarenessContext();
            if AreDpiAwarenessContextsEqual(ctx, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
                .as_bool()
            {
                return "per-monitor-v2".to_string();
            }
            match GetAwarenessFromDpiAwarenessContext(ctx).0 {
                0 => "unaware".to_string(),
                1 => "system".to_string(),
                2 => "per-monitor".to_string(),
                _ => "unknown".to_string(),
            }
        }
    }

    /// 本地时间 + 时区偏移，形如 `2026-11-11T20:00:00+08:00`。
    ///
    /// 不引 chrono：这里只要一个 ISO8601 字符串，Win32 的本地/UTC 时间自己算偏移最省事。
    pub fn timestamp() -> String {
        use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};

        let local = unsafe { GetLocalTime() };
        let utc = unsafe { GetSystemTime() };

        let local_min = minutes_since_epoch(
            local.wYear as i64,
            local.wMonth as i64,
            local.wDay as i64,
            local.wHour as i64,
            local.wMinute as i64,
        );
        let utc_min = minutes_since_epoch(
            utc.wYear as i64,
            utc.wMonth as i64,
            utc.wDay as i64,
            utc.wHour as i64,
            utc.wMinute as i64,
        );

        // 偏移只会落在 [-12h, +14h]，把跨日的 1440 分钟折回来
        let mut offset = local_min - utc_min;
        while offset > 14 * 60 {
            offset -= 24 * 60;
        }
        while offset < -12 * 60 {
            offset += 24 * 60;
        }

        let sign = if offset < 0 { '-' } else { '+' };
        let abs = offset.abs();
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}{:02}:{:02}",
            local.wYear,
            local.wMonth,
            local.wDay,
            local.wHour,
            local.wMinute,
            local.wSecond,
            sign,
            abs / 60,
            abs % 60
        )
    }

    /// 某一时刻距 1970-01-01 的分钟数（本地墙钟，不涉及时区）
    fn minutes_since_epoch(year: i64, month: i64, day: i64, hour: i64, minute: i64) -> i64 {
        // Howard Hinnant 的 days_from_civil：公历 → 儒略日天数
        let y = if month <= 2 { year - 1 } else { year };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = y - era * 400;
        let mp = (month + 9) % 12;
        let doy = (153 * mp + 2) / 5 + day - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146_097 + doe - 719_468;
        days * 1440 + hour * 60 + minute
    }
}

#[cfg(windows)]
pub use platform::{dpi_awareness, timestamp};

/// 一次性采完：窗口列表 + 前台。
#[cfg(windows)]
pub fn collect(windows: &[(String, String, isize)]) -> (Vec<WindowInfo>, ForegroundInfo) {
    let ours: Vec<isize> = windows.iter().map(|(_, _, h)| *h).collect();
    (
        platform::collect_windows(windows),
        platform::collect_foreground(&ours),
    )
}

// ---------------------------------------------------------------- 非 Windows

#[cfg(not(windows))]
pub fn collect(windows: &[(String, String, isize)]) -> (Vec<WindowInfo>, ForegroundInfo) {
    // 非 Windows 上没有任何窗口可采；保住结构体形状，让调用方代码不用分支。
    (
        windows
            .iter()
            .map(|(label, note_id, hwnd)| WindowInfo {
                label: label.clone(),
                note_id: note_id.clone(),
                hwnd: *hwnd,
                visible: false,
                ..WindowInfo::default()
            })
            .collect(),
        ForegroundInfo::default(),
    )
}

#[cfg(not(windows))]
pub fn dpi_awareness() -> String {
    "unknown".to_string()
}

#[cfg(not(windows))]
pub fn timestamp() -> String {
    String::new()
}
