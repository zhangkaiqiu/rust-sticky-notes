//! 单实例锁 + argv 转发。
//!
//! 语义：第二次双击 exe（或脚本第二次带参数调用）时，新进程不再起第二套窗口，
//! 而是把**原始 argv** 通过 `WM_COPYDATA` 塞给已在跑的那个实例，然后自己退出。
//!
//! 为什么转原始 argv 而不是解析后的命令：`--out` 的相对路径必须按"发起命令那个进程"
//! 的 cwd 解析（已运行实例的 cwd 可能是资源管理器目录），所以 payload 里连 cwd 一起带。
//!
//! 通道选择（与 `docs/slint-rewrite/02-contract.md` 的命令行约定配套）：
//!
//! - 锁：命名互斥体 `Local\com.ruststicky.notes.singleinst`，`Local\` 保证每个登录会话一份；
//! - 通道：一个**永远不显示的顶层窗口** + `WM_COPYDATA`。`WM_COPYDATA` 由系统负责跨进程
//!   拷贝缓冲区，对端回调跑在它自己的主线程上，不需要额外握手。
//!
//! 两个实现上的坑（都踩过了，写在代码里免得下一个人重踩）：
//!
//! 1. **不能用 `HWND_MESSAGE`**：message-only 窗口不会被 `FindWindowW` 找到（它不在顶层窗口链上），
//!    第二个进程就没法定位接收方。所以这里建的是 `WS_POPUP | WS_EX_TOOLWINDOW` 且**从不 ShowWindow**
//!    的隐藏顶层窗口：用户看不见、不占任务栏、`FindWindowW` 找得到。
//! 2. **窗口创建有竞态**：第一个进程可能在"拿到互斥体"和"建好窗口"之间被第二个进程撞上，
//!    所以转发侧要对 `FindWindowW` 做短时重试（[`FORWARD_RETRY`]）。
//!
//! 本文件只用 `kernel32` / `user32` 的裸 FFI 声明，不依赖 `windows` crate 的 feature 开关，
//! 以免数据/命令行层被 Cargo 特性牵连（`CreateMutexW` 在 `Win32_System_Threading`、
//! `RegisterClassW` 在 `Win32_Graphics_Gdi`，都不是默认开着的）。

use crate::log::logerr;

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, OnceLock};

/// 命名互斥体
pub const MUTEX_NAME: &str = "Local\\com.ruststicky.notes.singleinst";
/// 接收窗口的类名（也是窗口标题）
pub const WINDOW_CLASS: &str = "com.ruststicky.notes.singleinst.ipc";
/// 转发侧找接收窗口的重试次数 × 间隔，约 2 秒
const FORWARD_RETRY: usize = 100;
const FORWARD_RETRY_MS: u64 = 20;

/// 转发过来的命令
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forwarded {
    /// 发起命令那个进程的 cwd（相对 `--out` 按它解析）
    pub cwd: PathBuf,
    /// 原始 argv，第 0 项是 exe 自己
    pub argv: Vec<String>,
}

/// [`acquire`] 的结果
pub enum Acquire {
    /// 我是第一个实例：持有互斥体与接收窗口
    Primary(Primary),
    /// 已有实例在跑：argv 已（尝试）转发过去，本进程应尽快退出
    Forwarded {
        /// 是否真的送到了（false = 有实例但窗口没找着 / 发送失败）
        delivered: bool,
    },
}

/// 主实例持有的单实例资源（Drop 时释放）
pub struct Primary {
    mutex: Handle,
    hwnd: Hwnd,
    receiver: Receiver<Forwarded>,
}

impl Primary {
    /// 已运行实例收到的转发命令（`try_recv` 轮询即可）
    pub fn receiver(&self) -> &Receiver<Forwarded> {
        &self.receiver
    }

    /// 注册"有新命令到达"的唤醒回调。**在 wndproc 里、主线程上执行**，
    /// 所以只能做极轻的事（比如 `slint::invoke_from_event_loop` 排个队），不要在里面做 UI 操作。
    pub fn set_wake(&self, wake: impl Fn() + Send + Sync + 'static) {
        let _ = WAKE.set(Box::new(wake));
    }

    /// 接收窗口句柄（调试 / 日志用）
    pub fn endpoint(&self) -> isize {
        self.hwnd as isize
    }
}

impl Drop for Primary {
    fn drop(&mut self) {
        unsafe {
            if !self.hwnd.is_null() {
                DestroyWindow(self.hwnd);
            }
            let class = wide(WINDOW_CLASS);
            UnregisterClassW(class.as_ptr(), core::ptr::null_mut());
            if !self.mutex.is_null() {
                CloseHandle(self.mutex);
            }
        }
    }
}

// ---------------------------------------------------------------- 公开入口

