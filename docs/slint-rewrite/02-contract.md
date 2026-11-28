# 契约与事实源（唯一真相）

> 所有子代理开工前读这一页。任何与旧 Tauri 版不一致的地方，一律以本页为准；
> 需要改本页，先报回主代理。

## 0. 环境

- 工程根：`D:\ai\rust-sticky-notes\slint-notes`（新建，与旧 `src-tauri` 并列，互不覆盖）
- Rust：`1.99.1` stable-msvc，`cargo` 就在 PATH 上
- 构建：`cargo build --release`（**不需要** Node / npm，这是本次重构的收益之一）
- 出问题时先看 `cargo check` 的**第一条**错误，别一次改十处

## 1. 数据文件（必须逐字节兼容现有 `store.json`）

路径：`%APPDATA%\com.ruststicky.notes\store.json`（identifier **不得改**，否则老用户数据丢失）

```json
{
  "version": 2,
  "settings": { "autostart": true, "defaultStyle": { "color": "cream", "theme": "light", "fontSize": "md", "opacity": 0.97 } },
  "notes": [
    { "id": "uuid", "title": "便签", "text": "", "todos": [{"id":"uuid","text":"","done":false}],
      "color": "cream", "theme": "light", "fontSize": "md", "opacity": 0.97,
      "pinned": false, "collapsed": false, "splitRatio": 0.0, "visible": true,
      "bounds": { "x": 0, "y": 0, "width": 640, "height": 840 } }
  ]
}
```

- `color ∈ cream|mint|rose|sky|sand|graphite`，`theme ∈ light|dark`，`fontSize ∈ sm|md|lg`，
  `opacity` clamp 到 `0.35–1`，`splitRatio` clamp 到 `0.02–0.98` 且 **`0` 是哨兵值**（=没拖过）
- `bounds` 是**物理像素**；`visible:false` 启动不建窗口
- `collapsed:true` 时 `bounds` 里存的仍是**展开态**宽高
- v1 迁移：无 `notes` 数组 → 按旧格式解析，先备份成 `store.v1.bak.json`（已存在则不覆盖），
  迁完立即按 v2 落盘（幂等）
- 每日备份：每天第一次写盘前复制成 `store.YYYYMMDD.json`（本地日期），保留最近 **7** 份
- 便携模式：exe 同目录存在 `portable.txt` → 数据写 exe 同目录；首次切换时若 AppData 有数据则复制过来
- 落盘：临时文件 + `rename` 原子替换；全部写操作经单一锁

## 2. 几何与交互硬规则（来自旧版踩坑记录）

1. **标题栏高度 = 折叠态窗口高度 = 40 逻辑像素**，唯一常量 `BAR_HEIGHT`，禁止另写字面量。
   几何不允许 `collapsed ? A : B` 分支（配色/文案可以）。
2. 折叠窗口最小高度 40、展开最小 260 逻辑像素（宽 ≥ 240）。折叠/展开不得把 40px 写进 `bounds`。
3. **正文/待办分割线**：`SPLITTER_HEIGHT_PX = 9`、正文下限 `72px`、待办下限 `88px`；
   存**比例**不存像素；`0` = 没拖过（自适应）。拖动用绝对坐标，不累加 delta。
4. 设置面板是**独立窗口**（`settings-<note_id>`），不是浮层；便签折叠成 40px 时也能完整显示。
   折叠态不弹右键菜单。
5. 层级：便签置顶 → 面板也置顶；便签不置顶 → 面板也是普通窗口。不许写死 always_on_top。
6. 右键规则只有一条：命中输入框 → 编辑菜单（剪切/复制/粘贴/全选 + 新建便签）；否则 → 仅新建便签。
   标题栏 / 分割线 / 菜单自身不弹。折叠态不弹。
7. 功能入口去重：折叠=标题栏左箭头，置顶=右上角图钉，设置=右上角齿轮，改名=设置面板顶部输入框，
   删除/隐藏=设置面板，新建=右键菜单与托盘。**开机自启与退出应用只在托盘菜单**。

## 3. 窗口层级契约（不许"优化"掉）

**机制只有两条，且缺一不可：**

