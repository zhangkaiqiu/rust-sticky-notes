//! 便签的桌面层级：抗 Win+D + 图钉 + 「操作 A 不得改变 B」。
//!
//! 这份逻辑是从旧 Tauri 工程的 `src-tauri/src/win_desktop_pin.rs` **整段搬过来的**，
//! 只把入口的参数从 `WebviewWindow` 换成了裸 `HWND`。所有踩坑结论都保留了原始注释，
//! 因为每一条都是实测出来的，不是理论推导。
//!
//! # 抗 Win+D：owner = Progman
//!
//! `SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, progman)` 把桌面窗口设成便签的 owner。
//! owner 窗口永远在它的 owner 之上，所以 Win+D 抬起桌面时便签跟着浮在桌面上，
//! 全程不需要置顶切换（也就没有置顶/取消置顶带来的重绘跳动）。
//!
//! `FindWindowW("Progman")` 在本机恒返回 0，只能 `EnumWindows` 按类名找。
//!
//! # 代价：owner 相同 = 同一个 z-order 组
//!
//! Windows 把 owner 相同的窗口当成一组，**激活组内任意一张会把整组抬到普通层最前**。
//! 实测：A 置顶、B 沉底（z=25）、记事本在前台（z=4），仅激活 A，B 就被搬到 z=4 并画出来。
//! 这个连带由系统发起、不经过我们的代码，事后补垫只能缩短抖动，用户看到的是"闪一下"。
//!
//! # 真正有效的做法：在系统改 z 序的那一刻拦掉
//!
//! 给便签窗口装一个窗口过程钩子，拦 `WM_WINDOWPOSCHANGING`——它在系统真正重排并重绘
//! **之前**到达。当这次改 z 序不是这张便签自己的交互引起时，直接给它加上 `SWP_NOZORDER`：
//! 该窗口的 z 序**原封不动**，既不上升也不下沉，更不会被画到前面。
//!
//! # 其余几条硬约束
//!
//! - 所有 `SetWindowPos` 都带 `SWP_NOOWNERZORDER`：改一个窗口的 z 序时不牵动它的 owner 组。
//! - `HWND_TOP` / `HWND_BOTTOM` 不会清 `WS_EX_TOPMOST`，只有 `HWND_NOTOPMOST` 会，
//!   所以"取消置顶"必须显式走 `HWND_NOTOPMOST`。
//! - winit 的 `set_window_level` 走 `HWND_NOTOPMOST` 且**不带** `SWP_NOOWNERZORDER`，
//!   还带 `SWP_ASYNCWINDOWPOS`（异步，晚到的消息会覆盖事后修正），所以**不调它**
//!   （旧工程的对应物是 tao 的 `set_always_on_top`，坑完全一样）。
//!
//! # explorer 重启
//!
//! explorer.exe 重启后 `Progman` 句柄变化，owner 绑定失效。窗口过程里处理
//! `TaskbarCreated` 广播 → 重新绑 owner。实测杀 explorer 后 owner 从 `132258 → 331112`
//! 自动改绑，置顶位保持 `0x40118`。

use crate::log::logerr;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::w;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, EnumWindows, GetClassNameW, GetCursorPos, GetForegroundWindow, GetPropW,
    GetWindowLongPtrW, GetWindowRect, RegisterWindowMessageW, RemovePropW, SetPropW,
    SetWindowLongPtrW, SetWindowPos, WindowFromPoint, GWLP_HWNDPARENT, GWLP_WNDPROC, GWL_EXSTYLE,
    HWND_BOTTOM,
    HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, SET_WINDOW_POS_FLAGS, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_MOVING,
    WM_NCDESTROY, WM_STYLECHANGING, WM_WINDOWPOSCHANGING, WNDPROC, WS_EX_TOPMOST,
};

/// 同一个窗口上我们可能装多组子类过程（`window::RESIZE_SUBCLASS_ID` 是另一组），
/// 用不同 id 区分后再往 `SetWindowSubclass` 里塞，互不覆盖。
const LAYER_SUBCLASS_ID: usize = 0x4c_41_59_52; // "LAYR"

