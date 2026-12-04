//! 从 Slint 窗口拿 HWND，以及在它上面做「无边框便签窗口」需要的 Win32 外观补丁。
//!
//! # 为什么需要这一层
//!
//! Slint 的 `Window`（winit 后端）已经帮我们做了无边框（`no-frame`）、透明（swapchain alpha）、
//! 以及 Windows 上 `WM_ERASEBKGND` 的透明擦除。但下面这些它不管，必须自己调 Win32：
//!
//! - 不占任务栏（`WS_EX_TOOLWINDOW`）；
//! - owner = `Progman`（抗 Win+D，见 `super::layer`）；
//! - 无边框窗口的边缘拉伸（`WM_NCHITTEST`）；
//! - 标题栏拖动用原生 `WM_NCLBUTTONDOWN`（比 winit 的 `drag_window` 更早、更稳）。
//!
//! # 拿 HWND 的时机（本机实测结论，见 README「win 层」）
//!
//! `Window::window_handle()` 在 winit 后端上是 `WinitWindowAccessor::window_handle_06_rc()`，
//! 而它读的是 `winit_window_or_none`：**只有 `ensure_window()` 跑过之后才有 winit 窗口**。
//! `ensure_window()` 由 winit 事件循环的 `create_inactive_windows()` 在**第一次
//! `about_to_wait`** 里调用——也就是说：
//!
//! - 在 `app.run()` 之前（`ComponentHandle::new()` + `window().show()` 之后立刻）调用，
//!   拿到的是 `HandleError::Unavailable`；
//! - 进入事件循环后的第一个「空闲轮」之后才有效。
//!
//! 所以对外只提供 [`attach_when_ready`]：先试一次，失败就 `slint::Timer::single_shot`
//! 以 [`ATTACH_POLL_INTERVAL`] 轮询，拿到就调一次回调、立刻停。

use crate::log::logerr;

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

// raw-window-handle 不单独落到 Cargo.toml：winit 已经把它 re-export 成
// `winit::raw_window_handle`（= raw-window-handle 0.6），slint 又把 winit 整包 re-export 成
// `slint::winit_030::winit`。用这条路径拿 trait，版本天然和 slint/winit 一致，
// 也省掉一行必须跟 slint 同步升级的依赖。
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{ComponentHandle, Timer, TimerMode};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, LRESULT, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetCursorPos, GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindow,
    IsWindowVisible, SendMessageW, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos,
    SetWindowTextW, ShowWindow, GWL_EXSTYLE, GWLP_HWNDPARENT, HTBOTTOM, HTBOTTOMLEFT,
    HTBOTTOMRIGHT, HTCAPTION, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, HWND_BOTTOM,
    HWND_NOTOPMOST, HWND_TOPMOST, LWA_ALPHA, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNOACTIVATE, WM_KEYDOWN, WM_NCDESTROY,
    WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_SYSKEYDOWN, WS_EX_APPWINDOW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};

/// 轮询 HWND 的间隔。
///
/// 实测（Win11 22631 / Slint 1.19 / RLIMIT 正常）第 1 次轮询（约 16ms）就拿到了；
/// 给到 16 次 × 15ms ≈ 240ms 的余量，足够覆盖首帧掉帧 / 显示器休眠唤醒这类抖动。
pub const ATTACH_POLL_INTERVAL: Duration = Duration::from_millis(15);

/// 轮询上限。15ms × 240 = 3.6s，够慢机器首帧编译着色器用；超时就放弃（不 panic）。
pub const ATTACH_MAX_TRIES: u32 = 240;

/// 无边框窗口的边缘拉伸热区（物理像素）
pub const RESIZE_BORDER: i32 = 6;

/// 子类化的 id。`SetWindowSubclass` 用 (proc, id) 二元组区分，winit / Slint 自己用的是
/// `erase_background` + id 0，我们另起一个 id，互不覆盖。
const RESIZE_SUBCLASS_ID: usize = 0x53_54_57; // "STW"

