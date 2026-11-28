# Slint 重写计划（v1.0 起：仓库根目录即实现）

目标：用 **Slint 1.19** 完全重写，零 WebView、零 JS，追求**极致内存占用与启动速度**，
功能对齐 Tauri 版 0.5.2，保留"抗 Win+D + 图钉不连坐"这套已经踩明白的层级契约。

> **落地结果（2026-11-28）**：重写工程已提升为**仓库根目录**的主实现，
> 旧 Tauri 源码归档在 [`legacy/`](../../legacy/)（不参与构建，可随时对照或回退到
> [v0.5.2](https://github.com/zhangkaiqiu/rust-sticky-notes/releases/tag/v0.5.2)）。
> 本文下方提到 `slint-notes/` 的地方均指**当时的独立目录**，现在对应仓库根。

---

## 1. 为什么能省（技术判断）

| 项 | Tauri 2 + WebView2 | Slint 1.19 |
| --- | --- | --- |
| 渲染 | Edge WebView2 多进程（浏览器子进程随窗口数线性增长） | femtovg/GL 同进程，单 swapchain |
| 每张便签 | 一个 WebView2 实例 ≈ 数十 MB 私有内存 | 一个 Slint Window，≈ 数 MB |
| 启动 | 进程 + 运行时 + JS 引擎 + React 挂载 | 直接建窗口，无解释器 |
| 空载内存 | 每个 note 窗口几十 MB 起 | 单进程十几 MB 级 |

关键点：**多便签 = 多窗口**，省的不是一个窗口，而是每窗口那一份 WebView。张数越多差距越大。

---

## 2. 硬约束（用户已确认）

1. **Slint 1.19**（当前最新），不用 git 版。
2. **不静默降级**：任何 slint 生态限制导致必须删功能或改交互，先报回来，由用户拍板。
3. 中文必读：输入框必须能打中文（IME），必须实测。
4. 验收按用户偏好：只做 `cargo check` / `cargo build --release` + 一次快速冒烟，
   不搞多轮脚本化回归。

## 3. 两条实现路线（已定：A 优先，B 保底）

- **A（首选）纯 Slint 渲染**：便签窗口内容全部用 `.slint` 画，Win32 只做窗口外观
  （无边框 / 透明 / owner=Progman / 子类化）。省内存最彻底。
  - 风险点：无限框 + 透明的拖动 / 拉伸、输入框中文 IME、右键菜单、滚动性能。
- **B（保底）Slint 渲染 + 极薄 Win32 原生控件**：正文/待办编辑区用 `EDIT` / `RICHEDIT` 子窗口
  贴上去，其余用 Slint。**风险最高的是中文输入**，B 路线把输入交给 Windows 自己保证。

A 路线的 IME / 无边框拖动两个致命项，由 spike 子代理先验证，结论写回
[`02-contract.md`](02-contract.md) 的「已确认能力」表。A 走不通就整体切 B，其余工作不受影响。

---

## 4. 模块划分（写盘互不重叠）

```
<仓库根>/
  Cargo.toml
  build.rs                 # slint-build 编译 ui/*.slint
  assets/icon.png          # 图标，编译期嵌入
  ui/
    note.slint             # 便签窗口（标题栏 / 正文 / 待办 / 设置浮层 / 右键菜单）
    settings.slint         # 设置面板窗口
    theme.slint            # 6 套配色 × 深浅两套色板、字号档位
  src/
    main.rs                # 入口：日志、单实例、数据加载、窗口编排
    store.rs               # 数据模型 + 原子落盘 + 每日备份 + v1 迁移 + 便携模式
    cli.rs                 # --dump / --check / --set-pin / --sink-notes / --raise-all
    app.rs                 # 应用编排：note 集合 / 托盘 / 显示隐藏 / 退出
    win/
      mod.rs               # 对外只暴露 safe 封装
      window.rs            # 无边框 / 透明 / owner=Progman / 子类化 / 拖动拉伸
      layer.rs             # 抗 Win+D 层级契约（沿用 old win_desktop_pin.rs）
      tray.rs              # 仅在 SystemTrayIcon 不够用时用 Win32 兜底
      hotkey.rs            # Ctrl+滚轮字号（若 Slint 端拿不到滚轮修饰键）
    diag.rs                # dump / check（窗口枚举 + 不变量）
```

**写盘边界**（子代理之间不得越界）：
`store.rs` 与 `cli.rs` 一个包；`win/*` 一个包；`ui/*` + `app.rs` 一个包。

---

## 5. 阶段

| 阶段 | 内容 | 出口判据 |
| --- | --- | --- |
| P0 骨架 | Cargo 工程、`.slint` 能编译、一个空白无边框透明窗口能起 | `cargo build --release` 通过，窗口出现 |
| P1 spike | 4 个致命能力实测（IME / 无边框拖动拉伸 / 抗 Win+D / 托盘） | 每项给出「可行 / 需兜底 / 不可行」结论 |
| P2 数据层 | store / 备份 / 迁移 / 便携 / 单实例 | `--dump` 能导出，与其他命令行共存 |
| P3 UI | 便签窗口全部交互 + 设置面板 + 右键菜单 | 手点可完成全流程 |
| P4 窗口编排 | 多窗口、托盘、显示/隐藏、折叠、几何持久化 | 菜单/托盘行为对齐旧版 |
| P5 层与诊断 | 层级契约 + dump/check | `--check` 6 条不变量全过 |
| P6 收口 | 内存/启动实测、README、决定是否替换旧工程 | 数据对比表 |
| P7 断言加固 | 折叠态几何断言（按窗口各自 DPI）、`--check` 真实生效 | 折叠态高度违约能被抓到，不误报 |
| P8 视觉复刻 | 逐像素对齐旧版 WebView（em 表 / 色阶 / 行高 / 滚动条 / 菜单） | 与旧版截图逐项比对 |
| P9 缺陷修复 | 待办拉伸、面板跟随、数据块高度、IME 双插、托盘图标 | 全部真机验证通过 |

### P7–P9 已完成项（2026-11-28）

| 项 | 结论 |
| --- | --- |
| 折叠态几何断言 | ✅ 已生效。`--check` 报「1 张折叠态高度符合 40 逻辑像素」，且强行 `SetWindowPos` 拉高会被 `min==max` 约束弹回 |
| 待办列表被拉伸 | ✅ `VerticalLayout` 子项默认 `vertical-stretch: 1`，多余高度按 stretch 分摊。改 `min==max==preferred==row-h` |
| 拖动便签面板乱跑 | ✅ 两个独立 bug：锚点算式不一致 + 拖动期间定时器被模态循环阻塞。改原生 `WM_MOVING` 钩子 |
| 数据文件块底色偏高 | ✅ `line-height-factor` 乘在自然行高（1.344×）而非字号上，实际 1.848× 比旧版高 34%。改 `1.023` |
| IME 组字双插 | ✅ 吞掉 `WM_KEYDOWN VK_PROCESSKEY`，不下传 winit。实测无字符泄漏、普通键正常 |
| 托盘图标缺失 | ✅ `include_bytes!` 编译期嵌入 `assets/tray.png`，不再依赖外部文件 |

## 6. 不做的事

- 不为了"优化"牺牲功能：6 配色 / 3 字号 / 深浅主题 / 透明度 / 折叠 / 待办 / 每日备份 / 便携
  一个都不能少（除非用户同意）。
- 不复刻旧版的 React 组件结构；Slint 里重新设计，读起来要顺。
- 不保留旧版的隐藏诊断参数之外的其他内部实现细节；`--dump` 的 **JSON 字段名**要保住，
  因为回归脚本按字段解析。
