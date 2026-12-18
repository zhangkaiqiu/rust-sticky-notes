//! 应用编排层：把 `store`（数据）、`win`（原生窗口）、`ipc`（单实例）、
//! `cli`（诊断）和 Slint UI 缝在一起。
//!
//! # 这一层的边界
//!
//! 这里**只做编排**，三件事不碰：
//!
//! | 不做 | 谁做 |
//! | --- | --- |
//! | 持久化、迁移、归一化、备份 | [`crate::store`] |
//! | 任何 Win32 调用 / HWND 细节 | [`crate::win`] |
//! | 命令行解析与 JSON 结构 | [`crate::cli`] |
//!
//! # 状态归属（唯一真相是 `store`）
//!
//! ```text
//!   store.json ──store::snapshot()──▶ app::sync_note() ──▶ NoteWindow 的 in 属性
//!        ▲                                                        │
//!        └──────── store::update_note() ◀── UI callback ───────────┘
//! ```
//!
//! UI 里的所有可写状态（正文、待办、分割比例）都只是 `store` 的投影。
//! 唯一的例外是"哪个窗口开着"，它天然是进程内的运行期状态，存在
//! [`App::notes`] / [`App::panels`] 里——但判定规则仍是「窗口存在与否」，
//! 不用额外布尔量，避免两处不同步（旧版踩过"面板关了齿轮还亮着"）。
//!
//! # 线程模型
//!
//! 全部在主线程（Slint 的事件循环线程）。唯一的跨线程入口是
//! [`ipc::Primary::set_wake`]，它在 wndproc 里被调用，只做一件事：
//! `slint::invoke_from_event_loop` 排个队，真正处理仍在主线程。
//!
//! # 定时器
//!
//! | 定时器 | 间隔 | 干什么 |
//! | --- | --- | --- |
//! | 正文 / 待办落盘 | 450ms 防抖 | `store::flush()` |
//! | 几何落盘 | 400ms 防抖 | 把物理像素写回 `note.bounds` |
//! | 外观（透明度）落盘 | 300ms 防抖 | 拖动滑块时不刷盘，只实时预览 |

use crate::log::{logerr, logln};

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, ModelRc, TimerMode, VecModel};

use crate::cli;
use crate::ipc;
use crate::store;
use crate::win;

use crate::{NoteWindow, SettingsWindow, TodoRow, TrayIcon, TrayNote};

// ---------------------------------------------------------------- 常量

/// 正文 / 待办的落盘防抖（与旧版一致，见 docs/features.md）
const TEXT_SAVE_DEBOUNCE: Duration = Duration::from_millis(450);
/// 窗口几何的落盘防抖
const GEOMETRY_DEBOUNCE: Duration = Duration::from_millis(400);
/// 外观（透明度）的落盘防抖。比几何短：滑块松手后用户期待立刻生效
const APPEARANCE_DEBOUNCE: Duration = Duration::from_millis(300);

/// 新便签相对上一张的错位（逻辑像素）
const CASCADE_OFFSET: f32 = 32.0;
/// 新便签的默认尺寸（逻辑像素），与 `ui/note.slint` 的 `preferred-*` 保持一致
const NOTE_DEFAULT_W: f32 = 320.0;
const NOTE_DEFAULT_H: f32 = 420.0;
/// 便签最小尺寸（逻辑像素），契约 §2 第 2 条：宽 ≥240，展开最小高 260
const MIN_NOTE_W: f32 = 240.0;
const MIN_NOTE_H: f32 = 260.0;
/// 折叠态高度（逻辑像素）= 标题栏高度。契约 §2 第 1 条的 `BAR_HEIGHT` 在这里只有
/// 几何用途（`ui/theme.slint` 的 `Metrics.bar-height` 才是视觉常量），拖动由
/// Slint 的 `WindowMoveArea` 负责，**不需要**再按物理像素判标题栏热区。
const COLLAPSED_HEIGHT_PX: f32 = 40.0;

/// 设置面板与便签之间的水平间隙（逻辑像素）。旧版是 8px。
const PANEL_GAP_PX: f32 = 8.0;

/// 托盘菜单里最多列几张便签（多出来的折成「…另有 N 张」）
const TRAY_NOTE_LIMIT: usize = 20;

/// 自启动的注册表值名
const AUTOSTART_VALUE_NAME: &str = "rust-sticky-notes";

/// 有没有待处理的转发命令。
///
/// 由 `ipc::Primary::set_wake` 的回调（跑在 wndproc 里）置位，由 100ms 心跳消费。
/// 用原子标志而不是 `invoke_from_event_loop`：后者的闭包要求 `Send`，
/// 而 App 里全是 `Rc`/`RefCell`，根本送不过去。100ms 的延迟在这里无感。
static FORWARDED_PENDING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

// ---------------------------------------------------------------- 小工具

/// 色名 → 索引（`0..6`）。未知一律 0（cream），与 `store` 的白名单一致。
fn color_index(name: &str) -> i32 {
    match name {
        "mint" => 1,
        "rose" => 2,
        "sky" => 3,
        "sand" => 4,
        "graphite" => 5,
        _ => 0,
    }
}

/// 索引 → 色名
fn color_name(index: i32) -> &'static str {
    match index {
        1 => "mint",
        2 => "rose",
        3 => "sky",
        4 => "sand",
        5 => "graphite",
        _ => "cream",
    }
}

/// 字号名 → 档位（`0..3`）
fn font_tier(name: &str) -> i32 {
    match name {
        "sm" => 0,
        "lg" => 2,
        _ => 1,
    }
}

/// 档位 → 字号名
fn font_name(tier: i32) -> &'static str {
    match tier {
        0 => "sm",
        2 => "lg",
        _ => "md",
    }
}

/// `store::TodoItem` → UI 的 `TodoRow`。
///
/// UI 侧不带 id（行是纯展示），索引就是 UI 与 store 之间的对应关系。
fn todo_rows(note: &store::Note) -> Vec<TodoRow> {
    note.todos
        .iter()
        .map(|item| TodoRow {
            text: item.text.clone().into(),
            done: item.done,
        })
        .collect()
}

/// 已完成条数。**在 Rust 侧算**：Slint 的函数不支持 `for`，递归会被判成
/// binding loop（实测）。
fn done_count(note: &store::Note) -> i32 {
    note.todos.iter().filter(|item| item.done).count() as i32
}

/// 调整待办顺序。`from` / `to` 都是移动前的最终目标下标。
///
/// 抽成纯函数是为了让下标边界与「保留原始 id / text / done」能被单测直接钉住。
fn move_todo_item(todos: &mut Vec<store::TodoItem>, from: i32, to: i32) -> bool {
    if from < 0 || to < 0 {
        return false;
    }
    let (from, to) = (from as usize, to as usize);
    if from == to || from >= todos.len() || to >= todos.len() {
        return false;
    }
    let item = todos.remove(from);
    todos.insert(to, item);
    true
}

/// 透明度百分比文案。同样在 Rust 侧格式化——Slint 那边的数字转字符串
/// 行为不如这边确定。
fn opacity_label(value: f64) -> String {
    format!("{:.0}%", store::normalize_opacity(value) * 100.0)
}

/// 把路径变成"可折行"的字符串：在每个 `\` 与 `:` 之后插入 U+200B 零宽空格。
///
/// 为什么需要这个：旧版设置面板用 CSS `break-all`，能在**任意字符**处断行。
/// Slint 只有 `word-wrap`（断词边界）与 `char-wrap`（断任意字符，但**仅支持
/// Qt / Software 渲染器**，本工程用 femtovg 用不了）。
/// 而 `C:\Users\kaiqiu\AppData\Roaming\com.ruststicky.notes\store.json` 整串
/// 没有空格，`word-wrap` 会把它当一个大"词"，回退断行恰好落在 `C:` 后面，
/// 于是 `C:` 被单独挤成一行。
///
/// 在分隔符后插入零宽空格后，断点就落在 `C:\` / `Users\` / … 这些自然位置上，
/// 视觉结果与 `break-all` 接近，且不会出现孤立的盘符。
fn breakable_path(path: &std::path::Path) -> slint::SharedString {
    let raw = path.display().to_string();
    let mut out = String::with_capacity(raw.len() + 16);
    for ch in raw.chars() {
        out.push(ch);
        if ch == '\\' || ch == ':' || ch == '/' {
            out.push('\u{200b}');
        }
    }
    out.into()
}

// ---------------------------------------------------------------- 应用

/// 一张便签的运行期句柄 + 防抖状态。
struct NoteEntry {
    window: NoteWindow,
    /// 正文 / 待办的最后一次修改时刻。`None` = 没有待落盘的改动
    text_dirty_at: Option<Instant>,
    /// 几何的最后一次修改时刻
    geometry_dirty_at: Option<Instant>,
    /// 外观的最后一次修改时刻
    appearance_dirty_at: Option<Instant>,
}

/// 一张便签的设置面板。面板的生命周期完全由"这个 map 里有没有它"决定。
struct PanelEntry {
    window: SettingsWindow,
    /// 外观改动（改名 / 改色 / 改透明度）的防抖时刻
    style_dirty_at: Option<Instant>,
}

/// 应用主体。字段都是 `RefCell` 里的状态，通过 `Rc<RefCell<App>>` 共享给
/// 所有 Slint 回调（Slint 的 callback 是 `'static` + 单线程，`Rc` 正好）。
pub struct App {
    notes: HashMap<String, NoteEntry>,
    panels: HashMap<String, PanelEntry>,
    /// 便签的创建顺序。HashMap 无序，托盘菜单和 `--raise-all` 都要稳定顺序，
    /// 所以单独记一份。删便签时同步移除。
    order: Vec<String>,
    /// 新便签的落点：上一张便签的左上角（逻辑像素）。`None` = 还没放过
    last_pos: Option<(f32, f32)>,
    /// 托盘实例。启动后一直存在（它是唯一能"退出程序"的入口）
    tray: Option<TrayIcon>,
    /// 单实例接收端。Drop 时释放互斥体
    primary: Option<ipc::Primary>,
    /// 主动退出标志：置位后最后一张便签关闭时不再"顺手退出"
    quitting: bool,
    /// 本进程启动时带的命令行。**只在自己是主实例时**在这里执行（转发来的走
    /// [`App::handle_forwarded`]）。执行时机由 [`App::poll_startup`] 在心跳里把关：
    /// 必须等所有窗口的 HWND 就绪，否则 dump 出来是一份半成品。
    startup: Option<StartupCommand>,
    /// 事件循环结束后进程的退出码（`--check` 的断言结果）
    exit_code: i32,
    /// 自引用（弱）。Slint 的 callback 是 `'static`，必须能拿到整个 App；
    /// 但用强引用会形成 `Rc<App> → 窗口 → callback → Rc<App>` 的环，
    /// 窗口关不掉也回收不了。所以这里只存 `Weak`，由 [`App::attach_self`] 填入。
    self_ref: Weak<RefCell<App>>,
}