/// IME 组字期按键过滤的子类 id，与上面那个分开（同一窗口要装两个过程）。
const IME_SUBCLASS_ID: usize = 0x49_4d_45; // "IME"

/// `VK_PROCESSKEY`：IME 正在组字时 Windows 用它替换真实的虚拟键码。
///
/// `windows` crate 的 `VIRTUAL_KEY` 常量表里没有它，只能自己写。
const VK_PROCESSKEY: usize = 0xE5;

// ---------------------------------------------------------------- HWND 获取

/// 从任意 `slint::Window` 取原生 HWND；窗口还没创建时返回 `None`。
///
/// 这是同步版本，只适合在**事件循环已经跑起来**的回调里调（定时器 / 用户输入 / 窗口事件）。
/// 启动阶段请用 [`attach_when_ready`]。
///
/// 实现细节：`slint::Window::window_handle()` 返回的 `WindowHandle` 本身不会失败（拿不到时
/// 它内部退化成 `HandleByAdapter`），真正的 `HandleError::Unavailable` 由
/// `HasWindowHandle::window_handle()` 吐出，所以 `.ok()?` 要打在内层调用上。
#[cfg(windows)]
pub fn hwnd_of(window: &slint::Window) -> Option<HWND> {
    // 两步分开写：`Window::window_handle()` 返回包装类型，`HasWindowHandle` 才是取真句柄的那步。
    let handle = window.window_handle();
    let raw = <slint::WindowHandle as HasWindowHandle>::window_handle(&handle).ok()?;
    match raw.as_raw() {
        RawWindowHandle::Win32(win32) => {
            let value = win32.hwnd.get();
            if value == 0 || !unsafe { IsWindow(Some(HWND(value as *mut _))).as_bool() } {
                None
            } else {
                Some(HWND(value as *mut _))
            }
        }
        _ => None,
    }
}

/// 等窗口真正有了 HWND 再执行一次 `f`。
///
/// 语义：
/// - 立刻试一次；已经有效就同步执行 `f` 并返回；
/// - 否则用 `slint::Timer::single_shot` 轮询，每 [`ATTACH_POLL_INTERVAL`] 一次，
///   最多 [`ATTACH_MAX_TRIES`] 次；拿到后执行一次并停；
/// - `window` 已销毁（weak 升级失败）或超时就静默放弃。
///
/// `f` 只执行一次。回调在**主线程**（Slint 事件循环线程）里跑，所以可以放心调 `SetWindowSubclass`。
#[cfg(windows)]
pub fn attach_when_ready<W, F>(window: &slint::Weak<W>, f: F)
where
    W: ComponentHandle + 'static,
    F: FnOnce(HWND) + 'static,
{
    // 立刻试一次：事件循环已经在跑（比如在别的回调里建新窗口）时这一步就成功了。
    if let Some(hwnd) = window.upgrade().and_then(|w| hwnd_of(&w.window())) {
        f(hwnd);
        return;
    }

    // `slint::Timer` 不是 Clone，用 Rc 让「闭包」和「停止时机」共享同一个 timer。
    let timer = Rc::new(Timer::default());
    let timer_in_cb = timer.clone();
    let callback: Rc<Cell<Option<F>>> = Rc::new(Cell::new(Some(f)));
    let window_weak = window.clone();
    let tries = Rc::new(Cell::new(0u32));

    timer.start(TimerMode::Repeated, ATTACH_POLL_INTERVAL, move || {
        // 窗口没了：停表，别空转
        let Some(component) = window_weak.upgrade() else {
            timer_in_cb.stop();
            return;
        };
        if let Some(hwnd) = hwnd_of(&component.window()) {
            timer_in_cb.stop();
            if let Some(cb) = callback.take() {
                cb(hwnd);
            }
            return;
        }
        let n = tries.get() + 1;
        tries.set(n);
        if n >= ATTACH_MAX_TRIES {
            timer_in_cb.stop();
            logerr!("[win] 等了 {} 次仍然拿不到 HWND，放弃原生补丁", ATTACH_MAX_TRIES);
        }
    });
    // ⚠️ 必须泄漏这个 Rc：`slint::Timer` 一旦被 drop 就不会再触发，
    // 而这里没有任何地方持有它（闭包只持有 `timer_in_cb` 这个 Rc 副本，
    // 但那条 `Rc<Timer>` 链的根就在本函数栈上）。漏掉这一行会让轮询静默失效，
    // 表现为"`attach_when_ready` 的回调永远不执行"——踩过一次，别删。
    std::mem::forget(timer);
}