/// 原窗口过程存在窗口属性里（不走全局表，销毁时随窗口一起消失）。
///
/// 双保险：`SetWindowSubclass` 已经帮我们记住前一个过程了，但旧代码用 `GWLP_WNDPROC`
/// 直接改，这里两种都留：属性有值就优先按属性还原（release 用）。
const OLD_PROC_PROP: windows::core::PCWSTR = w!("sticky_old_wndproc");
/// "最近一次鼠标按下"的时刻（ms），同样挂在窗口属性上
const PRESS_PROP: windows::core::PCWSTR = w!("sticky_last_press");
/// 这个 hwnd 是否已经装过 z 序钩子（幂等标记）
const HOOKED_PROP: windows::core::PCWSTR = w!("sticky_layer_hooked");

/// 自己发起的 z 序改动，不要被钩子拦掉。
///
/// 单线程假设：所有层级调用都在 Slint 事件循环线程（= 建窗口的线程）里跑，
/// 所以一个进程级原子标志就够；用 `Cell` 会更快，但窗口过程是 `extern "system"`，
/// 拿不到线程局部上下文，只好用原子。
static SELF_ZORDER: AtomicBool = AtomicBool::new(false);

/// 「抬升全部」的豁免截止时刻（ms）：一次抬起所有便签，这期间的 z 序改动都该放行
static QUIET_UNTIL_MS: AtomicU64 = AtomicU64::new(0);

/// explorer.exe 重启后广播的 "TaskbarCreated" 消息 id。
///
/// 每个进程的 id 不同，必须运行时 `RegisterWindowMessageW("TaskbarCreated")` 拿。
/// 收到它说明桌面（Progman）已经换了新句柄，必须重新绑 owner，否则抗 Win+D 失效。
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// 鼠标按下之后多久内允许自由改 z 序（覆盖"按下 → 激活 → 系统抬组"这段时序）
const PRESS_GRACE_MS: u64 = 800;

/// 「抬升全部」后的静默期：期间不冻结任何窗口
const RAISE_QUIET_MS: u64 = 1200;

// ---------------------------------------------------------------- 跟随窗口
//
// 设置面板要跟着便签一起移动。用「100ms 定时器轮询位置」是**错的**：
// 拖动标题栏走的是 `SendMessageW(WM_NCLBUTTONDOWN, HTCAPTION)`，它进入 Windows
// 自己的**模态拖动循环**，我们的 winit/Slint 事件循环在里面完全不转，
// `slint::Timer` 一次都不会触发。表现就是拖动全程面板不动、松手瞬间才跳到
// （还算错的）位置——用户实测的"乱跑"。
//
// 正解是在窗口过程里拦 `WM_MOVING`：这条消息由系统在拖动过程中**持续**发给
// 被拖的窗口，而且它的 `lParam` 直接给出本次将要落到的矩形 `RECT`（屏幕坐标）。
// 在这里同步把跟随窗口 `SetWindowPos` 过去，就跟系统这次移动同帧生效，
// 完全不依赖我们的事件循环。

thread_local! {
    /// 主窗口 hwnd → 跟随它的窗口 hwnd。
    ///
    /// 用 thread_local 而不是原子全局表：窗口过程虽然签了 `extern "system"`，
    /// 但这些窗口全由 Slint 在**同一个主线程**创建，消息也只在该线程派发，
    /// 所以 `!Send` 的 `RefCell` 在这里是安全的，也省掉锁。
    static FOLLOWERS: RefCell<HashMap<isize, Vec<isize>>> = RefCell::new(HashMap::new());
}

/// 让 `follower` 在 `leader` 移动时同步平移。幂等（重复注册同一对不叠加）。
///
/// 偏移量取**注册那一刻**两者的位置差，之后平移保持这个差不变——
/// 于是面板挂在便签右侧、左侧、上方都行，不用在这里关心布局规则。
pub fn attach_follower(leader: HWND, follower: HWND) {
    let mut dx = 0i32;
    let mut dy = 0i32;
    unsafe {
        let mut lr = RECT::default();
        let mut fr = RECT::default();
        if GetWindowRect(leader, &mut lr).is_ok() && GetWindowRect(follower, &mut fr).is_ok() {
            dx = fr.left - lr.left;
            dy = fr.top - lr.top;
        }
    }
    FOLLOWERS.with(|m| {
        let mut m = m.borrow_mut();
        let list = m.entry(leader.0 as isize).or_default();
        list.retain(|h| *h != follower.0 as isize);
        list.push(follower.0 as isize);
        // 偏移量跟着列表走：同一 leader 的多个 follower 各存一份
        OFFSETS.with(|o| {
            o.borrow_mut()
                .insert((leader.0 as isize, follower.0 as isize), (dx, dy));
        });
    });
}