/// 本进程启动时要执行的命令行 + 它的"可以开始执行"判据。
struct StartupCommand {
    invocation: cli::Invocation,
    /// 进程启动时刻（等窗口就绪用）
    started_at: Instant,
}

impl StartupCommand {
    /// 窗口就绪的最短等待。HWND 在第一个 winit 事件到达时才有（实测 ≈56ms），
    /// 留到 250ms 是给慢机器首帧编译着色器的时间。
    const MIN_GRACE: Duration = Duration::from_millis(250);
    /// 最长等待：等不到也照样执行（宁可 dump 里少几个窗口，也别把脚本挂死）
    const MAX_WAIT: Duration = Duration::from_millis(4000);
}

impl App {
    fn new() -> Self {
        Self {
            notes: HashMap::new(),
            panels: HashMap::new(),
            order: Vec::new(),
            last_pos: None,
            tray: None,
            primary: None,
            quitting: false,
            startup: None,
            exit_code: 0,
            self_ref: Weak::new(),
        }
    }

    /// 填自引用。必须在 `Rc::new` 之后立刻调用，早于任何回调注册。
    fn attach_self(&mut self, weak: Weak<RefCell<App>>) {
        self.self_ref = weak;
    }

    // ------------------------------------------------------------ 启动

    /// 从 store 恢复所有 `visible = true` 的便签。
    ///
    /// 几何处理顺序很关键：
    /// 1. 有 `bounds` 就按它还原，但**必须先夹进当前工作区**——
    ///    换了分辨率 / 拔了副屏之后，旧坐标可能把便签扔到屏幕外，
    ///    用户会以为数据丢了；
    /// 2. 折叠态的便签只把高度压到标题栏，`bounds` 里仍是展开态几何
    ///    （契约 §2 第 2 条：绝不把 40px 写进 bounds）；
    /// 3. 没有 `bounds` 的新便签按 32px 级联。
    fn restore(&mut self) {
        let notes = store::notes();
        for note in notes {
            if !note.visible {
                continue;
            }
            self.open_note(note, true);
        }
    }

    /// 打开（或重建）一张便签窗口。
    ///
    /// `restoring = true` 时不做级联落点计算，直接用 store 里的几何。
    fn open_note(&mut self, note: store::Note, restoring: bool) {
        let id = note.id.clone();
        if self.notes.contains_key(&id) {
            // 已经开着：只刷新内容，不重建窗口（重建会丢焦点、闪一下）
            self.sync_note(&id);
            if let Some(entry) = self.notes.get(&id) {
                let _ = entry.window.show();
            }
            return;
        }

        let window = match NoteWindow::new() {
            Ok(window) => window,
            Err(err) => {
                logerr!("[app] 创建便签窗口失败：{err}");
                return;
            }
        };

        self.apply_note_to_window(&window, &note);
        self.wire_note_callbacks(&window, &id);

        // 先给几何再 show：反过来的话窗口会先在默认位置闪一下
        self.apply_geometry(&window, &note, restoring);

        if let Err(err) = window.show() {
            logerr!("[app] 显示便签失败：{err}");
            return;
        }

        // 原生补丁：跳过任务栏 + owner=Progman（抗 Win+D）+ 置顶同步。
        // 拖动交给 Slint 的 WindowMoveArea，这里**不装** drag hit test
        // （spike 结论：`SendMessageW(WM_NCLBUTTONDOWN)` 会同步阻塞到用户松手）。
        win::install_for_note(&window.as_weak(), id.clone());

        // 置顶要等 HWND 就绪后再设；层里做幂等，重复调用无害
        if note.pinned {
            let weak = window.as_weak();
            win::attach_when_ready(&weak, move |hwnd| {
                win::layer::set_user_pinned(hwnd, true);
            });
        }

        if !restoring {
            // 记**物理**坐标（与 `bounds`、`apply_geometry` 同一坐标系），
            // 新便签级联时不用再乘一次 scale。
            self.last_pos = Some((
                window.window().position().x as f32,
                window.window().position().y as f32,
            ));
        }

        // 窗口马上会被 move 进 `NoteEntry`，几何校正的弱引用先在这里取。
        let window_weak = window.as_weak();

        self.notes.insert(
            id.clone(),
            NoteEntry {
                window,
                text_dirty_at: None,
                geometry_dirty_at: None,
                appearance_dirty_at: None,
            },
        );
        self.order.push(id.clone());
        self.refresh_tray();

        // HWND 就绪后用**真实** DPI 把几何校正一次。
        //
        // 创建期 `scale_factor()` 恒为 1.0（窗口还不存在），只能先用估计值；
        // 这里补上精确值。契约 §3 第 5 条（折叠态高度 == 40 逻辑像素对应物理值）
        // 和 `--check` 的几何一致断言都靠这一步才成立。
        //
        // 放在 `notes.insert` **之后**：`attach_when_ready` 在事件循环已跑起来时
        // 会同步执行回调，那时代码路径要走 `app.notes` 查这次刚建的窗口。
        {
            let weak = window_weak;
            let refine_id = id;
            let app = self.weak_self();
            win::attach_when_ready(&weak, move |_hwnd| {
                let app = app.borrow();
                if let Some(entry) = app.notes.get(&refine_id) {
                    app.refine_geometry(&entry.window, &refine_id);
                }
            });        }
    }

    /// 把 store 里的一条便签灌进 UI 属性。**单向**：UI 不反写这里。
    fn apply_note_to_window(&self, window: &NoteWindow, note: &store::Note) {
        window.set_note_title(note.title.clone().into());
        window.set_body_text(note.text.clone().into());
        window.set_todos(ModelRc::new(VecModel::from(todo_rows(note))));
        window.set_done_count(done_count(note));
        window.set_color_index(color_index(&note.color));
        window.set_dark_mode(note.theme == "dark");
        window.set_font_tier(font_tier(&note.font_size));
        window.set_card_opacity(store::normalize_opacity(note.opacity) as f32);
        window.set_pinned(note.pinned);
        window.set_collapsed(note.collapsed);
        window.set_split_ratio(store::normalize_split_ratio(note.split_ratio) as f32);
    }

    /// 几何：还原 `bounds` 并夹进工作区；折叠态只压高度。
    ///
    /// ⚠️ **不能用创建期的 `scale_factor()` 做逻辑/物理换算**：窗口还没建出来时
    /// 它恒返回 `1.0`，于是 `bounds.width / scale` 等于没除，`LogicalSize` 再按真实
    /// DPI 乘一次 —— 200% DPI 上尺寸整整翻倍（实测 rect=960×1040 vs bounds=480×520，
    /// `--check` 第 5 条直接判违约）。`bounds` 本来就是**物理像素**（契约 §1），
    /// 所以这里一律直接给 `PhysicalSize`，与 DPI 无关。
    ///
    /// 拿不到真实 DPI 的那部分（折叠态 40 逻辑像素、新便签默认尺寸、级联偏移）
    /// 先用 [`App::known_scale`] 的估计值，等 HWND 就绪后由 [`App::refine_geometry`]
    /// 用真实 scale 校正一次。
    fn apply_geometry(&self, window: &NoteWindow, note: &store::Note, restoring: bool) {
        let scale = window.window().scale_factor();
        let est = if scale > 1.0 { scale } else { self.known_scale() };

        if let Some(bounds) = note.bounds {
            let (x, y) = self.clamp_to_work_area(bounds.x, bounds.y);
            window
                .window()
                .set_position(slint::PhysicalPosition::new(x, y));

            // 折叠态不把高度写进 bounds（这里是"读"，也不从 bounds 读矮高度）
            let height = if note.collapsed {
                (COLLAPSED_HEIGHT_PX * est).round() as u32
            } else {
                bounds.height
            };
            window
                .window()
                .set_size(slint::PhysicalSize::new(bounds.width, height));
            return;
        }

        if restoring {
            // 恢复流程里没几何 = 老数据，给一个安全默认值，不级联
            window.window().set_size(slint::PhysicalSize::new(
                (NOTE_DEFAULT_W * est).round() as u32,
                if note.collapsed {
                    (COLLAPSED_HEIGHT_PX * est).round() as u32
                } else {
                    (NOTE_DEFAULT_H * est).round() as u32
                },
            ));
            return;
        }

        // 新便签：相对上一张错位。`last_pos` 一律是**物理像素**，别再乘 scale。
        let (px, py) = self.last_pos.unwrap_or((120.0, 120.0));
        let step = CASCADE_OFFSET * est;
        let (cx, cy) = self.clamp_to_work_area((px + step) as i32, (py + step) as i32);
        window
            .window()
            .set_position(slint::PhysicalPosition::new(cx, cy));
        window.window().set_size(slint::PhysicalSize::new(
            (NOTE_DEFAULT_W * est).round() as u32,
            if note.collapsed {
                (COLLAPSED_HEIGHT_PX * est).round() as u32
            } else {
                (NOTE_DEFAULT_H * est).round() as u32
            },
        ));
    }