/// 抢单实例。抢到就是主实例并开始收转发；没抢到就把 argv 转给已运行实例。
pub fn acquire(argv: &[String]) -> Acquire {
    let payload = Forwarded {
        cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        argv: argv.to_vec(),
    };

    let name = wide(MUTEX_NAME);
    let mutex = unsafe { CreateMutexW(core::ptr::null_mut(), false, name.as_ptr()) };
    if mutex.is_null() {
        let err = unsafe { GetLastError() };
        logerr!("[ipc] 创建单实例互斥体失败（按主实例继续，可能起两份）：错误码 {err}");
        let (_tx, receiver) = channel();
        return Acquire::Primary(Primary {
            mutex: core::ptr::null_mut(),
            hwnd: core::ptr::null_mut(),
            receiver,
        });
    }

    // GetLastError 必须在 CreateMutexW 之后立刻读，中间别插别的 Win32 调用
    let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if already {
        unsafe { CloseHandle(mutex) };
        let delivered = forward(&payload);
        return Acquire::Forwarded { delivered };
    }

    match create_receiver() {
        Ok((hwnd, receiver)) => Acquire::Primary(Primary {
            mutex,
            hwnd,
            receiver,
        }),
        Err(err) => {
            // 建窗口失败不该把应用卡死：降级成"没有转发能力的主实例"
            logerr!("[ipc] 单实例接收窗口创建失败（转发不可用）：{err}");
            let (_tx, receiver) = channel();
            Acquire::Primary(Primary {
                mutex,
                hwnd: core::ptr::null_mut(),
                receiver,
            })
        }
    }
}

/// 只做转发：给"已经知道自己不是主实例"的调用方用
#[allow(dead_code)] // 公共 API：留给后续调用方 / 手工排查
pub fn forward_to_existing(argv: &[String]) -> bool {
    let payload = Forwarded {
        cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        argv: argv.to_vec(),
    };
    forward(&payload)
}

// ---------------------------------------------------------------- payload

fn encode_payload(payload: &Forwarded) -> Option<Vec<u8>> {
    let json = serde_json::json!({
        "cwd": payload.cwd.display().to_string(),
        "argv": payload.argv,
    });
    serde_json::to_vec(&json).ok()
}

fn decode_payload(bytes: &[u8]) -> Option<Forwarded> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let cwd = value.get("cwd")?.as_str()?.to_string();
    let argv = value
        .get("argv")?
        .as_array()?
        .iter()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect::<Vec<String>>();
    Some(Forwarded {
        cwd: PathBuf::from(cwd),
        argv,
    })
}

// ---------------------------------------------------------------- 接收端

static SENDER: Mutex<Option<Sender<Forwarded>>> = Mutex::new(None);
static WAKE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

fn create_receiver() -> Result<(Hwnd, Receiver<Forwarded>), String> {
    let (tx, rx) = channel();
    *SENDER.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(tx);

    // 类名要活到窗口销毁：泄漏一份 UTF-16，代价是几十字节，换来不用管生命周期
    let class_name: &'static [u16] = Box::leak(wide(WINDOW_CLASS).into_boxed_slice());
    let class_name = class_name.as_ptr();

    let wndclass = WndClassW {
        style: 0,
        lpfn_wnd_proc: Some(wnd_proc),
        cls_extra: 0,
        wnd_extra: 0,
        instance: unsafe { GetModuleHandleW(core::ptr::null()) },
        icon: core::ptr::null_mut(),
        cursor: core::ptr::null_mut(),
        background: core::ptr::null_mut(),
        menu_name: core::ptr::null(),
        class_name,
    };

    let atom = unsafe { RegisterClassW(&wndclass) };
    if atom == 0 {
        let err = unsafe { GetLastError() };
        if err != ERROR_CLASS_ALREADY_EXISTS {
            return Err(format!("RegisterClassW 失败：错误码 {err}"));
        }
    }

    let title = wide("rust-sticky-notes");
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class_name,
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            core::ptr::null_mut(),
        )
    };
    if hwnd.is_null() {
        return Err(format!(
            "CreateWindowExW 失败：错误码 {}",
            unsafe { GetLastError() }
        ));
    }
    // 注意：故意不调用 ShowWindow —— 窗口只是消息接收点，不可见也不占任务栏
    Ok((hwnd, rx))
}