/// 解除跟随（面板关闭时调，否则表会一直涨）。
pub fn detach_follower(leader: HWND, follower: HWND) {
    FOLLOWERS.with(|m| {
        let mut m = m.borrow_mut();
        if let Some(list) = m.get_mut(&(leader.0 as isize)) {
            list.retain(|h| *h != follower.0 as isize);
            if list.is_empty() {
                m.remove(&(leader.0 as isize));
            }
        }
    });
    OFFSETS.with(|o| {
        o.borrow_mut()
            .remove(&(leader.0 as isize, follower.0 as isize));
    });
}

thread_local! {
    /// (leader, follower) → 注册时的左上角偏移
    static OFFSETS: RefCell<HashMap<(isize, isize), (i32, i32)>> = RefCell::new(HashMap::new());
}

/// `WM_MOVING`：把这一组跟随窗口按注册时的偏移量一起挪过去。
fn move_followers(leader: HWND, target: &RECT) {
    let followers: Vec<(isize, i32, i32)> = FOLLOWERS.with(|m| {
        let m = m.borrow();
        let Some(list) = m.get(&(leader.0 as isize)) else {
            return Vec::new();
        };
        list.iter()
            .filter_map(|f| {
                OFFSETS.with(|o| o.borrow().get(&(leader.0 as isize, *f)).copied())
                    .map(|(dx, dy)| (*f, dx, dy))
            })
            .collect()
    });
    for (f, dx, dy) in followers {
        unsafe {
            // `SWP_NOACTIVATE`：面板不许抢焦点；`SWP_NOZORDER`：层级由 layer 钩子单独管；
            // `SWP_NOOWNERZORDER`：不牵动 owner 组（与文件头的约定一致）。
            let _ = SetWindowPos(
                HWND(f as *mut core::ffi::c_void),
                None,
                target.left + dx,
                target.top + dy,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
            );
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------- 对外入口

/// 装层级契约：绑 owner + 装 z 序冻结钩子。**只绑 owner，不动 z 序**（新窗口本来就该在最前）。
///
/// 幂等：同一个 hwnd 重复调只装一次子类过程，但 owner 会重新绑（explorer 重启后需要）。
///
/// `note_id` 仅用于日志与诊断关联，不参与任何 Win32 判断。
pub fn install(hwnd: HWND, note_id: String) {
    rebind_owner(hwnd);
    unsafe {
        install_hook(hwnd, note_id);
    }
}

/// 只重绑 owner（`TaskbarCreated` 之后、或窗口样式被外部改动之后调）。
pub fn rebind_owner(hwnd: HWND) {
    let Some(progman) = find_progman() else {
        logerr!("[desktop-bind] 找不到 Progman，跳过桌面绑定");
        return;
    };
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, progman.0 as isize);
    }
}

/// 窗口销毁前调：把窗口过程还回去（子类过程自己会在 `WM_NCDESTROY` 里摘，这里只是礼貌）。
pub fn release(hwnd: HWND) {
    unsafe {
        let _ = RemoveWindowSubclass(hwnd, Some(layer_subclass_proc), LAYER_SUBCLASS_ID);
        let old = GetPropW(hwnd, OLD_PROC_PROP);
        if !old.0.is_null() {
            SetWindowLongPtrW(hwnd, GWLP_WNDPROC, old.0 as isize);
        }
    }
}

/// 用户切换图钉：只改这一张的层级，别的窗口一个字节都不动。返回**实际**生效的置顶状态。
///
/// - 置顶 → `HWND_TOPMOST`，进入置顶层最前；
/// - 取消置顶 → `HWND_NOTOPMOST`（唯一能清 `WS_EX_TOPMOST` 的方式），结果是留在普通层最前
///   而**不沉降**——用户要的是"别再压住别的置顶内容"，不是"消失"。
pub fn set_user_pinned(hwnd: HWND, pinned: bool) -> bool {
    if has_topmost(hwnd) == pinned {
        return pinned; // 幂等：已经对上了就不动
    }
    place_self(hwnd, if pinned { HWND_TOPMOST } else { HWND_NOTOPMOST });
    has_topmost(hwnd)
}

/// 把**所有**便签抬到前台应用之上（托盘左键 / `--raise-all`）；返回抬起的窗口数。
///
/// 用户显式要求的全局动作，本来就要一次抬起全部。倒序贴顶让入参第一张最终落在最前。
pub fn raise_notes(hwnds: &[HWND]) -> usize {
    QUIET_UNTIL_MS.store(now_ms() + RAISE_QUIET_MS, Ordering::Relaxed);

    let mut count = 0;
    for hwnd in hwnds.iter().rev() {
        place_self(*hwnd, if has_topmost(*hwnd) { HWND_TOPMOST } else { HWND_TOP });
        count += 1;
    }
    if let Some(first) = hwnds.first() {
        // 抢焦点的动作交给调用方（Slint 的 `window().request_redraw()` / 外部 `SetForegroundWindow`），
        // 这里只动层级。
        let _ = first;
    }
    count
}

/// 未置顶的便签全部垫底（`--sink-notes`，回归脚本复位用）；返回沉底的数量。
pub fn sink_all_notes(hwnds: &[HWND]) -> usize {
    let mut sunk = 0;
    for hwnd in hwnds {
        if has_topmost(*hwnd) {
            continue;
        }
        place_self(*hwnd, HWND_BOTTOM);
        sunk += 1;
    }
    sunk
}

/// 只读查询：这张窗口此刻是否真的在置顶层。
#[allow(dead_code)] // 给降级路径 / 手工排查留的只读探针
pub fn is_always_on_top(hwnd: HWND) -> bool {
    has_topmost(hwnd)
}

/// 自己发起的一次 z 序改动。**所有**层级改动都必须走这里，
/// 否则会被 `WM_WINDOWPOSCHANGING` 钩子当成外部改动而冻结（那正是「取消置顶无效」的成因）。
pub(crate) fn place_self(hwnd: HWND, after: HWND) {
    let flags: SET_WINDOW_POS_FLAGS =
        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
    SELF_ZORDER.store(true, Ordering::SeqCst);
    unsafe {
        let _ = SetWindowPos(hwnd, Some(after), 0, 0, 0, 0, flags);
    }
    SELF_ZORDER.store(false, Ordering::SeqCst);
}

// ---------------------------------------------------------------- z 序钩子

/// 装子类过程。
///
/// 用 `SetWindowSubclass` 而不是 `SetWindowLongPtrW(GWLP_WNDPROC)`：
/// - Slint 的 winit 后端**自己也装了子类过程**（`erase_background`，id 0）做透明擦除。
///   直接改 `GWLP_WNDPROC` 会把它的过程踩掉，透明就废了。
/// - `SetWindowSubclass` 是链式的，不同 id 互不覆盖，`DefSubclassProc` 会把消息继续往下传。
///
/// 每个 hwnd 的数据块（`Box<NoteHookData>`）在 `WM_NCDESTROY` 里释放。
unsafe fn install_hook(hwnd: HWND, note_id: String) {
    // explorer 重启后要靠这条广播重新绑 owner（只需注册一次，id 全进程一致）
    let _ = TASKBAR_CREATED.compare_exchange(
        0,
        unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
        Ordering::SeqCst,
        Ordering::Relaxed,
    );

    // 幂等：已经装过就只更新 note_id
    let previous = unsafe { GetPropW(hwnd, HOOKED_PROP) };
    if !previous.0.is_null() {
        if let Some(data) = unsafe { NoteHookData::from_raw(previous.0 as *mut NoteHookData) } {
            data.note_id.replace(note_id);
        }
        return;
    }

    let data = Box::into_raw(Box::new(NoteHookData {
        note_id: Cell::new(note_id),
    }));
    let ok = unsafe { SetWindowSubclass(hwnd, Some(layer_subclass_proc), LAYER_SUBCLASS_ID, data as usize) };
    if ok.as_bool() {
        // 顺手记一份「已装」，用来做幂等判断；真正的所有权在 data 指针里
        unsafe {
            let _ = SetPropW(hwnd, HOOKED_PROP, Some(HANDLE(data as *mut _)));
        }
    } else {
        unsafe { drop(Box::from_raw(data)) };
        logerr!("[desktop-bind] SetWindowSubclass 失败，抗 Win+D 的激活隔离将不生效");
    }
}

/// 子类过程的私有数据。
struct NoteHookData {
    note_id: Cell<String>,
}

impl NoteHookData {
    /// 从属性里取回的指针；只在 `WM_NCDESTROY` 和「更新 note_id」时短借用。
    unsafe fn from_raw<'a>(ptr: *mut NoteHookData) -> Option<&'a NoteHookData> {
        unsafe { ptr.as_ref() }
    }
}

/// 窗口过程：唯一职责是在系统要改这张便签的 z 序时判断该不该放行。
unsafe extern "system" fn layer_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    data: usize,
) -> LRESULT {
    // explorer.exe 重启 → 新的 Progman 句柄 → 重新绑 owner，否则抗 Win+D 失效
    let created = TASKBAR_CREATED.load(Ordering::Relaxed);
    if created != 0 && msg == created {
        rebind_owner(hwnd);
    }

    match msg {
        WM_MOUSEACTIVATE | WM_LBUTTONDOWN => {
            // 激活发生在系统抬组之前，先记下"用户刚碰过这张"，后续 z 序改动一律放行
            unsafe {
                let _ = SetPropW(
                    hwnd,
                    PRESS_PROP,
                    Some(HANDLE((now_ms() + PRESS_GRACE_MS) as *mut _)),
                );
            }
        }
        WM_MOVING => {
            // 拖动过程中的跟随（见 `attach_follower` 上的长注释）。
            //
            // `WM_MOVING` 的 lParam 是指向 `RECT` 的指针，内容就是**本次将要落到的**
            // 屏幕矩形（系统已经算好，含吸附等修正）。我们只读它、不改它，
            // 让系统自己完成主窗口的移动。
            let rect = lparam.0 as *const RECT;
            if !rect.is_null() {
                move_followers(hwnd, unsafe { &*rect });
            }
        }
        WM_STYLECHANGING => {
            // 只有我们自己（place_self / set_user_pinned）能翻转 WS_EX_TOPMOST。
            //
            // 起因（旧工程实测）：winit 的 `WindowFlags::apply_diff()` 收尾时无条件执行
            //   `SetWindowLongW(hwnd, GWL_EXSTYLE, style_ex)`
            // ——`style_ex` 是按 **winit 内部记录的 flags** 重新拼出来的。而我们切换置顶时刻意
            // 绕开 winit 直接调 SetWindowPos（winit 的 set_window_level 带 SWP_ASYNCWINDOWPOS
            // 且不带 SWP_NOOWNERZORDER），于是 winit 那边的 ALWAYS_ON_TOP 位永远是创建时的值。
            // 之后任何一次 winit flags 重算（关到托盘再唤回 = set_visible、最小化等）都会拿旧
            // 模型覆盖整条 exstyle，把 WS_EX_TOPMOST 悄悄抹掉，且没有任何路径会把它恢复。
            // 表现就是：数据里 pinned=true，窗口却沉在普通层。
            //
            // 实测日志（修复前）：`[trace-topmost] B old=0x40118 new=0x40110`。
            if wparam.0 as i32 == GWL_EXSTYLE.0 && !SELF_ZORDER.load(Ordering::SeqCst) {
                let ss = lparam.0 as *mut windows::Win32::UI::WindowsAndMessaging::STYLESTRUCT;
                if !ss.is_null() {
                    unsafe {
                        let keep = (*ss).styleOld & (WS_EX_TOPMOST.0 as u32);
                        (*ss).styleNew = ((*ss).styleNew & !(WS_EX_TOPMOST.0 as u32)) | keep;
                    }
                }
            }
        }
        WM_WINDOWPOSCHANGING => {            // 这里是「置顶位不被抹掉」的最后一道、也是唯一完整的一道防线。
            //
            // 实测：抛掉 WM_STYLECHANGING 那条路径之后，还有一条完全不同的路径能清掉
            // WS_EX_TOPMOST —— 外部（shell / explorer / 任何进程）调 SetWindowPos，目标插入位置
            // 是**具体 HWND**而不是 HWND_NOTOPMOST：
            //
            //   [wz] CHANGING top=true after=919580 flags=0x13 self=false
            //   [wz] -> freeze=false            ← 没拦住
            //   [wz] CHANGED top=false          ← 位被清掉
            //
            // 结论：对**置顶窗口**不再逐条判断放行条件，直接定一条铁律——
            //   只要这次 z 序改动不是我们自己发起的、且插入目标不是 HWND_TOPMOST，
            //   就加 SWP_NOZORDER 原地冻结。
            let pos = lparam.0 as *mut windows::Win32::UI::WindowsAndMessaging::WINDOWPOS;
            if !pos.is_null() {
                let pos_ref = unsafe { &*pos };
                let self_initiated = SELF_ZORDER.load(Ordering::SeqCst);
                let after = pos_ref.hwndInsertAfter;

                let protect_pin = !self_initiated && has_topmost(hwnd) && after != HWND_TOPMOST;

                let freeze = if self_initiated {
                    false
                } else if protect_pin {
                    true
                } else {
                    should_freeze(hwnd)
                };

                if freeze {
                    unsafe {
                        (*pos).flags |= SWP_NOZORDER;
                    }
                }
            }
        }
        WM_NCDESTROY => {
            unsafe {
                let _ = RemoveWindowSubclass(hwnd, Some(layer_subclass_proc), LAYER_SUBCLASS_ID);
                // HOOKED_PROP / PRESS_PROP 存的都是小整数或 data 指针，随窗口销毁一起没了
                let _ = RemovePropW(hwnd, HOOKED_PROP);
                let _ = RemovePropW(hwnd, PRESS_PROP);
                if data != 0 {
                    drop(Box::from_raw(data as *mut NoteHookData));
                }
                // 摘了子类之后还要把消息交下去，让 winit 的 WM_NCDESTROY 逻辑照常跑
            }
            return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        }
        _ => {}
    }

    // 旧的 `GWLP_WNDPROC` 路径（release() 装的那种）也兼容：有属性就链回去
    let old = unsafe { GetPropW(hwnd, OLD_PROC_PROP) };
    if !old.0.is_null() {
        let proc: WNDPROC = unsafe { std::mem::transmute(old.0) };
        return unsafe { CallWindowProcW(proc, hwnd, msg, wparam, lparam) };
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

/// 这次 z 序改动是否"与这张便签无关"，该原封不动地拦下来。
///
/// 返回 false（放行）的情形：自己发起的 / 静默期内 / 当前是前台 / 鼠标正压在窗口上 /
/// 刚收到过鼠标按下。
fn should_freeze(hwnd: HWND) -> bool {
    if SELF_ZORDER.load(Ordering::Relaxed) {
        return false; // 我们自己要改
    }
    if now_ms() < QUIET_UNTIL_MS.load(Ordering::Relaxed) {
        return false; // 托盘"显示全部"刚抬过
    }
    if unsafe { GetForegroundWindow() } == hwnd {
        return false; // 它就是前台
    }
    // 用户刚按过它（激活连带紧跟其后）
    let pressed = unsafe { GetPropW(hwnd, PRESS_PROP) };
    if !pressed.0.is_null() && now_ms() < pressed.0 as usize as u64 {
        return false;
    }
    // 鼠标正压在它身上
    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) }.is_ok() {
        if unsafe { WindowFromPoint(point) } == hwnd {
            return false;
        }
    }
    true
}