    /// HWND 就绪后用**真实** DPI 把几何校正到契约要求的物理像素。
    ///
    /// 只做两件事：把尺寸算准、把位置夹回工作区。用户在这一刻还没有机会拖动窗口
    /// （创建后 ≈56ms 内执行），所以不会覆盖用户操作。
    fn refine_geometry(&self, window: &NoteWindow, id: &str) {
        let scale = window.window().scale_factor();
        if !(scale.is_finite() && scale > 0.0) {
            return;
        }
        let Some(note) = store::note(id) else {
            return;
        };

        let (width_px, height_px) = match note.bounds {
            Some(bounds) => (
                bounds.width,
                if note.collapsed {
                    (COLLAPSED_HEIGHT_PX * scale).round() as u32
                } else {
                    bounds.height
                },
            ),
            None => (
                (NOTE_DEFAULT_W * scale).round() as u32,
                if note.collapsed {
                    (COLLAPSED_HEIGHT_PX * scale).round() as u32
                } else {
                    (NOTE_DEFAULT_H * scale).round() as u32
                },
            ),
        };

        // 契约 §2 第 2 条：折叠最小 40、展开最小 260 逻辑像素；宽 ≥ 240。
        let min_h = if note.collapsed {
            (COLLAPSED_HEIGHT_PX * scale).round() as u32
        } else {
            (MIN_NOTE_H * scale).round() as u32
        };
        let min_w = (MIN_NOTE_W * scale).round() as u32;

        let pos = window.window().position();
        let (x, y) = self.clamp_to_work_area(pos.x, pos.y);
        let want_w = width_px.max(min_w);
        let want_h = height_px.max(min_h);

        // 这里**必须**用 `PhysicalSize`：`bounds` 全程是物理像素（契约 §1），
        // 与 DPI 无关。曾经为了"修正高 DPI 下窗口只有一半"改成 `LogicalSize`
        // 并叠加各种延时守护，全是误判 —— 那个"一半"是 DPI-unaware 的测量脚本
        // 被系统虚拟化后的读数，窗口本身一直是正确的。
        // 教训：在 200% DPI 上量窗口，测量进程自己必须先 `SetProcessDpiAwarenessContext`。
        window
            .window()
            .set_position(slint::PhysicalPosition::new(x, y));
        window
            .window()
            .set_size(slint::PhysicalSize::new(want_w, want_h));
    }

    /// 已知的 DPI 缩放：优先取任一**已创建**窗口的真实值，没有就用 1.0。
    ///
    /// 创建期拿不到自己的 scale（恒 1.0），但同进程里已 show 过的窗口是准的，
    /// 用它给第一张便签之后的所有窗口一个合理初值，剩下的交给 [`App::refine_geometry`]。
    fn known_scale(&self) -> f32 {
        self.notes
            .values()
            .map(|entry| entry.window.window().scale_factor())
            .find(|scale| *scale > 0.0)
            .unwrap_or(1.0)
    }

    /// 物理坐标 → 夹进工作区。
    ///
    /// 不做这件事的后果：改了分辨率或拔掉副屏之后，旧 `bounds` 会把便签
    /// 放到看不见的地方，用户以为便签丢了（旧版真实故障）。
    /// 拿不到工作区时原样返回——宁可位置不理想，也别把窗口挪到 0,0。
    fn clamp_to_work_area(&self, x: i32, y: i32) -> (i32, i32) {
        let Some((left, top, right, bottom)) = self.work_area() else {
            return (x, y);
        };

        // 右下角留出余量，保证标题栏一定还抓得住（否则窗口拖不回来）
        let bar_px = (COLLAPSED_HEIGHT_PX * self.known_scale()).round() as i32;
        let max_x = (right - 80).max(left);
        let max_y = (bottom - bar_px).max(top);
        (x.clamp(left, max_x), y.clamp(top, max_y))
    }

    /// 当前工作区，用 `(left, top, right, bottom)` 元组表达（物理像素）。
    ///
    /// 刻意不用 `RECT`：那样 `app.rs` 就得 `use windows::...`，
    /// 而这一层不碰任何 `windows` crate 类型是本工程的硬约束（见 `win/mod.rs`）。
    /// 取任意一个已开的便签窗口即可——同一 DPI 感知上下文下，
    /// 所有便签看到的显示器布局是一样的。
    fn work_area(&self) -> Option<(i32, i32, i32, i32)> {
        let entry = self.notes.values().next()?;
        let hwnd = win::hwnd_of(&entry.window.window())?;
        let rect = win::window::work_area_for_window(hwnd)?;
        Some((rect.left, rect.top, rect.right, rect.bottom))
    }

    // ------------------------------------------------------------ 同步

    /// 从 store 重新读一张便签并刷新 UI。所有"外部改了数据"的场合都走它。
    fn sync_note(&self, id: &str) {
        let Some(note) = store::note(id) else {
            return;
        };
        let Some(entry) = self.notes.get(id) else {
            return;
        };
        self.apply_note_to_window(&entry.window, &note);

        // 设置面板也同步（面板里改的值要能回显）
        if let Some(panel) = self.panels.get(id) {
            self.apply_note_to_panel(&panel.window, &note);
        }
    }

    fn apply_note_to_panel(&self, panel: &SettingsWindow, note: &store::Note) {
        panel.set_note_id(note.id.clone().into());
        panel.set_note_title(note.title.clone().into());
        panel.set_color_index(color_index(&note.color));
        panel.set_dark_mode(note.theme == "dark");
        panel.set_font_tier(font_tier(&note.font_size));
        panel.set_card_opacity(store::normalize_opacity(note.opacity) as f32);
        panel.set_opacity_label(opacity_label(note.opacity).into());
        panel.set_store_path(breakable_path(&store::path()));
        panel.set_portable(store::portable());
    }

    /// 刷托盘菜单（便签列表 + 自启状态）。
    fn refresh_tray(&self) {
        let Some(tray) = self.tray.as_ref() else {
            return;
        };

        let mut items = Vec::with_capacity(TRAY_NOTE_LIMIT);
        let mut overflow = 0;
        for (index, id) in self.order.iter().enumerate() {
            let Some(note) = store::note(id) else { continue };
            if index < TRAY_NOTE_LIMIT {
                items.push(TrayNote {
                    id: note.id.clone().into(),
                    title: note.title.clone().into(),
                });
            } else {
                overflow += 1;
            }
        }

        tray.set_notes(ModelRc::new(VecModel::from(items)));
        tray.set_overflow(overflow);
        tray.set_autostart(autostart_enabled());
        // 悬停提示带上数量，用户不点也能知道有几张
        let total = self.order.len();
        tray.set_tray_tooltip(
            if total == 0 {
                "便签".to_string()
            } else {
                format!("便签 · {total}")
            }
            .into(),
        );
    }

    // ------------------------------------------------------------ 便签回调

    /// 挂一张便签的全部 UI 回调。
    ///
    /// 每个回调都拿 `Weak<NoteWindow>` + `Rc<RefCell<App>>`：
    /// 前者用来确认窗口还活着（`upgrade` 失败 = 已销毁，直接返回），
    /// 后者用来访问全局编排状态。
    fn wire_note_callbacks(&self, window: &NoteWindow, id: &str) {
        let note_id = id.to_string();

        // ---------- 正文：只标脏，落盘走定时器
        {
            let app = self.weak_self();
            let nid = note_id.clone();
            window.on_on_body_changed(move |text| {
                let mut app = app.borrow_mut();
                let _ = store::update_note(&nid, |note| note.text = text.to_string());
                if let Some(entry) = app.notes.get_mut(&nid) {
                    entry.text_dirty_at = Some(Instant::now());
                }
            });
        }

        // ---------- 待办：增删改都是立即落盘（条数少、频率低）
        {
            let nid = note_id.clone();
            let app = self.weak_self();
            window.on_on_add_todo(move |text| {
                app.borrow_mut().add_todo(&nid, text.to_string());
            });
        }
        {
            let nid = note_id.clone();
            let app = self.weak_self();
            window.on_on_toggle_todo(move |index| {
                app.borrow_mut().toggle_todo(&nid, index);
            });
        }
        {
            let nid = note_id.clone();
            let app = self.weak_self();
            window.on_on_edit_todo(move |index, text| {
                app.borrow_mut().edit_todo(&nid, index, text.to_string());
            });
        }
        {
            let nid = note_id.clone();
            let app = self.weak_self();
            window.on_on_delete_todo(move |index| {
                app.borrow_mut().delete_todo(&nid, index);
            });
        }
        {
            let nid = note_id.clone();
            let app = self.weak_self();
            window.on_on_move_todo(move |from, to| {
                app.borrow_mut().move_todo(&nid, from, to);
            });
        }
        {
            let nid = note_id.clone();
            let app = self.weak_self();
            window.on_on_clear_done_todos(move || {
                app.borrow_mut().clear_done_todos(&nid);
            });
        }

        // ---------- 图钉
        {
            let nid = note_id.clone();
            let app = self.weak_self();
            window.on_on_toggle_pin(move || {
                app.borrow_mut().toggle_pin(&nid);
            });
        }

        // ---------- 折叠
        {
            let nid = note_id.clone();
            let app = self.weak_self();
            window.on_on_toggle_collapse(move || {
                app.borrow_mut().toggle_collapse(&nid);
            });
        }

        // ---------- 设置面板：开 / 关
        {
            let nid = note_id.clone();
            let app = self.weak_self();
            let weak = window.as_weak();
            window.on_on_open_settings(move || {
                let handled = app.borrow_mut().toggle_settings(&nid);
                if handled {
                    if let Some(w) = weak.upgrade() {
                        // 面板坐标依赖便签坐标，开的时候同步一次
                        w.set_settings_open(true);
                    }
                }
            });
        }

        // ---------- 分割比例：拖动只改内存 + store，落盘也在这里做
        {
            let nid = note_id.clone();
            window.on_on_split_changed(move |ratio| {
                // 拖动中不落盘：只更新 store 的内存副本（UI 已自己改了显示）
                let _ = store::update_note(&nid, |note| {
                    note.split_ratio = store::normalize_split_ratio(ratio as f64);
                });
            });
        }
        {
            let nid = note_id.clone();
            window.on_on_split_committed(move |ratio| {
                let _ = store::update_note(&nid, |note| {
                    note.split_ratio = store::normalize_split_ratio(ratio as f64);
                });
                let _ = store::flush();
            });
        }
        {
            let nid = note_id.clone();
            window.on_on_split_reset(move || {
                let _ = store::update_note(&nid, |note| note.split_ratio = 0.0);
                let _ = store::flush();
            });
        }

        // ---------- 剪贴板：模拟对应快捷键（见 ui/note.slint 的 on-clipboard 注释）
        {
            window.on_on_clipboard(move |action| {
                send_clipboard_shortcut(action.as_str());
            });
        }

        // ---------- 新建便签
        {
            let app = self.weak_self();
            window.on_on_new_note(move || {
                app.borrow_mut().new_note();
            });
        }

        // ---------- 字号：Ctrl+滚轮改档后落盘
        {
            let nid = note_id.clone();
            window.on_on_font_size_changed(move |tier| {
                let name = font_name(tier);
                let _ = store::update_note(&nid, |note| note.font_size = name.to_string());
                let _ = store::flush();
            });
        }
    }