/// 一次性「绑定窗口」：拿 HWND → 跳过任务栏 → 装 z 序冻结钩子 + 边缘拉伸 → 最终绑 owner。
///
/// `app.rs` 建完一个便签窗口后调这一个就够了（**不含**标题栏拖动，见
/// [`install_for_note_draggable`]）。`note_id` 只用于日志/诊断，不参与 Win32 逻辑。
#[cfg(windows)]
pub fn install_for_note<W>(window: &slint::Weak<W>, note_id: String)
where
    W: ComponentHandle + 'static,
{
    install_for_note_draggable(window, note_id, |_, _| false)
}

/// 同上，再加「标题栏可拖动」：`drag_predicate(client_x, client_y)` 返回 `true` 的客户区
/// 坐标点会被 `WM_NCHITTEST` 回报成 `HTCAPTION`（＝系统标题栏）。
///
/// 调用方按**物理像素**判断（40 逻辑像素的标题栏 × scale），不要在这里猜 DPI。
#[cfg(windows)]
pub fn install_for_note_draggable<W, F>(window: &slint::Weak<W>, note_id: String, drag_predicate: F)
where
    W: ComponentHandle + 'static,
    F: Fn(i32, i32) -> bool + 'static,
{
    attach_when_ready(window, move |hwnd| {
        apply_note_window_flags(hwnd);
        super::layer::install(hwnd, note_id);
        install_drag_hit_test(hwnd, drag_predicate);
        // 中文输入防双插（winit#4508）。便签和设置面板都有输入框，一律装上。
        install_ime_filter(hwnd);
        // 最后再绑一次 owner：`SetWindowPos(SWP_FRAMECHANGED)` 之类可能重设 owner，收尾确认一次
        super::layer::rebind_owner(hwnd);
    });
}

// ---------------------------------------------------------------- 外观补丁

/// 便签窗口的 exstyle 补丁：`WS_EX_TOOLWINDOW`（不占任务栏 / Alt-Tab），并清掉
/// `WS_EX_APPWINDOW`。
///
/// winit 的 `set_skip_taskbar` 走的是 `ITaskbarList::DeleteTab`，那是「从任务栏移除按钮」，
/// 而 `WS_EX_TOOLWINDOW` 是「这个窗口根本不是应用窗口」——后者才同时挡住 Alt-Tab 和
/// 任务栏按钮的重新出现。
///
/// 两个坑（实测）：
/// 1. winit 的 `to_window_styles()` 默认给 `ON_TASKBAR` 加 `WS_EX_APPWINDOW`（0x40000），
///    会和我们的 `WS_EX_TOOLWINDOW` 并存成 `0x40190`。虽然 Windows 文档说 TOOLWINDOW 优先，
///    但两者并存状态更脆（winit 任何一次 flags 重算都可能让 APPWINDOW 生效），显式清掉更稳。
/// 2. winit 在 `apply_diff` 里会 `SetWindowLongW(GWL_EXSTYLE, 它自己拼的 style_ex)`，
///    所以我们每次都要在它之后补，不能只设一次。
#[cfg(windows)]
pub fn set_skip_taskbar(hwnd: HWND) {
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let want = (ex | (WS_EX_TOOLWINDOW.0 as isize)) & !(WS_EX_APPWINDOW.0 as isize);
    if want != ex {
        unsafe {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, want);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER
                    | SWP_FRAMECHANGED,
            );
        }
    }
}

