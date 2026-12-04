# rust-sticky-notes

Windows 桌面便签。**纯 Rust + Slint，零 WebView。**

抗 Win+D、图钉、折叠、待办、6 套配色 × 深浅主题、透明度、托盘、单实例转发、每日备份。

## 对比上一代（Tauri 2 + WebView2）

| | 0.5.x Tauri | 1.0 Slint |
| --- | --- | --- |
| 单窗内存 | ~170 MB | **77 MB** |
| 8 窗内存 | ~1360 MB | **116 MB** |
| 启动到首帧 | — | **31 ms** |
| exe | 需 WebView2 运行时 | **8.4 MB 单文件** |
| 构建 | npm + cargo | **仅 cargo** |

## 构建

只要 Rust stable（MSRV 1.95）。

```powershell
cargo build --release
# 产物：target\release\rust-sticky-notes.exe
```

不需要 npm / node / pnpm。图标已 `include_bytes!` 嵌进 exe，无需外部文件。

## 从 0.5.x 升级

**数据完全兼容，无需迁移。** 读的是同一个
`%APPDATA%\com.ruststicky.notes\store.json`（v2 格式，identifier 未改），
可随时回退到 [v0.5.2](https://github.com/zhangkaiqiu/rust-sticky-notes/releases/tag/v0.5.2)。

⚠️ **不要同时运行两版**：各自有内存态缓存，会互相覆盖对方落盘。

旧版源码保留在 [`legacy/`](legacy/)，仅作存档与对照，不参与构建。

## 命令行

全部由单实例转发给已运行进程。

| 参数 | 作用 |
| --- | --- |
| `--dump [--out <路径>]` | 导出数据 + 窗口现场 JSON |
| `--check` | 断言 6 条层级不变量，退出码 0 通过 / 1 违反 |
| `--set-pin <id\|auto> <true\|false>` | 切置顶 |
| `--sink-notes` | 全部垫底到桌面之上 |
| `--raise-all` | 全部抬到前台应用之上 |
| `--new-note` / `--delete-note <id>` | 新建 / 删除 |
| `--exit-after-dump` | 执行完退出 |

⚠️ 已有实例时退出码不可信，脚本一律以结果文件内容为准。

## 诊断日志

release exe 是 **windows 子系统**（双击不弹 cmd 黑框），所以进程没有控制台，
诊断信息不再走 stdout，统一追加到 `%APPDATA%\com.ruststicky.notes\app.log`
（与 `store.json` 同目录，超过 512 KB 轮转成 `app.log.1`，只留一份）。
便携模式下日志仍写 AppData。

命令行参数（`--dump` / `--check` …）的执行结果**始终以结果文件为准**，
从 cmd 手工执行时才会顺带回显一行提示。

## 已知限制

- **Win+M 会最小化全部窗口**：owner=Progman 只能抗 Win+D，管不到系统级最小化。恢复需点任务栏或托盘。
- **设置面板透明度与便签一致**（1.0 起）：拉到很低的透明度时面板控件也会变淡。0.5.x 曾有 90% 下限，现已按用户要求去除。

## 结构

```
.
├── Cargo.toml
├── build.rs            # slint-build 单入口：只编译 ui/note.slint
├── assets/icon.png     # 应用 / 托盘图标（编译期嵌入）
├── ui/
│   ├── note.slint      # 便签窗口 + 右键菜单 + 全部组件
│   ├── settings.slint  # 设置面板
│   ├── theme.slint     # 12 套色板 + 几何常量
│   └── tray.slint      # 托盘菜单
├── src/
│   ├── main.rs         # 启动顺序：store → cli → ipc → backend → app
│   ├── log.rs          # 诊断日志（GUI 子系统没有控制台，不再用 println!）
│   ├── store.rs        # 数据层（原子落盘 / 每日备份 / v1 迁移）
│   ├── cli.rs          # 参数解析 + dump JSON + check 报告
│   ├── ipc.rs          # 单实例互斥体 + WM_COPYDATA 转发
│   ├── app.rs          # 编排：窗口 / 托盘 / 几何持久化 / 面板跟随
│   └── win/            # 原生层：无边框、owner=Progman、z 序冻结、IME 过滤、诊断
├── docs/               # 设计文档与契约
├── scripts/            # 校验与测量脚本
└── legacy/             # 0.5.x Tauri 源码存档（不参与构建）
```

## 文档

- [数据与存储](docs/data-and-storage.md)
- [窗口层级](docs/window-layering.md)
- [诊断与断言](docs/diagnostics.md)
- [UI 约定](docs/ui-conventions.md)
- [Slint 重写规划](docs/slint-rewrite/01-plan.md) / [技术契约](docs/slint-rewrite/02-contract.md) / [缺陷修复记录](docs/slint-rewrite/04-bugfix-2026-11-28.md)

## License

MIT，见 [LICENSE](LICENSE)。
