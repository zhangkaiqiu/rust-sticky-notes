// 正式版（release）必须是 windows 子系统：否则从资源管理器双击 exe 会先弹一个
// cmd 黑框再把进程塞进去（1.0.0 公告版的实际症状）。debug 保留控制台——
// panic 信息走 stderr，开发期需要看得见。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! slint-notes 入口：**只负责启动顺序**，业务全在下层模块。
//!
//! 启动顺序有硬性依赖（见 `docs/slint-rewrite/02-contract.md` 第 4c 节），改动前先看契约：
//!
//! ```text
//! a. store::init()        ← 必须最先：OnceLock + expect，早于任何 store 调用和建窗
//! b. cli::parse(argv)     ← 纯解析，不碰任何全局状态
//! c. ipc::acquire(argv)   ← Primary 必须活到进程结束（Drop 释放互斥体 + 接收窗口）
//! d. BackendSelector      ← 选 winit，必须在创建第一个 Slint 组件之前
//! e. app::run(...)        ← 建 App / 托盘 / 窗口 → 执行本进程命令 → 跑事件循环
//! ```
//!
//! 转发语义（契约第 4 节末尾）：
//! - **没有实例在跑**：正常启动应用，等所有窗口建完再执行命令（绝不 dump 半成品）；
//! - **已有实例**：命令交给它执行，本进程立刻退出。此时退出码不可信，一律以结果文件为准。

use crate::log::{logerr, logln};

mod app;
mod cli;
mod ipc;
mod log;
mod store;
mod win;

// build.rs 把 ui/*.slint 编成一个产物，这里引入 `NoteWindow` / `SettingsWindow` /
// `TrayIcon` 等 Rust 类型。单入口的原因见 build.rs 顶部注释。
slint::include_modules!();

fn main() {
    // release 下没有控制台，panic 信息默认无处可去（profile 里还是 panic = "abort"）。
    // 装个钩子把它挪进日志，崩溃现场才留得住。
    std::panic::set_hook(Box::new(|info| {
        crate::log::line("error", &format!("panic：{info}"));
    }));

    // ---- a. 数据层最先起。失败就别往下走了：没有 store 建出来的窗口只会是空壳。
    match store::init() {
        Ok(init) => logln!(
            "[main] 数据：{}{}{}",
            init.path.display(),
            if init.portable { "（便携模式）" } else { "" },
            if init.migrated { "（已从 v1 迁移）" } else { "" }
        ),
        Err(err) => {
            logerr!("[main] 数据层初始化失败：{err}");
            std::process::exit(cli::EXIT_WRITE_FAILURE);
        }
    }

    let argv: Vec<String> = std::env::args().collect();

    // ---- b. 命令行解析。只有 `--out` / `--exit-after-dump` 时返回 None，不算命令。
    let invocation = cli::parse(&argv);
    if let Some(invocation) = invocation.as_ref() {
        logln!(
            "[main] 命令行：{}",
            invocation
                .commands
                .iter()
                .map(|command| command.describe())
                .collect::<Vec<_>>()
                .join(" ")
        );
    }

    // ---- c. 单实例。
    //
    // `Primary` 会被 move 进 `App::primary`，与 `Rc<App>` 同寿（活到事件循环结束），
    // 这里**不能**把它放进任何会被提前 drop 的 scope —— 否则互斥体先释放，
    // 第二个实例会起第二套窗口。
    let primary = match ipc::acquire(&argv) {
        ipc::Acquire::Primary(primary) => primary,
        ipc::Acquire::Forwarded { delivered } => {
            if delivered {
                logln!("[main] 已有实例在运行，命令已转发给它");
            } else {
                logerr!("[main] 已有实例在运行，但命令未能送达（接收窗口未就绪），本次参数丢弃");
            }
            // 契约：已有实例时退出码不可信，脚本一律以结果文件为准。
            return;
        }
    };
    logln!("[main] 单实例接收窗口：{}", primary.endpoint());

    // ---- d. 显式选后端：只有 winit（原生 Win32 窗口）+ femtovg 渲染器。
    // 不做 auto 探测，避免在没装 GPU 驱动的机器上静默退到别的渲染路径。
    if let Err(err) = slint::BackendSelector::new()
        .backend_name("winit".into())
        .select()
    {
        logerr!("[main] Slint 后端初始化失败：{err}");
        std::process::exit(cli::EXIT_WRITE_FAILURE);
    }

    // ---- e. 建应用、建窗口、执行命令、跑事件循环。
    match app::run(primary, invocation) {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            logerr!("[main] 启动失败：{err}");
            std::process::exit(cli::EXIT_WRITE_FAILURE);
        }
    }
}