/// 透明补丁。
///
/// Slint + femtovg 在 Windows 上已经是 `DwmEnableBlurBehindWindow` + swapchain alpha 的路线
/// （见 `i-slint-backend-winit` 的 `subclass_window_for_transparent_erase`），**不需要**
/// `WS_EX_LAYERED`。相反，一旦加上 `WS_EX_LAYERED` 且用 `SetLayeredWindowAttributes(LWA_ALPHA)`
/// 做整体透明度，GL/D3D 的合成会被绕开，圆角会出现黑边或者整窗变成硬 alpha。
///
/// 所以这个函数的默认行为是**只把窗口的背景擦除确认成透明**，不碰 layered；
/// 只有在 [`force_layered_alpha`] 被显式调用时才会加 `WS_EX_LAYERED`。
///
/// 返回值：是否真的动了窗口样式。
#[cfg(windows)]
pub fn set_transparent(hwnd: HWND) -> bool {
    // 透明渲染本身由 Slint 负责；这里只保证「不加 layered」这一契约成立。
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    if ex & (WS_EX_LAYERED.0 as isize) != 0 {
        // 有人（winit 的 ignore_cursor_event 之类）加过，撤掉以免破坏 swapchain 合成
        unsafe {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex & !(WS_EX_LAYERED.0 as isize));
        }
        return true;
    }
    false
}

/// 兜底：整窗统一 alpha（`WS_EX_LAYERED` + `LWA_ALPHA`）。
///
/// **不建议用**在便签上——它和圆角/半透明背景是互斥的（layered 窗口的客户区先被合成为
/// 一张位图，再整体叠 alpha，抗锯齿边缘会发黑）。仅在「GL 透明彻底不工作」的机器上，
/// 作为降级手段整窗打一层 alpha。`alpha` 取值 `0..=255`。
#[cfg(windows)]
#[allow(dead_code)] // 契约 02 §5.2：保留的 Win32 降级原语，默认不装
pub fn force_layered_alpha(hwnd: HWND, alpha: u8) {
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if ex & (WS_EX_LAYERED.0 as isize) == 0 {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | (WS_EX_LAYERED.0 as isize));
        }
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
    }
}

/// 不抢焦点（`WS_EX_NOACTIVATE`）。便签默认**要**抢焦点（否则输入框打不了字），
/// 这个只在做「只读浮层」时才用。
#[cfg(windows)]
#[allow(dead_code)] // 契约 02 §5.2：保留的 Win32 降级原语，默认不装
pub fn set_no_activate(hwnd: HWND, on: bool) {
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    let want = if on {
        ex | (WS_EX_NOACTIVATE.0 as isize)
    } else {
        ex & !(WS_EX_NOACTIVATE.0 as isize)
    };
    if want != ex {
        unsafe {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, want);
        }
    }
}

/// 把桌面窗口设成便签的 owner。`Progman` 通过 `EnumWindows` 按类名找
/// （本机 `FindWindowW("Progman")` 恒返回 0）。
#[cfg(windows)]
#[allow(dead_code)] // 契约 02 §5.2：保留的 Win32 降级原语，默认不装
pub fn set_owner_progman(hwnd: HWND) {
    let Some(progman) = super::layer::find_progman() else {
        logerr!("[win] 找不到 Progman，跳过 owner 绑定");
        return;
    };
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, progman.0 as isize);
    }
}

/// 垫到「壁纸之上、其它窗口之下」。owner 绑定下 `HWND_BOTTOM` 就等价于贴着自己的 owner。
#[cfg(windows)]
#[allow(dead_code)] // 契约 02 §5.2：保留的 Win32 降级原语，默认不装
pub fn sink_to_background(hwnd: HWND) {
    place_quiet(hwnd, HWND_BOTTOM);
}

/// 置顶开关。**取消置顶不沉降**：只把 `WS_EX_TOPMOST` 清掉，窗口留在原地。
///
/// 实现要点（旧工程实测）：
/// - 只有 `HWND_NOTOPMOST` 能清 `WS_EX_TOPMOST`，`HWND_TOP` / `HWND_BOTTOM` 都不能；
/// - 但 `HWND_NOTOPMOST` 在有 owner 组时会把整组拽起来，所以必须带 `SWP_NOOWNERZORDER`；
/// - 幂等：状态已经对得上就什么都不做。
#[cfg(windows)]
#[allow(dead_code)] // 契约 02 §5.2：保留的 Win32 降级原语，默认不装
pub fn set_topmost(hwnd: HWND, on: bool) -> bool {
    if is_topmost(hwnd) == on {
        return on;
    }
    super::layer::place_self(hwnd, if on { HWND_TOPMOST } else { HWND_NOTOPMOST });
    is_topmost(hwnd)
}