    // ------------------------------------------------------------ 待办操作

    fn add_todo(&mut self, id: &str, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        let _ = store::update_note(id, |note| {
            note.todos.push(store::TodoItem {
                id: uuid_like_id(),
                text,
                done: false,
            });
        });
        let _ = store::flush();
        self.sync_note(id);
    }

    fn toggle_todo(&mut self, id: &str, index: i32) {
        let _ = store::update_note(id, |note| {
            if let Some(item) = note.todos.get_mut(index as usize) {
                item.done = !item.done;
            }
        });
        let _ = store::flush();
        self.sync_note(id);
    }

    fn edit_todo(&mut self, id: &str, index: i32, text: String) {
        let _ = store::update_note(id, |note| {
            if let Some(item) = note.todos.get_mut(index as usize) {
                item.text = text;
            }
        });
        // 行内输入**不**刷 UI：用户正在打字，`sync_note` 会重设 model、
        // 光标跳到末尾。只改 store，等 450ms 防抖落盘后自然一致。
        self.mark_text_dirty(id);
    }

    fn delete_todo(&mut self, id: &str, index: i32) {
        let _ = store::update_note(id, |note| {
            let index = index as usize;
            if index < note.todos.len() {
                note.todos.remove(index);
            }
        });
        let _ = store::flush();
        self.sync_note(id);
    }

    fn clear_done_todos(&mut self, id: &str) {
        let _ = store::update_note(id, |note| note.todos.retain(|item| !item.done));
        let _ = store::flush();
        self.sync_note(id);
    }

    fn move_todo(&mut self, id: &str, from: i32, to: i32) {
        let mut moved = false;
        let _ = store::update_note(id, |note| {
            moved = move_todo_item(&mut note.todos, from, to);
        });
        if !moved {
            return;
        }
        let _ = store::flush();
        self.sync_note(id);
    }

    fn mark_text_dirty(&mut self, id: &str) {
        if let Some(entry) = self.notes.get_mut(id) {
            entry.text_dirty_at = Some(Instant::now());
        }
    }

    // ------------------------------------------------------------ 外观 / 层级

    fn toggle_pin(&mut self, id: &str) {
        let mut pinned = false;
        let _ = store::update_note(id, |note| {
            note.pinned = !note.pinned;
            pinned = note.pinned;
        });
        let _ = store::flush();

        let Some(entry) = self.notes.get(id) else {
            return;
        };
        entry.window.set_pinned(pinned);

        // 真正的层级切换必须走 layer::set_user_pinned：
        // 它内部处理 owner=Progman 的 z 序冻结，直接 SetWindowPos 会被钩子吞掉。
        if let Some(hwnd) = win::hwnd_of(&entry.window.window()) {
            let actual = win::layer::set_user_pinned(hwnd, pinned);
            if actual != pinned {
                // 系统没接受（极少数：被别的 topmost 抢了），回写真实状态
                logerr!("[app] 置顶设置未生效，实际={actual}");
            }
        }

        // 设置面板跟着便签的层级走（契约 §2 第 5 条）
        if let Some(panel) = self.panels.get(id) {
            if let Some(hwnd) = win::hwnd_of(&panel.window.window()) {
                win::layer::set_user_pinned(hwnd, pinned);
            }
        }
        self.refresh_tray();
    }

    fn toggle_collapse(&mut self, id: &str) {
        let mut collapsed = false;
        let _ = store::update_note(id, |note| {
            note.collapsed = !note.collapsed;
            collapsed = note.collapsed;
        });
        let _ = store::flush();

        let Some(entry) = self.notes.get(id) else {
            return;
        };
        let window = &entry.window;
        window.set_collapsed(collapsed);

        // 折叠只改窗口高度，`bounds` 里始终留展开态几何（契约 §2 第 2 条）。
        // 这里窗口已经存在、`scale_factor()` 是真实值，但尺寸一律用**物理像素**给，
        // 避免和 `bounds`（也是物理像素）来回换算（见 apply_geometry 的说明）。
        let scale = window.window().scale_factor();
        let current = window.window().size();
        let width = current.width.max((MIN_NOTE_W * scale).round() as u32);
        let height = if collapsed {
            (COLLAPSED_HEIGHT_PX * scale).round() as u32
        } else {
            // 展开：优先用 store 里记的高度（展开态物理像素），其次用默认值
            let stored = store::note(id)
                .and_then(|note| note.bounds)
                .map(|b| b.height)
                .unwrap_or((NOTE_DEFAULT_H * scale).round() as u32);
            stored.max((MIN_NOTE_H * scale).round() as u32)
        };
        window
            .window()
            .set_size(slint::PhysicalSize::new(width, height));

        // 折叠后如果设置面板开着，把它关掉：面板依附于便签，
        // 便签只剩 40px 时面板会盖住它，反而不好操作。
        if collapsed {
            self.close_settings(id);
        }
    }

    // ------------------------------------------------------------ 设置面板

    /// 开关设置面板。返回面板当前是否开着。
    ///
    /// 「开还是关」完全由 `panels` 里有没有它决定——不额外存布尔量。
    fn toggle_settings(&mut self, id: &str) -> bool {
        if self.panels.contains_key(id) {
            self.close_settings(id);
            return false;
        }
        self.open_settings(id)
    }

    fn open_settings(&mut self, id: &str) -> bool {
        let Some(note) = store::note(id) else {
            return false;
        };
        let Some(note_entry) = self.notes.get(id) else {
            return false;
        };

        let panel = match SettingsWindow::new() {
            Ok(panel) => panel,
            Err(err) => {
                logerr!("[app] 创建设置面板失败：{err}");
                return false;
            }
        };

        self.apply_note_to_panel(&panel, &note);
        self.wire_panel_callbacks(&panel, id);

        // 面板位置一律走 `panel_anchor`，**不许**在这里另写一份算式：
        // 之前 open 用"便签右侧 + 8px"、follow 却用"便签左上角"，两边不一致，
        // 于是面板一被跟随就跳到便签脸上（用户实测"乱跑"的一半原因）。
        let panel_size = panel.window().size();
        let (x, y) = self
            .panel_anchor(id, panel_size)
            .unwrap_or((note_entry.window.window().position().x, 0));
        panel
            .window()
            .set_position(slint::PhysicalPosition::new(x, y));

        if let Err(err) = panel.show() {
            logerr!("[app] 显示设置面板失败：{err}");
            return false;
        }

        // 面板不占任务栏、不激活、跟着便签的置顶状态
        win::install_for_note(&panel.as_weak(), format!("settings-{id}"));
        if note.pinned {
            let weak = panel.as_weak();
            win::attach_when_ready(&weak, move |hwnd| {
                win::layer::set_user_pinned(hwnd, true);
            });
        }

        // ---- 拖动时的实时跟随（原生 `WM_MOVING`，不走事件循环）
        //
        // 这一步是"拖动便签、面板原地不动"的**唯一正确**解法：
        // 拖标题栏进的是 Windows 模态拖动循环，Slint 的 100ms 定时器在里面完全不转，
        // 所以任何"定时器轮询位置"的方案在拖动期间都是死的（松手才跳一下）。
        // 两个窗口的 HWND 现在都已就绪（便签早就显示了，面板刚 `show()`），
        // 可以直接注册；偏移量由 `attach_follower` 自己按当前几何算。
        {
            let note_weak = note_entry.window.as_weak();
            let panel_weak = panel.as_weak();
            let note_id = id.to_string();
            win::attach_when_ready(&panel_weak, move |panel_hwnd| {
                let Some(note_comp) = note_weak.upgrade() else {
                    return;
                };
                let Some(note_hwnd) = win::hwnd_of(&note_comp.window()) else {
                    return;
                };
                win::attach_follower(note_hwnd, panel_hwnd);
                logerr!("[app] 面板跟随已挂载：settings-{note_id}");
            });
        }

        note_entry.window.set_settings_open(true);
        self.panels.insert(
            id.to_string(),
            PanelEntry {
                window: panel,
                style_dirty_at: None,
            },
        );
        true
    }

    fn close_settings(&mut self, id: &str) {
        if let Some(panel) = self.panels.remove(id) {
            // 先摘跟随钩子再隐藏：跟随表是按 hwnd 存的，不摘会一直涨
            if let (Some(note_hwnd), Some(panel_hwnd)) = (
                self.notes
                    .get(id)
                    .and_then(|e| win::hwnd_of(&e.window.window())),
                win::hwnd_of(&panel.window.window()),
            ) {
                win::detach_follower(note_hwnd, panel_hwnd);
            }
            let _ = panel.window.hide();
        }
        if let Some(entry) = self.notes.get(id) {
            entry.window.set_settings_open(false);
        }
    }