// ---------------------------------------------------------------- Win32 杂活

fn has_topmost(hwnd: HWND) -> bool {
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    ex & (WS_EX_TOPMOST.0 as isize) != 0
}

pub(crate) fn class_is(hwnd: HWND, expected: &str) -> bool {
    let mut buffer = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buffer) };
    len > 0 && String::from_utf16_lossy(&buffer[..len as usize]) == expected
}

/// 枚举找桌面窗口：`FindWindowW("Progman", None)` 在本机返回 0，只能靠 `EnumWindows`。
pub fn find_progman() -> Option<HWND> {
    struct Scan {
        found: isize,
    }

    unsafe extern "system" fn callback(hwnd: HWND, lparam: LPARAM) -> windows::core::BOOL {
        let scan = &mut *(lparam.0 as *mut Scan);
        if class_is(hwnd, "Progman") {
            scan.found = hwnd.0 as isize;
            return false.into();
        }
        true.into()
    }

    let mut scan = Scan { found: 0 };
    unsafe {
        let _ = EnumWindows(Some(callback), LPARAM(&mut scan as *mut Scan as isize));
    }
    if scan.found == 0 {
        None
    } else {
        Some(HWND(scan.found as *mut core::ffi::c_void))
    }
}

/// 当前是否处于「抬升全部」的静默期（诊断/测试用）。
#[allow(dead_code)] // 给降级路径 / 手工排查留的只读探针
pub fn in_raise_quiet_window() -> bool {
    now_ms() < QUIET_UNTIL_MS.load(Ordering::Relaxed)
}
