//! 非 Windows 平台的空实现。
//!
//! 目的：让 `app.rs` 不用到处写 `#[cfg(windows)]`。所有函数签名与 [`super::window`] /
//! [`super::layer`] 的 Windows 版一一对应，行为是「什么都不做」。
//!
//! 注意本模块**始终参与编译**（不受 `cfg(windows)` 门控），这样在 Windows 上跑 `cargo check`
//! 时也能保证它没有语法/类型错误——非 Windows 平台只把它别名成 `window` / `layer`。

#![allow(dead_code)]

/// 占位句柄：非 Windows 上没有 HWND 这个概念。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Hwnd;

// ---------------------------------------------------------------- window 对应

pub fn hwnd_of(_window: &slint::Window) -> Option<Hwnd> {
    None
}

pub fn attach_when_ready<W, F>(_window: &slint::Weak<W>, _f: F)
where
    W: slint::ComponentHandle + 'static,
    F: FnOnce(Hwnd) + 'static,
{
}

pub fn install_for_note<W>(_window: &slint::Weak<W>, _note_id: String)
where
    W: slint::ComponentHandle + 'static,
{
}

pub fn install_for_note_draggable<W, F>(_window: &slint::Weak<W>, _note_id: String, _pred: F)
where
    W: slint::ComponentHandle + 'static,
    F: Fn(i32, i32) -> bool + 'static,
{
}

pub fn set_skip_taskbar(_hwnd: Hwnd) {}

/// 返回是否真的动了窗口样式——非 Windows 上恒为 false。
pub fn set_transparent(_hwnd: Hwnd) -> bool {
    false
}

pub fn force_layered_alpha(_hwnd: Hwnd, _alpha: u8) {}

pub fn set_no_activate(_hwnd: Hwnd, _on: bool) {}

pub fn set_owner_progman(_hwnd: Hwnd) {}

pub fn sink_to_background(_hwnd: Hwnd) {}

pub fn set_topmost(_hwnd: Hwnd, on: bool) -> bool {
    on
}

pub fn is_topmost(_hwnd: Hwnd) -> bool {
    false
}

pub fn ex_style(_hwnd: Hwnd) -> isize {
    0
}

pub fn drag_window(_hwnd: Hwnd) {}

pub fn install_drag_hit_test<F>(_hwnd: Hwnd, _pred: F)
where
    F: Fn(i32, i32) -> bool + 'static,
{
}

pub fn install_resize_hit_test(_hwnd: Hwnd) {}

pub fn cursor_client_pos(_hwnd: Hwnd) -> Option<(i32, i32)> {
    None
}

pub fn is_minimized_or_hidden(_hwnd: Hwnd) -> bool {
    false
}

pub fn show_no_activate(_hwnd: Hwnd) {}

pub fn owner_of(_hwnd: Hwnd) -> Hwnd {
    Hwnd
}

pub fn set_title(_hwnd: Hwnd, _title: &str) {}

pub fn apply_note_window_flags(_hwnd: Hwnd) {}

// ---------------------------------------------------------------- layer 对应

pub fn install(_hwnd: Hwnd, _note_id: String) {}

pub fn rebind_owner(_hwnd: Hwnd) {}

pub fn release(_hwnd: Hwnd) {}

pub fn set_user_pinned(_hwnd: Hwnd, pinned: bool) -> bool {
    pinned
}

pub fn raise_notes(_hwnds: &[Hwnd]) -> usize {
    0
}

pub fn sink_all_notes(_hwnds: &[Hwnd]) -> usize {
    0
}

pub fn is_always_on_top(_hwnd: Hwnd) -> bool {
    false
}

pub fn find_progman() -> Option<Hwnd> {
    None
}

pub fn in_raise_quiet_window() -> bool {
    false
}

pub fn class_is(_hwnd: Hwnd, _expected: &str) -> bool {
    false
}
