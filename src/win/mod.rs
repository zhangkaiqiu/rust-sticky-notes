//! Windows 原生窗口层。
//!
//! 对外**只**暴露这一层：`app.rs` 里不该出现任何 `windows` crate 的类型。所有 `unsafe`
//! Win32 调用都关在子模块里；`window` / `layer` 在非 Windows 上整体编成空实现，
//! `diag` 的**类型与不变量判定是纯 Rust**（任何平台都能编译），只有 Win32 采集部分门控。
//!
//! # 模块职责
//!
//! | 模块 | 干什么 |
//! | --- | --- |
//! | [`window`] | 从 `slint::Window` 拿 HWND、跳过任务栏、透明、拖动、边缘拉伸、几何查询 |
//! | [`layer`] | 抗 Win+D（owner=Progman）、置顶切换、`WM_WINDOWPOSCHANGING` 冻结钩子 |
//! | [`diag`] | 只读采集：窗口现场 + 6 条层级不变量（`--dump` / `--check` 的数据源） |
//!
//! # 典型用法
//!
//! ```ignore
//! // 建完一个便签窗口（component.show() 之后）：
//! win::install_for_note_draggable(&component.as_weak(), note_id.clone(), |x, y| y < bar_px);
//!
//! // 切换图钉（幂等，返回真实状态）：
//! if let Some(h) = win::hwnd_of(&component.window()) {
//!     let actual = win::set_topmost(h, pinned);
//! }
//!
//! // --dump：
//! let mut snap = win::diag::Snapshot::empty();
//! snap.timestamp = win::diag::timestamp();
//! snap.dpi_awareness = win::diag::dpi_awareness();
//! snap.fill_windows(&collected);      // collected: Vec<(label, note_id, hwnd as isize)>
//! win::diag::run_checks(&mut snap);
//! ```
//!
//! # 非 Windows
//!
//! `window` / `layer` 指向 [`stub`]，函数名与签名一一对应，行为是空操作。

#[cfg(windows)]
pub mod layer;
#[cfg(windows)]
pub mod window;

/// 配置无关的窗口数据采集与层级不变量（类型 + 判定是纯 Rust）。
pub mod diag;

/// 非 Windows 空实现。始终编译（Windows 上也能 `cargo check` 到它），
/// 只是仅在非 Windows 平台被别名成 `window` / `layer`。
pub mod stub;

#[cfg(not(windows))]
pub use stub as window;
#[cfg(not(windows))]
pub use stub as layer;

// ---------------------------------------------------------------- 便捷再导出
//
// 只导出 `app.rs` 实际用到的入口。其余函数（`set_topmost` / `drag_window` /
// `install_resize_hit_test` 等）仍可按 `win::window::xxx` 全路径调用，不在这里再导一份：
// 没人用的 re-export 只会变成 `unused_imports` 告警。

/// 从 Slint 窗口取原生句柄（窗口还没创建时返回 `None`）。
pub use window::hwnd_of;

/// 等窗口有 HWND 之后执行一次回调（启动阶段用这个）。
pub use window::attach_when_ready;

/// 给便签窗口装全套原生补丁（跳过任务栏 + owner=Progman + z 序冻结 + 边缘拉伸）。
pub use window::install_for_note;

/// 让设置面板在便签被**拖动时**同步平移（原生 `WM_MOVING` 钩子，不依赖事件循环）。
pub use layer::{attach_follower, detach_follower};