    fn wire_panel_callbacks(&self, panel: &SettingsWindow, id: &str) {
        let note_id = id.to_string();

        // ---------- 改名
        {
            let nid = note_id.clone();
            let app = self.weak_self();
            panel.on_on_title_edited(move |title| {
                let normalized = store::normalize_title(title.as_str());
                let _ = store::update_note(&nid, |note| note.title = normalized.clone());
                // 便签标题栏要立刻跟着变（面板与便签是两个窗口，必须手动同步）
                if let Some(entry) = app.borrow().notes.get(&nid) {
                    entry.window.set_note_title(normalized.into());
                }
                app.borrow_mut().mark_style_dirty(&nid);
            });
        }

        // ---------- 配色
        {
            let nid = note_id.clone();
            let app = self.weak_self();
            panel.on_on_color_picked(move |index| {
                let name = color_name(index).to_string();
                app.borrow_mut()
                    .apply_style_change(&nid, |note| note.color = name);
            });
        }

        // ---------- 深浅
        {
            let nid = note_id.clone();
            let app = self.weak_self();
            panel.on_on_theme_picked(move |dark| {
                let theme = if dark { "dark" } else { "light" }.to_string();
                app.borrow_mut()
                    .apply_style_change(&nid, |note| note.theme = theme);
            });
        }

        // ---------- 字号
        {
            let nid = note_id.clone();
            let app = self.weak_self();
            panel.on_on_font_picked(move |tier| {
                let name = font_name(tier).to_string();
                app.borrow_mut()
                    .apply_style_change(&nid, |note| note.font_size = name);
            });
        }

        // ---------- 透明度：拖动实时预览、松手落盘
        {
            let nid = note_id.clone();
            let app = self.weak_self();
            panel.on_on_opacity_changed(move |value| {
                let normalized = store::normalize_opacity(value as f64);
                let app = app.borrow();
                // 便签立刻跟着变（实时预览），但不刷盘
                if let Some(entry) = app.notes.get(&nid) {
                    entry.window.set_card_opacity(normalized as f32);
                }
                // ⚠️ 面板**自己**也必须回写：滑块手柄位置和面板底色都由它派生。
                // 漏掉这一行时表现为两个症状：①手柄拖了不动（停在旧位置）
                // ②面板背景不跟随（用户反馈"透明度没跟着变"）。
                if let Some(p) = app.panels.get(&nid) {
                    p.window.set_card_opacity(normalized as f32);
                    p.window.set_opacity_label(opacity_label(normalized).into());
                }
                let _ = store::update_note(&nid, |note| note.opacity = normalized);
            });
        }
        {
            let nid = note_id.clone();
            let app = self.weak_self();
            panel.on_on_opacity_committed(move |value| {
                let normalized = store::normalize_opacity(value as f64);
                let _ = store::update_note(&nid, |note| note.opacity = normalized);
                let _ = store::flush();
                // 文案要跟着变
                if let Some(p) = app.borrow().panels.get(&nid) {
                    p.window.set_opacity_label(opacity_label(normalized).into());
                }
            });
        }

        // ---------- 关闭
        {
            let nid = note_id.clone();
            let app = self.weak_self();
            panel.on_on_close(move || {
                app.borrow_mut().close_settings(&nid);
            });
        }

        // ---------- 隐藏便签
        {
            let nid = note_id.clone();
            let app = self.weak_self();
            panel.on_on_hide_note(move || {
                app.borrow_mut().hide_note(&nid);
            });
        }

        // ---------- 删除便签
        {
            let nid = note_id.clone();
            let app = self.weak_self();
            panel.on_on_delete_note(move || {
                app.borrow_mut().delete_note(&nid);
            });
        }
    }

    /// 应用一次外观改动：写 store、刷便签 UI、标脏等防抖落盘。
    fn apply_style_change(&mut self, id: &str, f: impl FnOnce(&mut store::Note)) {
        let _ = store::update_note(id, f);
        self.sync_note(id);
        self.mark_style_dirty(id);
    }

    fn mark_style_dirty(&mut self, id: &str) {
        if let Some(panel) = self.panels.get_mut(id) {
            panel.style_dirty_at = Some(Instant::now());
        }
        if let Some(entry) = self.notes.get_mut(id) {
            entry.appearance_dirty_at = Some(Instant::now());
        }
    }

    // ------------------------------------------------------------ 便签生命周期

    fn new_note(&mut self) {
        let note = match store::create_note() {
            Ok(note) => note,
            Err(err) => {
                logerr!("[app] 新建便签失败：{err}");
                return;
            }
        };
        let _ = store::flush();
        self.open_note(note, false);
        // 新窗口拿焦点，用户可以直接开打
        if let Some(entry) = self.order.last().and_then(|id| self.notes.get(id)) {
            let _ = entry.window.show();
        }
    }

    /// 隐藏便签：数据保留，`visible=false`，窗口关闭。
    fn hide_note(&mut self, id: &str) {
        let _ = store::update_note(id, |note| note.visible = false);
        let _ = store::flush();
        self.close_settings(id);
        self.destroy_note_window(id);
        self.refresh_tray();
    }

    /// 删除便签：**先落盘再销毁窗口**，顺序反了会留下"窗口还在但数据没了"。
    fn delete_note(&mut self, id: &str) {
        match store::remove_note(id) {
            Ok(true) => {}
            Ok(false) => return,
            Err(err) => {
                logerr!("[app] 删除便签失败：{err}");
                return;
            }
        }
        self.close_settings(id);
        self.destroy_note_window(id);
        let _ = store::flush();

        // 最后一张删掉就退出（旧版行为：删完不留一个空壳在跑）
        if self.order.is_empty() {
            self.quit();
        } else {
            self.refresh_tray();
        }
    }

    fn destroy_note_window(&mut self, id: &str) {
        if let Some(entry) = self.notes.remove(id) {
            let _ = entry.window.hide();
            // 显式释放原生层引用（owner 链、钩子）
            if let Some(hwnd) = win::hwnd_of(&entry.window.window()) {
                win::layer::release(hwnd);
            }
        }
        self.order.retain(|existing| existing != id);
    }

    /// 显示全部便签（托盘「全部显示」）。
    fn show_all(&mut self) {
        for note in store::notes() {
            if !note.visible {
                let _ = store::update_note(&note.id, |item| item.visible = true);
            }
        }
        let _ = store::flush();
        let ids: Vec<String> = store::notes().into_iter().map(|note| note.id).collect();
        for id in ids {
            if self.notes.contains_key(&id) {
                self.sync_note(&id);
                if let Some(entry) = self.notes.get(&id) {
                    let _ = entry.window.show();
                }
            } else if let Some(note) = store::note(&id) {
                self.open_note(note, true);
            }
        }
        self.refresh_tray();
    }

    /// 全部隐藏（托盘「全部隐藏」）。不退出程序。
    fn hide_all(&mut self) {
        let ids: Vec<String> = self.order.clone();
        for id in ids {
            self.hide_note(&id);
        }
        self.refresh_tray();
    }

    /// 唤起某张便签（托盘列表点击 / `--raise-all`）。
    fn raise_note(&mut self, index: usize) {
        let Some(id) = self.order.get(index).cloned() else {
            return;
        };
        if let Some(entry) = self.notes.get(&id) {
            let _ = entry.window.show();
            if let Some(hwnd) = win::hwnd_of(&entry.window.window()) {
                win::layer::raise_notes(&[hwnd]);
            }
        } else if let Some(note) = store::note(&id) {
            self.open_note(note, true);
        }
    }

    /// 抬起全部便签（托盘左键 / `--raise-all`）。
    fn raise_all(&mut self) {
        let hwnds: Vec<_> = self
            .order
            .iter()
            .filter_map(|id| self.notes.get(id))
            .filter_map(|entry| win::hwnd_of(&entry.window.window()))
            .collect();
        if !hwnds.is_empty() {
            win::layer::raise_notes(&hwnds);
        }
        for entry in self.notes.values() {
            let _ = entry.window.show();
        }
    }

    /// 沉到桌面之上（`--sink-notes`）。置顶的便签不受影响。
    fn sink_all(&mut self) {
        let hwnds: Vec<_> = self
            .notes
            .values()
            .filter_map(|entry| win::hwnd_of(&entry.window.window()))
            .collect();
        if !hwnds.is_empty() {
            win::layer::sink_all_notes(&hwnds);
        }
    }

    // ------------------------------------------------------------ 定时器

    /// 防抖落盘。每帧调一次太贵，挂在 Slint 的 100ms 定时器上足够。
    ///
    /// 三个域各自独立：正文 / 几何 / 外观的阈值不同，混在一起会让
    /// 拖动透明度的刷盘次数跟着几何抖动一起涨。
    fn tick(&mut self) {
        let now = Instant::now();

        // ---------- 正文 / 待办
        let mut flush_text = false;
        for entry in self.notes.values_mut() {
            if let Some(at) = entry.text_dirty_at {
                if now.duration_since(at) >= TEXT_SAVE_DEBOUNCE {
                    entry.text_dirty_at = None;
                    flush_text = true;
                }
            }
        }
        if flush_text {
            if let Err(err) = store::flush() {
                logerr!("[app] 正文落盘失败：{err}");
            }
        }

        // ---------- 几何
        let mut geometry_updates: Vec<(String, store::WindowGeometry)> = Vec::new();
        for (id, entry) in self.notes.iter_mut() {
            // 先把"该不该落盘"判断完，再决定读不读几何
            let due = match entry.geometry_dirty_at {
                Some(at) => now.duration_since(at) >= GEOMETRY_DEBOUNCE,
                None => false,
            };
            if !due {
                continue;
            }
            entry.geometry_dirty_at = None;

            // 折叠态不写矮高度（契约 §2 第 2 条）。这里读的是 store 里已有的
            // collapsed 状态，不是 UI 的瞬时值。
            let collapsed = store::note(id).map(|note| note.collapsed).unwrap_or(false);
            if collapsed {
                continue;
            }
            let window = &entry.window;
            let pos = window.window().position();
            let size = window.window().size();
            geometry_updates.push((
                id.clone(),
                store::WindowGeometry {
                    x: pos.x,
                    y: pos.y,
                    width: size.width,
                    height: size.height,
                },
            ));
        }
        if !geometry_updates.is_empty() {
            for (id, geometry) in geometry_updates {
                let _ = store::update_note(&id, |note| note.bounds = Some(geometry));
            }
            if let Err(err) = store::flush() {
                logerr!("[app] 几何落盘失败：{err}");
            }
        }

        // ---------- 外观
        let mut flush_style = false;
        let mut done_panels = Vec::new();
        for (id, panel) in self.panels.iter_mut() {
            if let Some(at) = panel.style_dirty_at {
                if now.duration_since(at) >= APPEARANCE_DEBOUNCE {
                    panel.style_dirty_at = None;
                    done_panels.push(id.clone());
                    flush_style = true;
                }
            }
        }
        for id in &done_panels {
            self.sync_note(id);
        }
        for entry in self.notes.values_mut() {
            if let Some(at) = entry.appearance_dirty_at {
                if now.duration_since(at) >= APPEARANCE_DEBOUNCE {
                    entry.appearance_dirty_at = None;
                    flush_style = true;
                }
            }
        }
        if flush_style {
            if let Err(err) = store::flush() {
                logerr!("[app] 外观落盘失败：{err}");
            }
        }

        // ---------- 几何变化检测
        //
        // 这是"用户拖动了窗口"的唯一可靠信号：Slint 没有 Moved 回调，
        // 只能轮询位置。只在值真的变了时才标脏，避免每 100ms 刷一次盘。
        let mut changed: Vec<String> = Vec::new();
        for (id, entry) in self.notes.iter() {
            if entry.geometry_dirty_at.is_some() {
                continue;
            }
            let pos = entry.window.window().position();
            let stored = store::note(id).and_then(|note| note.bounds);
            let differs = match stored {
                Some(bounds) => {
                    bounds.x != pos.x
                        || bounds.y != pos.y
                        || bounds.width != entry.window.window().size().width
                        || bounds.height != entry.window.window().size().height
                }
                None => true,
            };
            if differs {
                changed.push(id.clone());
            }
        }
        for id in changed {
            if let Some(entry) = self.notes.get_mut(&id) {
                entry.geometry_dirty_at = Some(now);
            }
            // 设置面板要跟着便签移动，但**不**走 400ms 防抖（视觉上会脱节）
            self.follow_note_position(&id);
        }
    }