1. **owner = Progman**（抗 Win+D）：每个便签窗口 `SetWindowLongPtrW(GWLP_HWNDPARENT, Progman_hwnd)`。
   `FindWindow("Progman")` 在本机返回 0，必须 `EnumWindows` 按类名找。
   新建窗口要 `SetWindowPos(hwnd, HWND_BOTTOM, SWP_NOMOVE|SWP_NOSIZE|SWP_NOACTIVATE)` 垫到
   壁纸之上、其它窗口之下。
2. **`WM_WINDOWPOSCHANGING` 钩子**（防激活连带）：owner 相同 = 同一个 z-order 组，
   系统激活组内任一张就会把整组抬到最前，这是系统行为、不经过我们的代码。
   **唯一有效解法是在系统重排并重绘之前，给 `WINDOWPOS.flags` 加 `SWP_NOZORDER` 原地冻结。**

**已被实测否决的方案（不要重试）：**
- ❌ 事后补垫：抖动只是被缩短，兄弟窗仍会先被画到前面再被压回去。
- ❌ 影子 owner（每条便签各挂一个屏幕外的 `Static` 影子窗，影子再挂 Progman）：
  组只是往下挪一层，实测激活 A 时 B 仍然 `z 27 → 5`，无效。

**`should_freeze` 放行判据**（任意一条成立就放行，否则冻结）：
自己发起的 `place()`（`SELF_ZORDER`）/ 带 `WS_EX_TOPMOST` / 它是前台窗口 /
鼠标正压在它身上 / 刚收到过 `WM_MOUSEACTIVATE` 或 `WM_LBUTTONDOWN`（800ms 宽限）/
刚做过"抬升全部"（托盘）。

**其余硬约束：**
- 所有 `SetWindowPos` 都带 `SWP_NOOWNERZORDER`：改一个窗口的 z 序时不牵动它的 owner 组
- `HWND_TOP` / `HWND_BOTTOM` **不清** `WS_EX_TOPMOST`，只有 `HWND_NOTOPMOST` 会
- 取消置顶**不沉降**：只走 `HWND_NOTOPMOST` 清标志，不做别的 z 序动作
- 置顶切换幂等：`WS_EX_TOPMOST` 状态没变就不动
- winit 的 `set_window_level` 不带 `SWP_NOOWNERZORDER` → 不调它，一律自己 `SetWindowPos`
- explorer 重启后 `Progman` 句柄变化，监听 `TaskbarCreated` 广播重新绑 owner
- 子类化存原 WndProc 到窗口属性（`SetPropW`），销毁时随窗口消失，不用全局表

**6 条不变量**（`--check` 断言）：
1. 每张可见便签都有窗口
2. `pinned=true` 的窗口必有 `WS_EX_TOPMOST`，`pinned=false` 的必须没有
3. 未置顶便签不得压住前台应用（前台是别的进程时；便签自己是前台则跳过）
4. owner 链：`owner_class == "Progman"`（影子模型已废弃，不再接受 `Static→Progman`）
5. 折叠态高度 == 40 逻辑像素对应物理值
6. `visible:false` 的窗口必须不存在或不可见

> `--dump` 里保留 `owner_owner_class` 字段（owner 的 owner 类名），纯诊断用途；
> 影子模型虽已废弃，该字段仍能帮助判断 explorer 重启等异常，不参与任何断言。

## 4. `--dump` JSON 契约（字段名不得改）

```json
{ "timestamp":"ISO8601","pid":1,"dpi_awareness":"per-monitor-v2","store_path":"...","portable":false,
  "units":"physical",
  "foreground": { "hwnd":1,"class":"...","title":"...","is_ours":true,"z":1 },
  "notes": [ { "id":"","title":"","pinned":true,"collapsed":false,"visible":true,
               "bounds":{"x":0,"y":0,"width":640,"height":840} } ],
  "windows": [ { "label":"note-<id>","note_id":"","hwnd":1,"exstyle":"0x40118",
                 "topmost":true,"noactivate":false,"toolwindow":false,
                 "owner_hwnd":1,"owner_class":"Progman","class":"...","title":"","visible":true,
                 "iconic":false,"focused":false,
                 "rect":{"x":0,"y":0,"w":640,"h":840},"client":{"w":640,"h":840},
                 "z":1,"z_total":25 } ],
  "violations": [] }
```

命令行（全部由单实例转发到已运行进程；无实例时先起应用再执行）：
`--dump [--out <path>]`、`--check`、`--set-pin <id|auto> <true|false>`、`--sink-notes`、
`--raise-all`、`--new-note`、`--delete-note <id>`、`--exit-after-dump`。
`--check` 写 `%TEMP%\sticky-check.txt` / `.json`，退出码 0 通过 / 1 有违反。
**已有实例时退出码不可信，一律以结果文件内容为准。**

