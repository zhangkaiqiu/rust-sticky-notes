//! Slint 构建脚本：把 ui/*.slint 编译成 Rust 代码。
//!
//! 目前只编译 `ui/note.slint` 这一个入口（P0 骨架）。
//!
//! ## 以后加 .slint 文件怎么办
//!
//! `slint_build::compile()` 会把生成产物路径写进 `SLINT_INCLUDE_GENERATED` 环境变量，
//! 而 `slint::include_modules!()` 正是读这个变量。也就是说 **整个 crate 只有一个
//! 生成产物文件**，build.rs 里连调多次 compile() 只有最后一次的 `rustc-env` 会生效，
//! 前面的产物不会被 `include_modules!()` 看到。
//!
//! 所以新增 `ui/theme.slint` / `ui/settings.slint` 时按下面任一方式做：
//!
//! * **推荐（build.rs 不用改）**：继续把 `ui/note.slint` 当唯一入口，
//!   在它里面 `import { ... } from "theme.slint";` / `"settings.slint"`，
//!   并把窗口组件重新导出：
//!   `export { Theme, SettingsWindow } from "theme.slint";`
//!   Slint 编译器会把 import 进来的所有 `export component ... inherits Window`
//!   一并生成到同一个 .rs 里，`include_modules!()` 之后即得到 `NoteWindow`、
//!   `SettingsWindow` 两个 Rust 类型。
//!
//! * **备选**：真要每个窗口一个独立顶层入口，就得改成
//!   `slint_build::compile_with_output_path()` 逐个编译到
//!   `$OUT_DIR/<name>.rs`，再自己拼一个包含各 `include!()` 的 umbrella 文件，
//!   最后手动 `println!("cargo:rustc-env=SLINT_INCLUDE_GENERATED=<umbrella>")`。
//!   非必要不要走这条，多一层间接、报错信息也更难读。
//!
//! 无论哪条路，`ui/note.slint` 里的组件名 `NoteWindow` 都别改 —— `src/main.rs` 依赖它。

use std::path::Path;

fn main() {
    // ui 目录整体作为重建触发源：新增/删除/改任何一个 .slint 都会重新编译。
    println!("cargo:rerun-if-changed=ui");
    println!("cargo:rerun-if-changed=build.rs");

    let entry = Path::new("ui/note.slint");
    if !entry.exists() {
        panic!("找不到 ui/note.slint（build.rs 的当前工作目录应为 crate 根目录）");
    }

    // 必须 unwrap：编译失败要让 cargo 直接报错，不能静默用旧产物。
    slint_build::compile_with_config(
        entry,
        slint_build::CompilerConfiguration::new()
            // ui/ 加进 import 搜索路径，后面同事加 theme.slint / settings.slint 时
            // `import ... from "theme.slint"` 能直接找到。
            .with_include_paths(vec![std::path::PathBuf::from("ui")]),
    )
    .unwrap();
}