    /// 设置面板该落在哪（物理像素）。**唯一**的位置算式，open 与跟随共用。
    ///
    /// 规则（与旧版一致）：挂便签**右侧**、上沿与便签顶对齐；右侧放不下就翻到左侧。
    /// 两边都放不下（便签比屏幕还宽）时退回右侧，交给系统夹取。
    ///
    /// 之前的 bug 是 `follow_note_position` 里直接写了 `set_position(pos.x, pos.y)`，
    /// 把面板怼到便签左上角、盖住便签本体——用户反馈的"乱跑"就是这个。
    fn panel_anchor(&self, id: &str, panel_size: slint::PhysicalSize) -> Option<(i32, i32)> {
        let entry = self.notes.get(id)?;
        let hwnd = win::hwnd_of(&entry.window.window())?;
        let pos = entry.window.window().position();
        let size = entry.window.window().size();
        let scale = entry.window.window().scale_factor().max(0.5);
        let gap = (PANEL_GAP_PX * scale).round() as i32;

        let work = win::window::work_area_for_window(hwnd);
        let (work_left, work_right) = match work {
            Some(rect) => (rect.left, rect.right),
            // 拿不到显示器信息时按 1920 保守估（只影响翻转判断，不影响正确性）
            None => (0, (1920.0 * scale).round() as i32),
        };

        let right_x = pos.x + size.width as i32 + gap;
        let fits_right = right_x + panel_size.width as i32 <= work_right;
        let left_x = pos.x - gap - panel_size.width as i32;

        let x = if fits_right {
            right_x
        } else if left_x >= work_left {
            left_x
        } else {
            right_x
        };
        Some((x, pos.y))
    }

    /// 设置面板跟随便签位置。立即执行，不进防抖。
    ///
    /// 只在**程序化**改变便签位置时兜底（用户拖动由 `WM_MOVING` 钩子实时跟随，
    /// 那条路径根本不经过这里——拖动期间事件循环是停的）。
    fn follow_note_position(&self, id: &str) {
        let Some(panel) = self.panels.get(id) else {
            return;
        };
        let Some((x, y)) = self.panel_anchor(id, panel.window.window().size()) else {
            return;
        };
        panel
            .window
            .window()
            .set_position(slint::PhysicalPosition::new(x, y));
    }

    // ------------------------------------------------------------ 退出

    fn quit(&mut self) {
        self.quitting = true;
        if let Err(err) = store::flush() {
            logerr!("[app] 退出前落盘失败：{err}");
        }
        // 隐藏所有窗口 → 事件循环自然结束
        for (_, panel) in self.panels.drain() {
            let _ = panel.window.hide();
        }
        for (_, entry) in self.notes.drain() {
            if let Some(hwnd) = win::hwnd_of(&entry.window.window()) {
                win::layer::release(hwnd);
            }
            let _ = entry.window.hide();
        }
        self.order.clear();
        if let Some(tray) = self.tray.as_ref() {
            let _ = tray.hide();
        }
        slint::quit_event_loop().ok();
    }

    // ------------------------------------------------------------ 单实例命令

    /// 处理从另一个进程转发过来的一条命令。
    fn handle_forwarded(&mut self, forwarded: ipc::Forwarded) {
        let argv: Vec<String> = forwarded.argv.clone();
        let Some(mut invocation) = cli::parse_forwarded(&argv) else {
            return;
        };
        // `--out` 的相对路径按**发起命令那个进程**的 cwd 解析
        cli::relocate_relative_out(&mut invocation, &forwarded.cwd);
        // dump / check 是"导出"语义：转发方进程已经退出，结果只能落在**主实例**这里，
        // 所以这里必须真的执行，不能跳过。
        let code = self.run_invocation(&invocation);
        if code != cli::EXIT_OK && !self.quitting {
            logerr!("[app] 转发命令返回 {code}");
        }
        if invocation.exit_after_dump {
            self.quit();
        }
    }

    fn set_pin_one(&mut self, id: &str, pinned: bool) {
        if store::note(id).is_none() {
            return;
        }
        let _ = store::update_note(id, |note| note.pinned = pinned);
        let _ = store::flush();
        if let Some(entry) = self.notes.get(id) {
            entry.window.set_pinned(pinned);
            if let Some(hwnd) = win::hwnd_of(&entry.window.window()) {
                win::layer::set_user_pinned(hwnd, pinned);
            }
        }
        if let Some(panel) = self.panels.get(id) {
            if let Some(hwnd) = win::hwnd_of(&panel.window.window()) {
                win::layer::set_user_pinned(hwnd, pinned);
            }
        }
    }

    fn set_pin_all(&mut self, pinned: bool) {
        let ids: Vec<String> = store::notes().into_iter().map(|note| note.id).collect();
        for id in ids {
            self.set_pin_one(&id, pinned);
        }
    }

    // ------------------------------------------------------------ 诊断输出

    /// `--dump` / `--check` / 托盘「导出诊断」共用。
    ///
    /// win 层的 `diag::Snapshot` 与 `cli::Dump` 是**两套结构**：前者判不变量、
    /// 后者管序列化。这里各喂一次、做一次显式字段映射，不为了"少写几行"
    /// 去改任何一边的契约（那会打挂回归脚本）。
    ///
    /// `with_check = true` 时按 `--check` 语义写 `%TEMP%\sticky-check.txt` / `.json`，
    /// 并把断言结果（0 通过 / 1 有违反）作为返回值；`false` 时只写 dump 的 JSON。
    fn write_diagnostics(&self, dump_path: &Path, with_check: bool) -> i32 {
        let snapshot = store::snapshot();
        let store_path = store::path();
        let portable = store::portable();

        // 窗口列表：(label, note_id, hwnd)。label 前缀是与 --check 的约定。
        let mut windows: Vec<(String, String, isize)> = Vec::new();
        for id in &self.order {
            if let Some(entry) = self.notes.get(id) {
                if let Some(hwnd) = win::hwnd_of(&entry.window.window()) {
                    windows.push((format!("note-{id}"), id.clone(), hwnd.0 as isize));
                }
            }
        }
        for (id, panel) in &self.panels {
            if let Some(hwnd) = win::hwnd_of(&panel.window.window()) {
                windows.push((format!("settings-{id}"), id.clone(), hwnd.0 as isize));
            }
        }

        let (collected, foreground) = win::diag::collect(&windows);

        // ---- win 层快照（判不变量）
        let mut snap = win::diag::Snapshot::empty();
        snap.timestamp = win::diag::timestamp();
        snap.dpi_awareness = win::diag::dpi_awareness();
        snap.store_path = store_path.display().to_string();
        snap.portable = portable;
        snap.foreground = foreground.clone();
        snap.notes = snapshot
            .notes
            .iter()
            .map(|note| win::diag::NoteInfo {
                id: note.id.clone(),
                title: note.title.clone(),
                pinned: note.pinned,
                collapsed: note.collapsed,
                visible: note.visible,
                bounds: note.bounds.map(|bounds| win::diag::Bounds {
                    x: bounds.x,
                    y: bounds.y,
                    width: bounds.width,
                    height: bounds.height,
                }),
            })
            .collect();
        snap.windows = collected.clone();
        let outcome = win::diag::run_checks(&mut snap);

        // ---- cli 层 dump（序列化）
        let parts = cli::WindowParts {
            dpi_awareness: snap.dpi_awareness.clone(),
            foreground: cli::Foreground {
                hwnd: foreground.hwnd,
                class: foreground.class,
                title: foreground.title,
                is_ours: foreground.is_ours,
                z: foreground.z,
            },
            windows: collected.into_iter().map(to_window_entry).collect(),
        };
        let dump = cli::Dump::from_parts(&snapshot, &store_path, portable, parts)
            .with_violations(outcome.violations());

        let report = cli::CheckReport::new(
            outcome
                .checks
                .iter()
                .map(|item| {
                    cli::CheckItem::new(item.id, item.name, item.status, item.detail.clone())
                })
                .collect(),
        );

        // win 层与 cli 层各自汇总一次（前者判不变量、后者落盘）。两边数字对不上
        // 说明有一边漏项了——宁可吼一声，也别让脚本读到一个自相矛盾的报告。
        if outcome.passed != report.passed || outcome.total != report.total {
            logerr!(
                "[app] 检查汇总不一致：win 层 {}/{}(ok={}) vs cli 层 {}/{}(ok={})",
                outcome.passed, outcome.total, outcome.ok, report.passed, report.total, report.ok
            );
        }
        logln!(
            "[app] 诊断快照：pid={} units={}，{} 张便签 / {} 个窗口",
            snap.pid,
            snap.units,
            snap.notes.len(),
            snap.windows.len()
        );

        if with_check {
            if let Err(err) = cli::write_check_files(&dump, &report, dump_path) {
                logerr!("[app] 写出诊断失败：{err}");
                return cli::EXIT_WRITE_FAILURE;
            }
            cli::console_notice(&format!(
                "检查完成：{}/{} 通过，结果见 {}",
                report.passed,
                report.total,
                cli::check_paths().0.display()
            ));
            return report.exit_code();
        }

        if let Err(err) = dump.write_to(dump_path) {
            logerr!("[app] 写出诊断失败：{err}");
            return cli::EXIT_WRITE_FAILURE;
        }
        cli::console_notice(&format!("诊断已导出：{}", dump_path.display()));
        cli::EXIT_OK
    }

    // ------------------------------------------------------------ 辅助

    /// 把 `Rc<RefCell<App>>` 强引用化，供回调捕获。
    ///
    /// 存的是 `Weak`（见字段 `self_ref`），所以这里升级失败只可能发生在
    /// App 已经被销毁之后——那种情况下回调本来也不该再被触发，
    /// 但 Slint 的 callback 可能在 `hide()` 与 Drop 之间被排队的
    /// 事件触发一次，所以**不能 panic**，返回一个空 App 会让后续操作
    /// 静默失败（比崩掉好）。
    fn weak_self(&self) -> Rc<RefCell<App>> {
        self.self_ref.upgrade().expect("App 已被销毁")
    }