## 4b. 构建事实（P0 已实测，2026-11-21）

- `rust-version = "1.95"`（slint 1.19.0 自身声明的 MSRV；写 1.77 会触发 clippy 的 incompatible_msrv）
- 特性矩阵：`std, compat-1-2, backend-winit, renderer-femtovg, raw-window-handle-06, unstable-winit-030`
  —— 关掉的默认项是 **software renderer / accessibility / system-tray** 三块
- **`build.rs` 是单入口模式**：只编译 `ui/note.slint`，`include_paths=["ui"]`。
  原因：slint-build 的 `cargo:rustc-env=SLINT_INCLUDE_GENERATED` 是单值，多次 compile 只有最后一次生效。
  所以 `ui/theme.slint` / `ui/settings.slint` 必须被 `note.slint` import 并 `export { X } from "..."` 再导出。
- `panic = "abort"` 已启用（实测与 winit/femtovg 无冲突，省 871 KB）
- 冷编 68.5s / 改 main.rs 增量 27.6s / 全命中 0.27s；release exe **6.79 MB**；零警告
- 骨架冒烟：无边框确认（client == window，640×840 物理 @150% DPI）、常驻 67 MB

## 4d. win 层实测结论（2026-11-21，Win11 22631 / Slint 1.19.0 / winit 0.30.13 / 200% DPI）

**HWND 获取时机（关键，推翻旧假设）**
- `ComponentHandle::new()` 之后、`show()` 前后同一 tick 都是 `None`（`HandleError::Unavailable`）
- **第一个 winit 事件到达时就已有效**（≈`new()` 后 56ms，绝对 ≈186ms）
- **不需要等首帧绘制**，也不需要 `RedrawRequested`
- 源码：`i-slint-backend-winit/winitwindowadapter.rs:691 ensure_window()`、`i-slint-core/api.rs:825`
- `attach_when_ready` 实现：先同步试一次 → `TimerMode::Repeated` 每 15ms 上限 240 次（≈3.6s），实测第 1 次就命中

**透明 / 圆角：不需要额外 Win32 补丁**
- Slint 的 winit 后端**已经**装了透明擦除子类（`WM_ERASEBKGND` 填 transparent-black，`winitwindowadapter.rs:193`）
- winit 自己在 `on_create` 里调了 `DwmEnableBlurBehindWindow` + `DwmExtendFrameIntoClientArea`
- winit **不会**给普通窗口加 `WS_EX_LAYERED`
- 实测 exstyle = `0x190`（`TOOLWINDOW|WINDOWEDGE|ACCEPTFILES`），置顶后 `0x198`
- ⚠️ **`set_skip_taskbar` 必须额外清 `WS_EX_APPWINDOW`(0x40000)**：winit 的 `to_window_styles()`
  默认给 `ON_TASKBAR` 加它，实测并存成 `0x40190`，不清则 taskbar 按钮可能复活

**子类化：与 winit / Slint 不冲突**
- 用 `SetWindowSubclass`（**不是** `SetWindowLongPtrW(GWLP_WNDPROC)`——那会踩掉 Slint 的透明擦除子类）
- Slint 用 id=0，我们用 `0x53545757`，不同 id 互不覆盖，`DefSubclassProc` 链式下传
- `WM_STYLECHANGING` 锁必须保留：子类是消息链不会被抹，但 **exstyle 会被 winit 的 `apply_diff` 抹掉**

**无边框窗口的两个坑**
- `DefWindowProc` 对无边框窗口的边缘**返回 `HTNOWHERE`**，拉伸热区必须自己按 rect 算
- **`WM_NCHITTEST` 坐标必须从 lParam 取**，不能用 `GetCursorPos`（消息被重放/合成时会判错）

**`drag_window()` 会阻塞**：`SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION, 0)` 同步，
阻塞到用户松手。必须在标题栏的**按下**时刻调，不能在 `released` 里调。

**依赖：零新增**
- `raw_window_handle` **不用单独加**：用 `slint::winit_030::winit::raw_window_handle`，
  版本天然与 slint 同步，避免 rwh 版本不匹配导致 `Win32WindowHandle` 类型不同