/// 当前是否真的在置顶层（读 `WS_EX_TOPMOST`，不信任何内存状态）。
#[cfg(windows)]
#[allow(dead_code)] // 契约 02 §5.2：保留的 Win32 降级原语，默认不装
pub fn is_topmost(hwnd: HWND) -> bool {
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    ex & (WS_EX_TOPMOST.0 as isize) != 0
}

/// 窗口的 exstyle 原始值（诊断用）。
#[cfg(windows)]
#[allow(dead_code)] // 契约 02 §5.2：保留的 Win32 降级原语，默认不装
pub fn ex_style(hwnd: HWND) -> isize {
    unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) }
}

// ---------------------------------------------------------------- z 序底层

/// 改 z 序且**不惊动自己的冻结钩子**、不牵动 owner 组。
///
/// `SELF_ZORDER` 由 `layer` 模块持有，这里通过 `layer::place_self` 走同一条路，
/// 保证「自己发起的改动」永远放行。
#[cfg(windows)]
#[allow(dead_code)] // 契约 02 §5.2：保留的 Win32 降级原语，默认不装
pub(crate) fn place_quiet(hwnd: HWND, after: HWND) {
    super::layer::place_self(hwnd, after);
}

// ---------------------------------------------------------------- 拖动 / 拉伸

/// 标题栏拖动：`SendMessageW(WM_NCLBUTTONDOWN, HTCAPTION)`。
///
/// 相比 winit 的 `drag_window()`：winit 内部走 `PostMessageW` + 一个「dragging」标志位，
/// 快速连点会丢；直接 `SendMessageW` 是同步的，按下即进入系统的移动循环。
///
/// **代价**：`SendMessageW` 会把**当前这次**（Slint 的鼠标事件回调）整个卡住，
/// 直到用户松开鼠标、系统移动循环返回。所以：
/// - 必须在 `TouchArea` 的 `moved`/`pointer-event` 里调（不能等 `released`，那时鼠标早放开了）；
/// - 拖动期间 Slint 不会刷新画面，这是预期的（系统在搬整个窗口，内容不用重绘）；
/// - 不要在定时器里批量调（会一次卡住 N 个窗口的消息循环）。
///
/// 调用前先 `ReleaseCapture()`：不释放的话 Slint 那边的鼠标捕获会和系统的移动循环打架。
#[cfg(windows)]
#[allow(dead_code)] // 契约 02 §5.2：保留的 Win32 降级原语，默认不装
pub fn drag_window(hwnd: HWND) {
    unsafe {
        let _ = ReleaseCapture();
        SendMessageW(
            hwnd,
            WM_NCLBUTTONDOWN,
            Some(WPARAM(HTCAPTION as usize)),
            Some(LPARAM(0)),
        );
    }
}

/// 拖动 / 拉伸热区判定用的客户区坐标（物理像素，左上角原点）。
#[cfg(windows)]
#[allow(dead_code)] // 契约 02 §5.2：保留的 Win32 降级原语，默认不装
pub fn cursor_client_pos(hwnd: HWND) -> Option<(i32, i32)> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }.ok()?;
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    Some((point.x - rect.left, point.y - rect.top))
}