    // ------------------------------------------------------------ 启动命令

    /// 本进程的命令是否已经可以执行了。
    ///
    /// 判据（契约第 4 节末尾「无实例时先起应用再执行，不许 dump 半成品」）：
    /// 1. 至少过了 [`StartupCommand::MIN_GRACE`]——HWND 在第一个 winit 事件到达时才有效；
    /// 2. 已开便签的窗口**全部**拿到 HWND（拿不到但还没到 [`StartupCommand::MAX_WAIT`] 就继续等）；
    /// 3. 超时则放行，宁可 dump 里少几个窗口也不把脚本挂死。
    fn startup_ready(&self, startup: &StartupCommand) -> bool {
        let waited = startup.started_at.elapsed();
        if waited >= StartupCommand::MAX_WAIT {
            logerr!("[app] 等窗口就绪超时（{}ms），仍按现状执行命令", waited.as_millis());
            return true;
        }
        if waited < StartupCommand::MIN_GRACE {
            return false;
        }
        self.notes
            .values()
            .all(|entry| win::hwnd_of(&entry.window.window()).is_some())
    }

    /// 心跳里调：启动命令一旦就绪就执行一次。
    ///
    /// 与 [`App::handle_forwarded`] 的区别只在"谁来执行"——这里执行的是**本进程自己
    /// 命令行带的那份**，转发来的那份由 [`drain_forwarded`] 处理。两边共用
    /// [`App::run_invocation`]，语义保持一致。
    fn poll_startup(&mut self) {
        let Some(startup) = self.startup.as_ref() else {
            return;
        };
        if !self.startup_ready(startup) {
            return;
        }
        let startup = self.startup.take().expect("刚判断过 Some");
        let code = self.run_invocation(&startup.invocation);
        if startup.invocation.exit_after_dump || startup.invocation.wants_check() {
            // `--check` 本身就是"跑完就退"的脚本接口：契约要求退出码 0/1 可判，
            // 所以即使没显式给 `--exit-after-dump` 也退出，否则脚本永远等不到退出码。
            self.exit_code = code;
            self.quit();
        }
    }

    /// 执行一份解析好的命令行，返回 `--check` 的退出码（没有 check 时是 0）。
    fn run_invocation(&mut self, invocation: &cli::Invocation) -> i32 {
        let mut code = cli::EXIT_OK;
        for command in &invocation.commands {
            match command {
                cli::Command::RaiseAll => self.raise_all(),
                cli::Command::SinkNotes => self.sink_all(),
                cli::Command::NewNote => self.new_note(),
                cli::Command::SetPin { target, pinned } => match target {
                    cli::PinTarget::Auto => {
                        // 全开 → 全关（旧版语义）
                        let all_pinned = store::notes().iter().all(|note| note.pinned);
                        self.set_pin_all(!all_pinned);
                    }
                    cli::PinTarget::Id(id) => self.set_pin_one(id, *pinned),
                },
                cli::Command::DeleteNote(id) => self.delete_note(id),
                // `--check` 自己也会写一份 dump（cli::write_check_files 里做），
                // 所以这里只按 check 处理，不重复写第二份。
                cli::Command::Check => {
                    code = self.write_diagnostics(&invocation.dump_path(), true);
                }
                cli::Command::Dump => {
                    if code == cli::EXIT_OK {
                        code = self.write_diagnostics(&invocation.dump_path(), false);
                    }
                }
            }
        }
        code
    }
}

// ---------------------------------------------------------------- 结构转换

/// `win::diag::WindowInfo` → `cli::WindowEntry`。
///
/// 两套结构的**字段名一致但类型不同**（`Rect` / `ClientRect` 各有自己的定义），
/// 所以必须显式映射，不能 `Into`。改任一边的字段都要来这里同步。
fn to_window_entry(info: win::diag::WindowInfo) -> cli::WindowEntry {
    cli::WindowEntry {
        label: info.label,
        note_id: info.note_id,
        hwnd: info.hwnd,
        exstyle: info.exstyle,
        topmost: info.topmost,
        noactivate: info.noactivate,
        toolwindow: info.toolwindow,
        owner_hwnd: info.owner_hwnd,
        owner_class: info.owner_class,
        owner_owner_class: info.owner_owner_class,
        class: info.class,
        title: info.title,
        visible: info.visible,
        iconic: info.iconic,
        focused: info.focused,
        rect: cli::Rect {
            x: info.rect.x,
            y: info.rect.y,
            w: info.rect.w,
            h: info.rect.h,
        },
        client: cli::ClientSize {
            w: info.client.w,
            h: info.client.h,
        },
        z: info.z,
        z_total: info.z_total,
    }
}

// ---------------------------------------------------------------- 自启动

/// 读注册表判断是否已启用开机自启。
#[cfg(windows)]
fn autostart_enabled() -> bool {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
        REG_SZ,
    };

    let subkey: HSTRING = "Software\\Microsoft\\Windows\\CurrentVersion\\Run".into();
    let value: HSTRING = AUTOSTART_VALUE_NAME.into();
    let mut key = HKEY::default();
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &subkey, None, KEY_READ, &mut key) };
    if status != ERROR_SUCCESS {
        return false;
    }
    let mut kind = REG_SZ;
    let mut size: u32 = 0;
    let status = unsafe {
        RegQueryValueExW(key, &value, None, Some(&mut kind), None, Some(&mut size))
    };
    unsafe {
        let _ = RegCloseKey(key);
    }
    status == ERROR_SUCCESS && size > 2
}

#[cfg(not(windows))]
fn autostart_enabled() -> bool {
    false
}

/// 开关开机自启（写 `HKCU\...\Run`）。返回写入后真实的状态。
#[cfg(windows)]
fn set_autostart(enabled: bool) -> bool {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY,
        HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ,
    };

    let subkey: HSTRING = "Software\\Microsoft\\Windows\\CurrentVersion\\Run".into();
    let value: HSTRING = AUTOSTART_VALUE_NAME.into();
    let mut key = HKEY::default();
    let status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &subkey, None, KEY_SET_VALUE, &mut key) };
    if status != ERROR_SUCCESS {
        logerr!("[app] 打开自启注册表项失败：{status:?}");
        return autostart_enabled();
    }

    if enabled {
        let exe = std::env::current_exe()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        let data: Vec<u16> = exe
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // REG_SZ 的数据是 UTF-16 字节串。用 `as_bytes` 而不是 `from_raw_parts`：
        // 后者在内层 `unsafe` 块外会被拒（那是另一个 unsafe 上下文）。
        let bytes: &[u8] = unsafe {
            std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), data.len() * 2)
        };
        let status = unsafe { RegSetValueExW(key, &value, None, REG_SZ, Some(bytes)) };
        if status != ERROR_SUCCESS {
            logerr!("[app] 写自启注册表失败：{status:?}");
        }
    } else {
        let status = unsafe { RegDeleteValueW(key, &value) };
        if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
            logerr!("[app] 删自启注册表失败：{status:?}");
        }
    }

    unsafe {
        let _ = RegCloseKey(key);
    }
    let _ = store::update_settings(|settings| settings.autostart = enabled);
    let _ = store::flush();
    autostart_enabled()
}

#[cfg(not(windows))]
fn set_autostart(_enabled: bool) -> bool {
    false
}

// ---------------------------------------------------------------- 剪贴板快捷键

/// 给当前焦点窗口发 Ctrl+X / C / V / A。
///
/// 为什么不在 Slint 里直接调 `TextInput.cut()`：待办行的输入框在 `for` 里，
/// Slint 不允许跨 `for` 引用元素，拿不到"当前聚焦的那个"。
/// 而快捷键是 Slint 的 `TextInput` 本来就支持的路径，语义也最一致
/// （用户按 Ctrl+C 和点菜单"复制"完全等价；正文与待办行都自动生效）。
///
/// 为什么用裸 FFI 而不是 `windows` crate：`keybd_event` / `VK_*` /
/// `KEYEVENTF_KEYUP` 全在 `Win32_UI_Input_KeyboardAndMouse` feature 下，
/// 而 Cargo.toml 没有开它。与 `ipc.rs` 的选择一致——那里同样只用裸 FFI，
/// 避免底层模块被 feature 开关牵连。只为四个组合键改构建配置不值得，
/// 那也不该由编排层决定。
#[cfg(windows)]
fn send_clipboard_shortcut(action: &str) {
    // user32!keybd_event(bVk, bScan, dwFlags, dwExtraInfo)
    #[link(name = "user32")]
    extern "system" {
        fn keybd_event(b_vk: u8, b_scan: u8, dw_flags: u32, dw_extra_info: usize);
    }

    const VK_CONTROL: u8 = 0x11;
    const VK_A: u8 = 0x41;
    const VK_C: u8 = 0x43;
    const VK_V: u8 = 0x56;
    const VK_X: u8 = 0x58;
    const KEYEVENTF_KEYUP: u32 = 0x0002;

    let key = match action {
        "cut" => VK_X,
        "copy" => VK_C,
        "paste" => VK_V,
        "select-all" => VK_A,
        _ => return,
    };

    // 按下 Ctrl → 按下 key → 松开 key → 松开 Ctrl。
    // 不检查 GetAsyncKeyState：用户此刻按住 Ctrl 也不会出错，
    // 重复「按下 Ctrl」在 Windows 上等价于「已按下」。
    unsafe {
        keybd_event(VK_CONTROL, 0, 0, 0);
        keybd_event(key, 0, 0, 0);
        keybd_event(key, 0, KEYEVENTF_KEYUP, 0);
        keybd_event(VK_CONTROL, 0, KEYEVENTF_KEYUP, 0);
    }
}

#[cfg(not(windows))]
fn send_clipboard_shortcut(_action: &str) {}

// ---------------------------------------------------------------- 入口