unsafe extern "system" fn wnd_proc(
    hwnd: Hwnd,
    msg: u32,
    wparam: usize,
    lparam: isize,
) -> Lresult {
    if msg == WM_COPYDATA && lparam != 0 {
        let data = &*(lparam as *const CopyDataStruct);
        if !data.lp_data.is_null() && data.cb_data > 0 {
            let bytes =
                std::slice::from_raw_parts(data.lp_data as *const u8, data.cb_data as usize);
            if let Some(payload) = decode_payload(bytes) {
                {
                    let guard = SENDER.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    if let Some(sender) = guard.as_ref() {
                        let _ = sender.send(payload);
                    }
                }
                if let Some(wake) = WAKE.get() {
                    wake();
                }
            }
        }
        return 1; // TRUE：已处理
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

// ---------------------------------------------------------------- 发送端

fn forward(payload: &Forwarded) -> bool {
    let Some(bytes) = encode_payload(payload) else {
        logerr!("[ipc] 转发命令序列化失败");
        return false;
    };
    let class = wide(WINDOW_CLASS);

    for attempt in 0..FORWARD_RETRY {
        let hwnd = unsafe { FindWindowW(class.as_ptr(), core::ptr::null()) };
        if !hwnd.is_null() {
            let data = CopyDataStruct {
                dw_data: 0,
                cb_data: bytes.len() as u32,
                lp_data: bytes.as_ptr() as *const core::ffi::c_void,
            };
            unsafe {
                SendMessageW(
                    hwnd,
                    WM_COPYDATA,
                    0,
                    &data as *const CopyDataStruct as isize,
                );
            }
            return true;
        }
        if attempt + 1 == FORWARD_RETRY {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(FORWARD_RETRY_MS));
    }

    logerr!("[ipc] 已有实例在运行，但找不到它的命令接收窗口，本次参数丢弃");
    false
}

// ---------------------------------------------------------------- 裸 FFI

type Hwnd = *mut core::ffi::c_void;
type Handle = *mut core::ffi::c_void;
type Hinstance = *mut core::ffi::c_void;
type Wparam = usize;
type Lparam = isize;
type Lresult = isize;

const ERROR_ALREADY_EXISTS: u32 = 183;
const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;
const WM_COPYDATA: u32 = 74;
const WS_POPUP: u32 = 0x8000_0000;
const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;

/// `WNDCLASSW`（只用自己声明的版本，免得依赖 `Win32_Graphics_Gdi` feature）
#[repr(C)]
struct WndClassW {
    style: u32,
    lpfn_wnd_proc: Option<
        unsafe extern "system" fn(Hwnd, u32, Wparam, Lparam) -> Lresult,
    >,
    cls_extra: i32,
    wnd_extra: i32,
    instance: Hinstance,
    icon: *mut core::ffi::c_void,
    cursor: *mut core::ffi::c_void,
    background: *mut core::ffi::c_void,
    menu_name: *const u16,
    class_name: *const u16,
}

/// `COPYDATASTRUCT`
#[repr(C)]
struct CopyDataStruct {
    dw_data: usize,
    cb_data: u32,
    lp_data: *const core::ffi::c_void,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateMutexW(
        attributes: *mut core::ffi::c_void,
        initial_owner: bool,
        name: *const u16,
    ) -> Handle;
    fn CloseHandle(handle: Handle) -> i32;
    fn GetLastError() -> u32;
    fn GetModuleHandleW(name: *const u16) -> Hinstance;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClassW(class: *const WndClassW) -> u16;
    fn UnregisterClassW(class_name: *const u16, instance: Hinstance) -> i32;
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: Hwnd,
        menu: Hwnd,
        instance: Hinstance,
        param: *mut core::ffi::c_void,
    ) -> Hwnd;
    fn DestroyWindow(hwnd: Hwnd) -> i32;
    fn DefWindowProcW(hwnd: Hwnd, msg: u32, wparam: Wparam, lparam: Lparam) -> Lresult;
    fn FindWindowW(class_name: *const u16, window_name: *const u16) -> Hwnd;
    fn SendMessageW(hwnd: Hwnd, msg: u32, wparam: Wparam, lparam: Lparam) -> Lresult;
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_roundtrip_keeps_cwd_and_argv() {
        let payload = Forwarded {
            cwd: PathBuf::from(r"D:\work dir"),
            argv: vec![
                r"D:\app\slint-notes.exe".to_string(),
                "--dump".to_string(),
                "--out".to_string(),
                "rel/dump.json".to_string(),
            ],
        };
        let bytes = encode_payload(&payload).unwrap();
        let decoded = decode_payload(&bytes).unwrap();
        assert_eq!(decoded, payload, "cwd 与 argv 必须原样往返");
    }

    #[test]
    fn payload_survives_broken_input() {
        assert!(decode_payload(b"not json").is_none());
        assert!(decode_payload(b"{}").is_none());
        assert!(decode_payload(br#"{"cwd":"x","argv":"nope"}"#).is_none());
        // argv 里的非字符串项直接跳过，不 panic
        let decoded = decode_payload(br#"{"cwd":"x","argv":["a",1,"b"]}"#).unwrap();
        assert_eq!(decoded.argv, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn wide_strings_are_nul_terminated() {
        let encoded = wide("ab");
        assert_eq!(encoded, vec![b'a' as u16, b'b' as u16, 0]);
        assert_eq!(wide(MUTEX_NAME).last(), Some(&0));
    }
}