/// 装 `WM_NCHITTEST`：无边框窗口的边缘拉伸 + 标题栏拖动。
///
/// **本机实测（Slint 1.19 / winit 0.30 / Win11 22631）**：无边框窗口上
/// `DefWindowProc` 对 `WM_NCHITTEST` **不会**返回 `HTLEFT` 之类的 resize code——
/// 边缘给的是 `HTNOWHERE`，中心给 `HTCLIENT`。所以边缘热区必须**自己算**，
/// 不能指望 `DefWindowProc` 兜（这就是 `RESIZE_BORDER` 存在的意义）。
///
/// 判定顺序（从外到内）：
/// 1. 客户区四条边 ±[`RESIZE_BORDER`] 物理像素 → 对应 `HT*` resize code（角优先）；
/// 2. 否则若 `drag_predicate(client_x, client_y)` 为真 → `HTCAPTION`（系统标题栏语义，
///    可拖动）；
/// 3. 否则交回 `DefSubclassProc`，让 Slint / winit 拿回输入。
///
/// 与 winit 的冲突：winit 的原过程**不处理** `WM_NCHITTEST`（它只管 `WM_NCCALCSIZE` /
/// 焦点 / 输入），我们用的是 `SetWindowSubclass` 而不是 `SetWindowLongPtrW(GWLP_WNDPROC)`，
/// 消息先到我们的子类过程，`DefSubclassProc` 再往下传——**不会抢掉 winit 的 WndProc**，
/// 也不会覆盖 Slint 自己装的那个透明擦除子类（那是另一个 id）。
#[cfg(windows)]
pub fn install_drag_hit_test<F>(hwnd: HWND, drag_predicate: F)
where
    F: Fn(i32, i32) -> bool + 'static,
{
    let pred: Rc<dyn Fn(i32, i32) -> bool> = Rc::new(drag_predicate);
    // 所有权：`Box<Rc<..>>` 交给窗口过程，`WM_NCDESTROY` 时收回。
    let raw = Box::into_raw(Box::new(pred.clone()));
    drop(pred);

    unsafe extern "system" fn proc_(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        data: usize,
    ) -> LRESULT {
        if msg == WM_NCHITTEST {
            // 注意：`WM_NCHITTEST` 的坐标必须从 **lParam** 取（屏幕坐标），
            // 不能用 `GetCursorPos()`——lParam 才是这次命中的权威位置，
            // 用光标位置会在「鼠标已被捕获 / 消息被重放 / 合成消息」时判错。
            let Some((sx, sy)) = point_from_lparam(lparam) else {
                return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            };
            let Some((x, y)) = screen_to_client(hwnd, sx, sy) else {
                return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            };

            // 边缘拉伸：自己算（DefWindowProc 在无边框窗口上不给我们 resize code）
            if let Some(hit) = resize_hit_at(hwnd, x, y) {
                return LRESULT(hit as isize);
            }
            let pred = unsafe { &*(data as *const Rc<dyn Fn(i32, i32) -> bool>) };
            if pred(x, y) {
                return LRESULT(HTCAPTION as isize);
            }
            return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        }

        if msg == WM_NCDESTROY {
            unsafe {
                let _ = RemoveWindowSubclass(hwnd, Some(proc_), RESIZE_SUBCLASS_ID);
                drop(Box::from_raw(data as *mut Rc<dyn Fn(i32, i32) -> bool>));
            }
            return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        }

        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    let ok = unsafe { SetWindowSubclass(hwnd, Some(proc_), RESIZE_SUBCLASS_ID, raw as usize) };
    if !ok.as_bool() {
        // 装失败要把所有权收回来，否则泄漏
        drop(unsafe { Box::from_raw(raw) });
        logerr!("[win] SetWindowSubclass(拖动/拉伸) 失败");
    }
}

/// 只装边缘拉伸、不装标题栏拖动。
#[cfg(windows)]
#[allow(dead_code)] // 契约 02 §5.2：保留的 Win32 降级原语，默认不装
pub fn install_resize_hit_test(hwnd: HWND) {
    install_drag_hit_test(hwnd, |_, _| false);
}

/// 过滤 IME 组字期间的按键，修 winit#4508（`KeyboardInput` 仍被发射 → 中文双插）。
///
/// # 问题
///
/// IME 组字时（比如敲「nihao」还没选字），Windows 把真实的虚拟键码替换成
/// `VK_PROCESSKEY`（0xE5），表示「这一下已经被输入法吃掉了」。此时系统**还会**
/// 照常发 `WM_KEYDOWN`，只是 vkey 变成 0xE5。
///
/// winit 的处理（`winit-0.30.13/src/platform_impl/windows/keyboard.rs:106`）：
/// 收到 `WM_KEYDOWN` 就把 `VK_PROCESSKEY` 映射成 `NamedKey::Process`
/// （`keyboard_layout.rs:946`），**但仍然发出 `KeyboardInput` 事件**。
/// 而 Slint 的 `to_slint_key`（`winitwindowadapter.rs:1581`）在匹配不到具名键时
/// 回退去读 `event.text`——组字期这个字段可能非空，于是文本被插进 TextInput，
/// 与此同时 `Ime::Commit` 也会插一次 ⇒ **同一个字出现两次**。
///
/// # 修法
///
/// 在窗口过程里把 `WM_KEYDOWN` / `WM_SYSKEYDOWN` 的 `VK_PROCESSKEY` **吃掉**
/// （返回 0、不往下传）。winit 的键盘状态机收不到这条消息，就不会产生
/// `KeyboardInput`；组字本身仍由 `WM_IME_*` 消息驱动，`Ime::Preedit` /
/// `Ime::Commit` 照常到达 Slint，输入法功能一点不受影响。
///
/// 注意**只吞 keydown，不吞 keyup**：`VK_PROCESSKEY` 的 keyup 如果被吞，
/// winit 内部维护的「按下的键」集合会残留，后续真实按键可能被它判成
/// 重复按下。交给 winit 收尾更干净（`keyboard_layout.rs` 对 0xE5 的
/// keyup 也只是映射成 Process，无害）。
#[cfg(windows)]
pub fn install_ime_filter(hwnd: HWND) {
    unsafe extern "system" fn proc_(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        if (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN) && wparam.0 == VK_PROCESSKEY {
            // 已被输入法消费，不交给 winit → 不产生 KeyboardInput → 不会双插
            return LRESULT(0);
        }
        if msg == WM_NCDESTROY {
            unsafe {
                let _ = RemoveWindowSubclass(hwnd, Some(proc_), IME_SUBCLASS_ID);
            }
        }
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    let ok = unsafe { SetWindowSubclass(hwnd, Some(proc_), IME_SUBCLASS_ID, 0) };
    if !ok.as_bool() {
        logerr!("[win] SetWindowSubclass(IME 过滤) 失败，中文输入可能双插");
    }
}

/// 从 `WM_NCHITTEST` 的 `lParam` 里解出**屏幕坐标**。
///
/// 低 16 位是 x、高 16 位是 y，都是**有符号** 16 位数（负坐标要按 i16 解释，
/// 直接 `as u16` 在多显示器左侧的屏幕上会得到 65535 之类）。
#[cfg(windows)]
fn point_from_lparam(lparam: LPARAM) -> Option<(i32, i32)> {
    let raw = lparam.0 as u32;
    let x = raw as u16 as i16 as i32;
    let y = (raw >> 16) as u16 as i16 as i32;
    Some((x, y))
}

/// 屏幕坐标 → 客户区坐标。
#[cfg(windows)]
fn screen_to_client(hwnd: HWND, x: i32, y: i32) -> Option<(i32, i32)> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    Some((x - rect.left, y - rect.top))
}

/// 客户区坐标是否落在边缘拉伸热区里；是就返回对应的 `WM_NCHITTEST` hit code。
///
/// 四个角优先于四条边（先判角再判边），否则左上角会被判成「左边」而丢掉「上边」。
/// 热区不能超过窗口一半，否则小窗口整片都变成拉伸区、点不到内容。
#[cfg(windows)]
fn resize_hit_at(hwnd: HWND, x: i32, y: i32) -> Option<u32> {
    let client = client_rect(hwnd)?;
    let (w, h) = (client.right, client.bottom);
    if w <= 0 || h <= 0 {
        return None;
    }
    let bx = RESIZE_BORDER.min(w / 2);
    let by = RESIZE_BORDER.min(h / 2);

    let left = x < bx;
    let right = x >= w - bx;
    let top = y < by;
    let bottom = y >= h - by;

    Some(match (left, right, top, bottom) {
        (true, _, true, _) => HTTOPLEFT,
        (_, true, true, _) => HTTOPRIGHT,
        (true, _, _, true) => HTBOTTOMLEFT,
        (_, true, _, true) => HTBOTTOMRIGHT,
        (true, _, _, _) => HTLEFT,
        (_, true, _, _) => HTRIGHT,
        (_, _, true, _) => HTTOP,
        (_, _, _, true) => HTBOTTOM,
        _ => return None,
    })
}

// ---------------------------------------------------------------- 几何/状态

/// 窗口矩形（物理像素，含不可见的边框）。
#[cfg(windows)]
pub fn window_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    Some(rect)
}