/// 启动整个应用：建窗口、执行本进程命令、跑事件循环。
///
/// 调用方（`main.rs`）已经按契约 4c 做完了前三步，这里**不重复**：
///
/// 1. ~~`store::init()`~~ —— 已由 `main` 在最早调用（OnceLock 只允许一次）；
/// 2. ~~`ipc::acquire()`~~ —— 已由 `main` 判定主/转发，`primary` 由这里接管所有权；
/// 3. 建 App + 托盘 + 恢复便签 —— 此时才有窗口可操作；
/// 4. 心跳 —— 起来之后才开始执行启动命令 / 轮询转发命令；
/// 5. `slint::run_event_loop()`。
///
/// 返回进程退出码（`--check` 的 0/1；普通运行是 0）。
/// 中途任何一步失败都要能干净退出，不能留一个"没有窗口但进程还在"的僵尸。
pub fn run(primary: ipc::Primary, invocation: Option<cli::Invocation>) -> Result<i32, String> {
    // 3. 应用
    //
    // 自引用的建立顺序：先 `Rc::new`，再由 `attach_self` 把 `Weak` 塞进 App。
    // 顺序反了就拿不到 Weak（Rc 还不存在）。
    let app = Rc::new(RefCell::new(App::new()));
    app.borrow_mut().attach_self(Rc::downgrade(&app));

    {
        let mut guard = app.borrow_mut();
        guard.primary = Some(primary);
        // 启动命令先挂起来，等窗口 HWND 就绪后由 `poll_startup` 执行
        // （契约第 4 节末尾：不许 dump 半成品）。
        guard.startup = invocation.map(|invocation| StartupCommand {
            invocation,
            started_at: Instant::now(),
        });
    }

    // 自启动状态以系统真值为准（store 里的可能因为手动删注册表而过期）
    let _ = store::update_settings(|settings| settings.autostart = autostart_enabled());

    // 4. 托盘（先建托盘：即使一个便签都没恢复，用户也能从托盘新建）
    if let Err(err) = build_tray(&app) {
        // 托盘起不来不算致命：窗口还能用，只是没有"退出程序"入口。
        // 但一定要吼出来，否则用户找不到退出方式。
        logerr!("[app] 托盘创建失败（不影响便签窗口）：{err}");
    }

    // 5. 恢复便签
    app.borrow_mut().restore();

    // 一张都没有时建一张，用户双击 exe 得看到东西
    if app.borrow().notes.is_empty() {
        app.borrow_mut().new_note();
    }

    // 6. 单实例唤醒
    //
    // `set_wake` 的回调跑在 wndproc 里（主线程，但**不能**碰 RefCell/UI），
    // 而且签名要求 `Fn + Send + Sync`——`Rc`/`Weak` 都不满足。
    // 所以这里不排 `invoke_from_event_loop`（那也需要 Send），
    // 只置一个 `AtomicBool`，由 100ms 心跳去消费。
    // 代价是命令最多晚 100ms 生效，对"再来一次 exe"这种场景完全够。
    if let Some(primary) = app.borrow().primary.as_ref() {
        primary.set_wake(|| {
            FORWARDED_PENDING.store(true, std::sync::atomic::Ordering::Relaxed);
        });
    }

    // 7. 100ms 心跳：防抖落盘 + 几何变化检测 + 启动命令 + 转发命令轮询
    let timer = slint::Timer::default();
    {
        let weak = Rc::downgrade(&app);
        timer.start(
            TimerMode::Repeated,
            Duration::from_millis(100),
            move || {
                let Some(app) = weak.upgrade() else {
                    return;
                };
                app.borrow_mut().tick();
                app.borrow_mut().poll_startup();
                drain_forwarded(&app);
            },
        );
    }

    // 8. 跑事件循环
    let result = slint::run_event_loop();
    timer.stop();

    // 退出前把还没落盘的改动刷掉
    if let Err(err) = store::flush() {
        logerr!("[app] 退出落盘失败：{err}");
    }
    result.map_err(|err| format!("事件循环失败：{err}"))?;
    // 先取出来再返回：`Ref` 的临时值会活到函数末尾，晚于 `app` 析构，
    // 直接写在尾表达式里会报 "does not live long enough"。
    let exit_code = app.borrow().exit_code;
    Ok(exit_code)
}

/// 把已排队但还没处理的转发命令全部消费掉。
fn drain_forwarded(app: &Rc<RefCell<App>>) {
    // 先把命令取出来再处理：`handle_forwarded` 会再借 App，
    // 在借用未释放时重入 RefCell 会 panic。
    let mut pending = Vec::new();
    {
        let guard = app.borrow();
        let Some(primary) = guard.primary.as_ref() else {
            return;
        };
        while let Ok(forwarded) = primary.receiver().try_recv() {
            pending.push(forwarded);
        }
    }
    // 无论标志位有没有置过，队列里真的有命令就处理（标志位只是"提前叫醒"，
    // 心跳本来每 100ms 就会来一趟，二者不冲突）
    FORWARDED_PENDING.store(false, std::sync::atomic::Ordering::Relaxed);
    for forwarded in pending {
        app.borrow_mut().handle_forwarded(forwarded);
    }
}

/// 建托盘 + 挂菜单回调。
fn build_tray(app: &Rc<RefCell<App>>) -> Result<(), slint::PlatformError> {
    let tray = TrayIcon::new()?;

    // 图标：外部文件优先（方便用户换），没有就用**编译期嵌进来**的内置图标。
    //
    // 以前找不到文件就留空图标 —— 托盘里只剩一块看不见的透明区域，
    // 用户根本找不到入口。现在 `include_bytes!` 把 `assets/tray.png` 烤进 exe，
    // 因此**永远**有图标，也顺带消掉了"发布时忘了带 png"这个坑。
    let image = tray_icon_path()
        .and_then(|path| slint::Image::load_from_path(&path).ok())
        .unwrap_or_else(embedded_tray_icon);
    tray.set_tray_icon(image);

    {
        let weak = Rc::downgrade(app);
        tray.on_on_tray_clicked(move || {
            if let Some(app) = weak.upgrade() {
                app.borrow_mut().raise_all();
            }
        });
    }
    {
        let weak = Rc::downgrade(app);
        tray.on_on_activate_note(move |index| {
            if let Some(app) = weak.upgrade() {
                app.borrow_mut().raise_note(index as usize);
            }
        });
    }
    {
        let weak = Rc::downgrade(app);
        tray.on_on_new_note(move || {
            if let Some(app) = weak.upgrade() {
                app.borrow_mut().new_note();
            }
        });
    }
    {
        let weak = Rc::downgrade(app);
        tray.on_on_show_all(move || {
            if let Some(app) = weak.upgrade() {
                app.borrow_mut().show_all();
            }
        });
    }
    {
        let weak = Rc::downgrade(app);
        tray.on_on_hide_all(move || {
            if let Some(app) = weak.upgrade() {
                app.borrow_mut().hide_all();
            }
        });
    }
    {
        let weak = Rc::downgrade(app);
        tray.on_on_toggle_autostart(move || {
            let next = !autostart_enabled();
            set_autostart(next);
            if let Some(app) = weak.upgrade() {
                app.borrow().refresh_tray();
            }
        });
    }
    {
        let weak = Rc::downgrade(app);
        tray.on_on_export_diagnostics(move || {
            let Some(app) = weak.upgrade() else { return };
            // 托盘菜单是纯导出，不做断言（断言只归 `--check`）
            let path = cli::default_dump_path();
            app.borrow().write_diagnostics(&path, false);
        });
    }
    {
        let weak = Rc::downgrade(app);
        tray.on_on_quit(move || {
            if let Some(app) = weak.upgrade() {
                app.borrow_mut().quit();
            }
        });
    }

    tray.show().ok();

    {
        let mut guard = app.borrow_mut();
        guard.tray = Some(tray);
    }
    app.borrow().refresh_tray();
    Ok(())
}

/// 托盘图标路径：优先 exe 同级的 `tray.png` / `icon.png`，其次开发期的 assets。
///
/// 这里的文件是**可选覆盖**：找不到时用 [`embedded_tray_icon`]，所以不会出现
/// "空图标、用户找不到托盘入口"的情况。
fn tray_icon_path() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("tray.png"));
            candidates.push(dir.join("icon.png"));
            // 发布目录常见的 assets 子目录
            candidates.push(dir.join("assets").join("tray.png"));
            candidates.push(dir.join("assets").join("icon.png"));
        }
    }
    // 开发期：cargo run 时 exe 在 target/<profile>，cwd 是 crate 根目录
    candidates.push(PathBuf::from("assets/tray.png"));
    candidates.push(PathBuf::from("assets/icon.png"));
    candidates.iter().find(|path| path.is_file()).cloned()
}

/// 编译期嵌进 exe 的托盘图标。
///
/// 用仓库里那张 512×512 的 `assets/icon.png`（便签造型，带圆角和折角）。
/// `include_bytes!` 在编译期把字节烤进二进制，运行期不依赖任何外部文件。
///
/// 想换图标替换这个 png 重新构建；想临时换又不想重编译，就在 exe 同级
/// 放一个 `tray.png` / `icon.png` 覆盖它（[`tray_icon_path`] 优先）。
fn embedded_tray_icon() -> slint::Image {
    const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");
    // `load_from_data`（不是 `load_from_svg_data`——那是给 SVG 的）：
    // 显式声明 `"png"` 格式，让 femtovg 侧走 PNG 解码器。
    slint::Image::load_from_data(ICON_PNG, Some("png")).unwrap_or_default()
}

/// 生成一个 todo id。`store` 的 `TodoItem.id` 只是给前端做 key 用，
/// 不要求是标准 UUID，但保持同一种形态方便排查。
fn uuid_like_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    format!("t{counter:x}{nanos:x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn todo(id: &str, text: &str, done: bool) -> store::TodoItem {
        store::TodoItem {
            id: id.to_string(),
            text: text.to_string(),
            done,
        }
    }

    #[test]
    fn move_todo_item_reorders_without_losing_fields() {
        let mut todos = vec![
            todo("a", "第一条", false),
            todo("b", "第二条", true),
            todo("c", "第三条", false),
        ];

        assert!(move_todo_item(&mut todos, 0, 2));
        assert_eq!(
            todos
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            vec!["b", "c", "a"]
        );
        assert_eq!(todos[2].text, "第一条");
        assert!(!todos[2].done);
        assert!(todos[0].done);

        assert!(move_todo_item(&mut todos, 2, 0));
        assert_eq!(
            todos
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b", "c"]
        );
    }

    #[test]
    fn move_todo_item_ignores_same_or_out_of_range_indexes() {
        let mut todos = vec![todo("a", "A", false), todo("b", "B", false)];

        assert!(!move_todo_item(&mut todos, 1, 1));
        assert!(!move_todo_item(&mut todos, -1, 0));
        assert!(!move_todo_item(&mut todos, 0, 2));
        assert!(!move_todo_item(&mut todos, 2, 0));
        assert_eq!(
            todos
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"]
        );
    }
}