- `Win32_UI_Input_KeyboardAndMouse`（`ReleaseCapture`）已被 `i-slint-core` 间接启用，不必显式加

**不变量 3 必须加「前台是桌面」例外**：按 Win+D 后前台变成 `Progman`，旧判据会把
「抗 Win+D 正常工作」误报成违约。判据：前台 class ∈ {`Progman`, `WorkerW`} 时整条跳过。

## 4c. 整合（接线）阶段的已知坑

由 `data` 在交付时主动报出，接线时逐条核对：

1. **`store::init()` 必须最先跑**（内部 `OnceLock` + `expect`），且必须在**建任何便签窗口之前**。
   与 `ipc::acquire` 的先后无所谓，但不能晚于建窗。
2. **`cli::Dump` 的字段命名有两套**：`Bounds` 用 `width`/`height`，但 `Rect`/`ClientSize` 用 `w`/`h`。
   从 `win::diag` map 过来时最容易手滑写反。`dump_json_uses_contract_keys` 测试会兜住，别把它删了。
3. **`ipc::Primary` 是 Drop 释放资源的**，必须活到进程结束——不要放进会被提前 drop 的 scope，
   否则命名互斥体和接收窗口提前释放，第二个实例就会起第二套窗口。
4. `--check` 的断言逻辑在 `win/diag.rs` 的 `evaluate()` 里，`cli.rs` 只定义 `CheckItem`/`CheckReport`
   结果类型、不做断言。改不变量判据要去 win 层改。

## 4e. ⚠️ 测量陷阱：200% DPI 下必须 DPI-aware 才能量窗口

**这是本次重构踩得最深的一个坑，差点导致错误的"修复"。**

现象：用 PowerShell / 非 DPI-aware 工具 `GetWindowRect` 量便签窗口，得到 `240×260`，
而程序内部同样的 API 得到 `480×520`。同一个 HWND、同一时刻，两个结果。

根因：**PowerShell 默认 DPI awareness = unaware（0）**，Windows 会对它做**坐标虚拟化**，
把物理坐标 ÷scale 后再给它。所以量 200% DPI 屏幕上的窗口，读数正好是一半。

> 排查一句话：`GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext())`
> 返回 0 就说明当前进程看到的坐标是虚拟化过的。

正确量法（PowerShell）：
```powershell
Add-Type -TypeDefinition 'using System;using System.Runtime.InteropServices;
public class DF { [DllImport("user32.dll")]
public static extern bool SetProcessDpiAwarenessContext(IntPtr c); }'
[DF]::SetProcessDpiAwarenessContext([IntPtr](-4))   # -4 = PER_MONITOR_AWARE_V2
# 之后 GetWindowRect / 截图才是真实物理像素
```

截图同理：DPI-unaware 的 `PrintWindow`/`CopyFromScreen` 会得到被虚拟化的错图
（表现为"右侧图标被裁掉、布局挤在一起"），**而不是程序真的画错了**。

## 5. Slint 1.19 能力结论（spike 实测，2026-11-21）

工程 `D:\ai\rust-sticky-notes\spike-slint`，报告 `FINDINGS.md`，demo `spike-slint.exe`(13.36MB)。

| 能力 | 结论 | 关键依据 |
| --- | --- | --- |
| 中文 IME | ✅ **可行** | winit **0.30.13** 已修 slint#5982 + winit#3893；实测中文上屏/退格/续输完整 |
| 无边框 + 透明 | ✅ **可行** | Slint 在 Windows 上**无条件** `with_transparent(true)`，无需任何 Win32 补丁 |
| 拖动 | ✅ **内置** `WindowMoveArea` | 实测 Δ=(330,220)，**不需要自己写拖动** |
| 边缘拉伸 | ✅ **内置** `resize-border-width` | 实测 Δw=312/Δh=192，**不需要 WM_NCHITTEST 子类化** |
| 抗 Win+D | ✅ **可行** | `Timer::single_shot(300ms)` 后 owner=Progman；对照组未绑定会被最小化（证明测试有效） |
| 托盘 | ✅ **够用** | 勾选/三层子菜单/动态列表/左键回调全部实测通过 |
| Ctrl+滚轮 | ✅ **可行** | `scroll-event` 的 `e.modifiers.control` 可读（来自全局键盘状态） |
| **右键菜单** | ⚠️ **需兜底** | `PopupWindow` 被 clamp 在父窗口内，贴边会被裁 |
| 多窗口内存 | 1 窗 76MB / 8 窗 116MB | 增量 ≈5.6MB/窗；对比 Tauri/WebView2 单窗 ≈170MB |