/// 客户区矩形（物理像素，左上角恒为 0,0）。
#[cfg(windows)]
pub fn client_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe { GetClientRect(hwnd, &mut rect) }.ok()?;
    Some(rect)
}

#[cfg(windows)]
#[allow(dead_code)] // 契约 02 §5.2：保留的 Win32 降级原语，默认不装
pub fn is_visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd).as_bool() }
}

#[cfg(windows)]
#[allow(dead_code)] // 契约 02 §5.2：保留的 Win32 降级原语，默认不装
pub fn is_iconic(hwnd: HWND) -> bool {
    unsafe { IsIconic(hwnd).as_bool() }
}

/// 窗口所在的显示器工作区（物理像素），用于把保存的几何夹回可见范围。
#[cfg(windows)]
pub fn work_area_for_window(hwnd: HWND) -> Option<RECT> {
    let rect = window_rect(hwnd)?;
    let center = POINT {
        x: rect.left + (rect.right - rect.left) / 2,
        y: rect.top + (rect.bottom - rect.top) / 2,
    };
    unsafe {
        let monitor = MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST);
        if monitor.is_invalid() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        Some(info.rcWork)
    }
}

/// 最小/最大尺寸约束交给 Slint（`min-width` / `min-height` 属性），这里不重复实现，
/// 只把「当前是否最小化」暴露出去——最小化时读到的 rect 是 `-32000`，几何持久化要跳过。
#[cfg(windows)]
#[allow(dead_code)] // 契约 02 §5.2：保留的 Win32 降级原语，默认不装
pub fn is_minimized_or_hidden(hwnd: HWND) -> bool {
    !is_visible(hwnd) || is_iconic(hwnd)
}

