# 架构与构建

## 技术栈

| 层 | 选型 |
| --- | --- |
| UI | **Slint 1.19**（femtovg 渲染器 + winit 后端） |
| 语言 | Rust（MSRV 1.95） |
| 持久化 | 单个 JSON 文件，`serde` + `serde_json`（不用数据库） |
| 自启 | 直接写 HKCU `Run` 键（不再依赖 plugin） |
| 托盘 | Slint 内置 `SystemTrayIcon` |
| Win32 交互 | `windows` 0.62（无边框、owner=Progman、z 序钩子、IME 过滤） |

**没有任何 WebView / JS / Node 构建链。** 这是 1.0 相比 0.5.x 的核心变化。

## 目录结构

```
rust-sticky-notes/
├── Cargo.toml
├── build.rs                    # slint-build 单入口：只编译 ui/note.slint
├── assets/icon.png             # 应用 / 托盘图标（编译期 include_bytes! 嵌入）
├── LICENSE                     # MIT
├── docs/                       # 设计文档与契约
├── scripts/                    # 校验与测量脚本
├── ui/                         # Slint 界面（声明式）
│   ├── note.slint              # 便签窗口：标题栏 / 正文 / 待办 / 右键菜单 / 分割线
│   ├── settings.slint          # 设置面板（独立窗口）
│   ├── theme.slint             # 12 套色板 + 几何常量（唯一事实源）
│   └── tray.slint              # 托盘菜单
├── src/
│   ├── main.rs                 # 启动顺序：store → cli → ipc → backend → app
│   ├── store.rs                # store.json v2 读写（v1 迁移 + 原子替换 + 每日备份）
│   ├── cli.rs                  # --dump / --check / --set-pin 等参数解析
│   ├── ipc.rs                  # 单实例命名互斥体 + WM_COPYDATA 命令转发
│   ├── app.rs                  # 编排：窗口 / 托盘 / 几何持久化 / 面板跟随
│   └── win/                    # Windows 原生层
│       ├── mod.rs              # 对外只暴露这一层，app.rs 不出现 windows crate 类型
│       ├── window.rs           # HWND、无边框、边缘拉伸、标题栏拖动、IME 过滤
│       ├── layer.rs            # owner=Progman、置顶、z 序冻结钩子、面板跟随
│       ├── diag.rs             # 只读采集 + 6 条层级不变量（--dump / --check）
│       └── stub.rs             # 非 Windows 空实现
└── legacy/                     # 0.5.x Tauri 源码存档，**不参与构建**
```

## 关键设计

### `build.rs` 单入口

`slint_build::compile()` 一次只能产出一个生成文件，`slint::include_modules!()`
读的是 `SLINT_INCLUDE_GENERATED` 环境变量。所以**只有 `ui/note.slint` 是编译入口**，
`theme.slint` / `settings.slint` / `tray.slint` 靠 `import` + `export { X } from "..."`
被带进来。新增窗口组件时不要另开入口。

### `ui/` 是视觉的唯一事实源

所有字面量（字号、间距、色值、圆角）只许出现在 `ui/theme.slint`。其它文件一律引用，
避免出现「标题栏 40px、按钮组自己写 36px」这类两个源打架。

- `1em = 便签字号`（14 / 16 / 18px），所有尺寸都是 em 派生
- 12 套色板逐字节搬自 0.5.x 的 `src/theme.ts`，一个通道都不许自己调

### `src/win/` 是平台差异的唯一收口

`app.rs` 里不出现任何 `windows` crate 类型。所有 `unsafe` Win32 调用关在 `win/` 里，
非 Windows 编译成空实现。

## 构建

只要 Rust stable。**不需要 npm / node / pnpm。**

```powershell
cargo build --release
# 产物：target\release\rust-sticky-notes.exe（约 8.4 MB 单文件）
```

图标已 `include_bytes!` 嵌进 exe，无需外部文件。

### 体积优化

`Cargo.toml` 的 release profile 已开：

```toml
codegen-units = 1
lto = true
opt-level = "s"
strip = true
panic = "abort"
```

实测 `panic = "abort"` 让体积从 7,986,176 降到 7,114,752 字节（-871 KB），
与 winit / femtovg 无冲突。

## 运行期依赖

无。exe 可直接拷到任何 Win10 1809+ / Win11 运行。

## 相关文档

- [数据与存储](data-and-storage.md)
- [窗口层级](window-layering.md)
- [诊断与断言](diagnostics.md)
- [UI 约定](ui-conventions.md)
- [Slint 重写规划](slint-rewrite/01-plan.md) / [技术契约](slint-rewrite/02-contract.md)