### 5.1 IME（最高风险已排除）
- winit 对每个输入框调 `ImmSetCandidateWindow` + `ImmSetCompositionWindow`，坐标取 Slint 上报的光标矩形
  （`winitwindowadapter.rs:2385-2411`）→ 候选窗跟随光标
- 实测：`中 → 中文 → 中文测 → 中文测试`，退格正常，续输正常
- **唯一残留风险 winit#4508（仍 open）**：IME 组字期间仍发 `KeyboardInput`，
  若同时收到 `Ime::Preedit` 会把字母重复插入。本机 0.30.13 SendInput 路径未复现。
  → **对策：锁 `winit >= 0.30.13`**（当前 `cargo tree` 已是 0.30.13），并预留"组字中丢弃 KeyboardInput"钩子

### 5.2 拖动/拉伸：用内置，不要写 Win32
**这条推翻了 win 层的 `install_resize_hit_test` / `install_drag_hit_test` 必要性。**
- `Window { no-frame: true; resize-border-width: 8px; }`
- 标题栏用 `WindowMoveArea` 组件包住即可拖动
- `TouchArea` 能天然区分"点标题栏 vs 点输入框"——只覆盖标题栏那 40px，输入框在别的 Rectangle 里，事件不串
- **坑**：布局里写死 `height: 84px` 会让垂直拉伸"看起来没反应"，要用 `min-height`

> win 层已写好的那套 Win32 hit-test 保留作**降级备用**，默认不装。少装一层子类就少一处与 winit 打架的机会。

### 5.3 右键菜单：必须兜底（唯一的"需改方案"项）
- winit 后端 `create_child_window_adapter` 返回 `None`（`i-slint-core/window.rs:249-254`）→ 走 `ChildWindow` 分支
- `place_popup`（`i-slint-core/window/popup.rs:19-42`）把矩形 **clamp 到父窗口内并裁小 size**
- 实测：窗口挪到屏幕右下角后，底部菜单项**被裁掉**；顶层窗口数始终 9，确认是内嵌非独立窗口
- 能跟随鼠标（`x: self.mouse-x` 可用），但**不能超出主窗口边界**
- **决策：自绘 overlay + 手动 clamp 到屏幕**。理由：便签窗口最小只有 240×260，菜单必被裁；
  自绘可完全控制定位与滚动，比 `TrackPopupMenu`(约150行 Win32) 更贴合现有视觉，也不引入原生菜单的字体/主题不一致

### 5.4 托盘：用 Slint 内置，但要开特性
- 实测支持：勾选态、三层子菜单、分隔线、禁用项、动态重建、左键回调
- Slint 内部就是 `Shell_NotifyIconW`，已处理 `TaskbarCreated` 重注册、`NIM_ADD/MODIFY`、`TrackPopupMenu`、`MF_CHECKED`
- **`ksni` 依赖只在 Linux 目标引入，Windows 目标下 0 额外依赖**（已实测 `cargo tree --target x86_64-pc-windows-msvc`）
- **坑**：内置 `clicked` **不导出到 Rust API**，必须在 .slint 里转发一层：
  `callback left-clicked(); clicked => { root.left-clicked(); }`，否则报 `no method named on_clicked`
- 托盘窗口是 message-only（`HWND_MESSAGE` 父），`EnumWindows` 枚举不到；自动化测试用 `FindWindowExW(HWND_MESSAGE, ..)`

### 5.5 多窗口内存实测（WorkingSet）
| 窗口数 | Slint | Private |
| --- | --- | --- |
| 1 | 76.2 MB | 79 MB |
| 4 | 98.1 MB | 138 MB |
| 8 | 115.7 MB | 206 MB |

对比 Tauri/WebView2：主进程 43MB + `msedgewebview2.exe` 127MB ≈ **单窗 170MB**。
即 Slint 8 个窗口仍远低于 Tauri 1 个窗口。增量 ≈5.6MB/窗。

> 若要再压：可换 `renderer-software`（消除每窗 GL 上下文），但透明+圆角抗锯齿质量与 CPU 占用未验证，
> **本轮不做**，留作后续可选项。