/// 不激活地显示窗口（从托盘唤回但不想抢焦点时用）。
#[cfg(windows)]
#[allow(dead_code)] // 契约 02 §5.2：保留的 Win32 降级原语，默认不装
pub fn show_no_activate(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

/// 把窗口的 `GWLP_HWNDPARENT` 读回来（诊断用；owner 是 `Progman` 才对）。
#[cfg(windows)]
#[allow(dead_code)] // 契约 02 §5.2：保留的 Win32 降级原语，默认不装
pub fn owner_of(hwnd: HWND) -> HWND {
    unsafe {
        HWND(
            GetWindowLongPtrW(hwnd, GWLP_HWNDPARENT) as *mut core::ffi::c_void
        )
    }
}

/// 设置窗口标题（诊断 `--dump` 里的 `title` 字段来自这里）。
#[cfg(windows)]
#[allow(dead_code)] // 契约 02 §5.2：保留的 Win32 降级原语，默认不装
pub fn set_title(hwnd: HWND, title: &str) {
    let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
    }
}

/// 统一入口：给便签窗口打上全套外观补丁（幂等，可重复调）。
///
/// 顺序很重要：先 `TOOLWINDOW`（改 exstyle），再透明确认（清掉可能被 winit 加回来的
/// `WS_EX_LAYERED`）。owner 绑定与 z 序钩子由 [`super::layer::install`] 负责。
#[cfg(windows)]
pub fn apply_note_window_flags(hwnd: HWND) {
    set_skip_taskbar(hwnd);
    set_transparent(hwnd);
}
