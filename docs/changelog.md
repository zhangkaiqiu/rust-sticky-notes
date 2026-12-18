# 版本变更与验证记录

每个版本的验证都是**脚本自证**，不是"看了一眼截图觉得对"。完整的层级机制说明见
[window-layering.md](window-layering.md)，回归脚本用法见 [diagnostics.md](diagnostics.md)。

## 0.1.x 基线（本机实测，2026-11-09）

环境：rustc 1.99.1 / cargo 1.99.1、tauri 2.12.5、tauri-plugin-autostart 2.7.0、
Node 24.21.0、WebView2 157、3840×2160 @200% DPI。

- `npm run build`（`tsc --noEmit && vite build`）通过
- `cargo check` 通过且无 warning
- 端到端（WebView2 CDP 驱动真实页面）：输入文本 + 加两条待办 + 勾选 + 点图钉，
  `store.json` 里文本、TODO（含 `done`）、`alwaysOnTop: true` 全部正确落盘
- 图钉生效在系统层：窗口扩展样式出现 `WS_EX_TOPMOST`
- 用 `SetWindowPos` 挪到 300,200 / 900×700，debounce 后写入 `store.json`；
  重启进程后窗口**原样恢复到 300,200 / 900×700 且仍为置顶**
- `skipTaskbar` 由 tao 调 `ITaskbarList::DeleteTab` 实现（窗口样式仍是 `WS_EX_APPWINDOW`，
  这是正常的）；本机任务栏是自动隐藏，无法用截图佐证，只能从实现层面确认

## 0.2.0 多便签 / 外观 / 标题（release exe + WebView2 CDP 实测）

- v1 单便签 `store.json` 启动后迁移为 v2：文本、TODO、窗口几何（2105,718 / 640×840）、
  `alwaysOnTop`、`autostart` 全部保留；`store.v1.bak.json` 与原文件逐字节一致，重复重启不再迁移
- 两个便签窗口各自编辑正文互不影响（A 窗口写 A，B 窗口写 B），`notes[]` 中仅对应项变化
- 只改 A 的配色 / 主题 / 字号 / 透明度：A 的 DOM 计算样式变为 18px、`rgba(51,35,42,0.6)`、
  浅色文字，B 仍是 16px、`rgba(255,248,214,0.97)`、深色文字
- 图钉置顶态：`aria-pressed=true`、transform 为 45° 旋转矩阵、颜色加深、无背景块
- 重启后两张便签的内容 / 样式 / 置顶 / 位置全部还原，备份文件哈希不变
- `SetWindowPos` 把其中一张挪到 300,200 / 900×700，400ms 防抖后只更新该便签的 `bounds`
- 标题：点标题原地变输入框并全选，回车提交；空标题保存后回落「便签」；`Esc` 取消不写盘；
  `maxLength=60`，长标题单行省略且 `title` 属性保留全文；
  `document.title` + `set_title` 同步后，Alt+Tab / 任务管理器显示的是便签名
- 真实鼠标：点标题后 DOM 焦点落在标题输入框（进入编辑态、窗口不位移）；在标题右侧空白处拖动，
  窗口从 2105,718 移到 2205,818，400ms 后该便签的 `bounds` 同步更新
- 删除：设置面板「删除此便签」有二次确认，确认后窗口销毁、`notes[]` 对应项移除；
  删掉最后一张后进程自动退出，退出前 `notes: []` 已落盘
- Win+D（两张都未置顶，最大化记事本盖住便签）：覆盖时中心像素 `#272727` →
  第一次 Win+D 后 `#F9F4D4` / `#2B232D`（浮在桌面，桌面 `Program Manager` 在前台）→
  第二次 Win+D 后恢复 `#272727`（记事本重新盖住，`IsIconic=false`，没有被最小化）
- 便携模式：在 `target/release` 放 `portable.txt`、故意从 `%TEMP%` 作为工作目录启动，
  `store.json` 仍生成在 exe 同目录（内容从 AppData 复制，1 条便签）；便携模式里的编辑只写 exe 目录那份；
  删掉 `portable.txt` 重启回到 AppData 数据，exe 目录那份哈希不变

## 0.3.0 快速冒烟（release exe + 临时 portable 目录，200% DPI）

- **折叠**：点标题栏箭头，窗口物理高度 840 → 96（= 48 逻辑像素），`store.json` 的
  `collapsed: true`、`bounds.height` 仍为 840；再点恢复 840
- **右键菜单**：正文右键弹出「剪切 / 复制 / 粘贴 / 全选 / 新建便签 / 折叠成条 / 设置… / 删除便签」，
  无选区时剪切 / 复制置灰；点「粘贴」把系统剪贴板内容插到光标处（`execCommand('insertText')`）
- **Ctrl + 滚轮**：上滚 `fontSize` 由 `md` → `lg`（到顶停住），300ms 防抖后落盘，卡片右下角浮出
  「字号：中」轻提示；下滚回到 `md`
- **新建便签**：右键菜单「新建便签」后 `notes` 变为 2 条，两个窗口各自独立
- **单实例**：再启动一份 exe，新进程立即退出，仍只有 1 个实例、便签数不变
- **每日备份**：当天首次写盘生成 `store.20261109.json`；预置 9 份旧备份后再落盘，只保留最近 7 份
  （最旧的 3 份被删除）

## 0.4.0 诊断基建（`--dump` / `--check` / `scripts/check-zorder.ps1`，2026-11-11）

这一节不是"看了一眼截图觉得对"，而是脚本自证：

- `src-tauri\target\release\rust-sticky-notes.exe --check` → `PASS 6/6`，六条不变量逐条见
  `%TEMP%\sticky-check.txt`（前台是便签自己的窗口时第 3 条会 SKIP，脚本里会先把记事本拉到前台再断言）
- `pwsh -File scripts\check-zorder.ps1` → **18/18 通过**，耗时约 **4.7s**（含一次关进程重启）
- 顺带抓到并修掉第三个层级 bug（取消置顶把兄弟窗口的 `WS_EX_TOPMOST` 一起清掉）
- 用外部脚本恶意清掉某个窗口的 `WS_EX_TOPMOST` 后重跑，第 1 条不变量立刻 FAIL，
  失败上下文会打印原始字段（`exstyle` / `owner_class` / `z` / `rect`），验证了"坏状态一定能被判出来"

## 0.4.1 层位意图（Sunk / Raised，2026-11-11；0.4.3 已移除）

- 取消置顶不再沉降：`--set-pin <id> false` 之后 dump 里该窗口 `topmost=false`、`raised=true`，
  且 z **仍小于**记事本 z（以前会被 `HWND_BOTTOM` 踩到所有窗口之下）
- 托盘左键（`--raise-all` 等价路径）：全部便签 `raised=true`，所有便签 z 都小于记事本 z；
  1.5s 后再 dump 仍然成立（不会被随后的 `Focused(true)` 踩回去）
- `powershell -File scripts\check-zorder.ps1` → **23/23 通过**，连续跑 3 次结果一致
  （单次结果不可信：人可能在旁边动鼠标）

## 0.4.2 层级重写 + 菜单职责剥离（2026-11-11）

- `win_desktop_pin.rs` 从 706 行（663 行非空）重写为约 430 行：删除 4 段历史 bug 过程注释、
  `clear_topmost` 死代码、`debug_dump`/`collect_zorder`（诊断层已有一份）、
  两个 `Mutex<Option<HashMap>>` 状态表合并成一张有序 `Vec`
- 修掉「**取消置顶把兄弟便签一起拉上来**」：`--set-pin <A> false` 之后立刻 dump，
  A `topmost=false`/`raised=true`/z 前台之前，B `raised=false`/z 前台之后（不再被连带）
- `powershell -File scripts\check-zorder.ps1` → **28/28 通过**，连跑 3 次结果完全一致
- 菜单职责剥离：「开机自启」「退出应用」从便签设置面板移到托盘菜单（自启带勾选态），
  删除随之无用的 `set_autostart` / `quit_app` 命令与 `PowerIcon`

## 0.4.3 一个窗口只操作自己，且不闪（2026-11-11）

**用户反馈的体验问题**：「窗口闪一下，又消失」。0.4.2 的修法是激活后把兄弟便签"压回底部"——
但系统是先把整组抬到最前、画出来，我们 10~150ms 后再压回去，视觉上就是闪一下。

试过但**无效**的两条路：

- **事后补垫**（0.4.2 末）：只是把抖动缩短，B 仍然先被画到前面；
- **给每条便签各挂一个屏幕外 1×1 影子窗口做 owner**：影子自身又同属 Progman，
  组只是往下一层挪，激活 A 照样把 B 的整条链抬起来（实测 B 仍然 27 → 5）。

最终做法是**在系统改 z 序的那一刻拦掉**：给便签窗口装窗口过程钩子，拦
`WM_WINDOWPOSCHANGING`（它到达于系统真正重排并重绘**之前**）。当这次 z 序改动不是这张
便签自己的交互引起时，直接给 `WINDOWPOS.flags` 加上 `SWP_NOZORDER`——窗口保持**原地不动**，
既不上升也不下沉，根本没有被画到前面的机会。

关键区别：是"原地不动"而不是"压到底部"，所以用户自己抬起来过的便签不会被 A 顺带下沉。

实测：真实鼠标点击 A，以每次采样重新 `EnumWindows` 的方式连续采 125 次，B 的 z 一直是 200，
**跑到浏览器之前的次数 = 0**（0.4.2 末版是每次点击都有 4~5 个采样落在前面，即用户看到的闪）。

用户报障原话：「A 置顶、B 不置顶，最顶层是浏览器；我只要一点 B（不是点图钉，是点任何位置），
B 就会拉到前台」——以及更根本的要求：**对 A 的所有操作都不该改变 B 的任何状态**。

- 根因是 0.4.2 的全量 `reconcile()` + 泄漏的 `raised` 状态位：每次点 A 都重写所有窗口 z 序，
  B 只要残留 `raised=true`（取消置顶/被点中都会写进去，且没有路径清回 false）就被顶上来。
  实测把 B 的 `raised` 强制置 false 后点 A，B 纹丝不动 → 确认是我们的代码在拉它
- `win_desktop_pin.rs` 从 434 行减到 268 行：删掉状态表、`Mutex`、`reconcile()`、
  三段式排序、`note_activated()`；`install()` 只绑 owner 不动 z 序；
  `set_user_pinned()` 只对自己调一次 `SetWindowPos`
- 但"事后补垫"仍会让窗口闪一下（系统先抬起并画出来，我们再压回去），见上
- `--dump` 删除 `raised` 字段，不变量 3「不越界」不再有 raised 例外
- 真实鼠标点击 A 后以 15ms 采样 20 次，B 的 z 序号一次都没变（0/20）
- `powershell -File scripts\check-zorder.ps1` → **31/31 通过**（新增「点击隔离」场景），
  连跑 3 次结果完全一致

## 0.4.4 置顶位被 tao 抹掉 + 托盘唤不回（2026-11-11）

用户点了「诊断：导出窗口状态」，导出的 JSON 自己报了警：

```
A: pinned=true(store)  topmost=false  exstyle=0x40110  z=25/27
B: pinned=false        topmost=false  exstyle=0x40110  z=6/27
violations:
  · 置顶一致：A 数据 pinned=true 但窗口 topmost=false
  · 置顶在最前：置顶窗口 A z=25 落在未置顶窗口 B z=6 之后
```

**这不是层序问题，是 `WS_EX_TOPMOST` 位整个没了。** 两个独立 bug 叠在一起：

### bug 1：tao 每次重算 flags 都会把置顶位抹掉

`tao` 的 `WindowFlags::apply_diff()` 收尾时无条件执行：

```rust
let (_, style_ex) = new.to_window_styles();   // 按 tao **内部**记录的 flags 重拼
SetWindowLongW(hwnd, GWL_EXSTYLE, style_ex);  // 直接覆盖整条 exstyle
```

而我们切换置顶时刻意绕开 tao（它的 `set_always_on_top` 带 `SWP_ASYNCWINDOWPOS`
且不带 `SWP_NOOWNERZORDER`，见 0.4.2），直接调 `SetWindowPos`。于是 **tao 内部
`ALWAYS_ON_TOP` 位永远停在创建时的值**。之后任何一次 tao flags 重算——关到托盘再唤回
（`set_visible`）、最小化等——都会拿这份旧模型覆盖整条 exstyle，把置顶位悄悄抹掉。

没有任何路径会把它恢复：`apply_pinned` 看到"值没变"直接返回，`raise_notes` 看到
`has_topmost=false` 就走 `HWND_TOP`。于是便签沉在浏览器后面，而 store 里仍写 `pinned=true`。

抓证据时踩的坑：

- 一开始给 `WM_WINDOWPOSCHANGING` 加 `trace-z`，**一条都没打**——说明不是
  `SetWindowPos` 清掉的（`trace-z` 只记 `SWP_NOZORDER` 之外的调用）；
- 再加 `WM_STYLECHANGING` 追踪，一次命中：`[trace-topmost] B old=0x40118 new=0x40110`。

修法：在窗口过程的 `WM_STYLECHANGING` 里把 `styleNew` 的该位**锁成 `styleOld` 的值**，
等于"除我们自己以外谁也改不动置顶位"（`place()` 期间靠 `SELF_ZORDER` 放行）。

### bug 2：`--raise-all` 唤不回已隐藏的便签

原来 `run_cli_after_note` 里 `--raise-all` 只调 `win_desktop_pin::raise_notes()`，
而它只处理"已经存在且可见"的窗口。收进托盘的便签被 `hide()` 过，直接被漏掉——
注释说它"等价于点托盘左键"，实际并不等价（托盘走的是 `show_all_notes`，里面有
`ensure_window_visible`）。

修法：`--raise-all` 改调 `show_all_notes(app)`，与托盘完全同一条路径。

### 回归

新增场景「关到托盘再唤回，置顶位不得丢失」（发 `WM_CLOSE` → 等
`IsWindowVisible=false` → `--raise-all` → 直接读 `WS_EX_TOPMOST` 断言）。
这条路径以前**完全没被覆盖**，正是它让 bug 一直逃过 31/31 的全绿。

`powershell -File scripts\check-zorder.ps1` → **38/38 通过**（9 个场景），连跑 3 次一致。

## 0.4.5 Win+D 恢复窗口会清掉置顶位（2026-11-12）

用户报障：「我在桌面按 Ctrl + D，置顶就失效了」，并导出 `%TEMP%\sticky-dump.json`：
A 的 `pinned=true` 但 `exstyle=0x40110`（无 `WS_EX_TOPMOST`）。

**实测定位到不是 Ctrl+D，是 Win+D 第二次（从桌面恢复窗口）。** 按键序列逐帧采样：

```
0 已置顶              A topmost=True  ex=0x40118
1 Win+D（显示桌面）    A topmost=True  ex=0x40118   ← 没问题
2 Ctrl+D（桌面焦点）   A topmost=True  ex=0x40118   ← 没问题
3 Win+D（恢复窗口）    A topmost=False ex=0x40110   ← 位在这里被清掉 ★
5 Ctrl+D 再来一次      A topmost=False              ← 已丢失，看起来像 Ctrl+D 干的
```

临时给窗口过程加 trace，抓到恢复瞬间的消息：

```
[tz] CHANGING topmost=true  after=527078 flags=0x13 self=false
[tz] CHANGED  topmost=false
```

`after` 是**具体 HWND**，不是 `HWND_NOTOPMOST`。shell 恢复窗口时把便签插回普通层，
这个 `WM_WINDOWPOSCHANGING` 会连带清掉 `WS_EX_TOPMOST`，而且**不经过
`WM_STYLECHANGING`** —— 所以 0.4.4 在样式变更里加的那把锁完全挡不住。

而 `should_freeze()` 里有一条 `if has_topmost(hwnd) { return false; }`
（"置顶窗口本来就该在最前，一律放行"），正好让这条消息长驱直入。

修法：去掉这条放行，让**置顶窗口也接受 `SWP_NOZORDER` 冻结**。冻结只是让它原地不动，
置顶窗口本来就在最前，没有任何视觉副作用。另加一条 `HWND_NOTOPMOST` 精确拦截作双保险。

回归新增场景「Win+D 显示桌面再恢复」——连做 2 轮，每轮直接读窗口的
`WS_EX_TOPMOST` 位，不通过任何 JSON 判断。这是第二次有 bug 从「桌面/托盘往返」
这类路径漏进来，现在两条都固化了。

`powershell -File scripts\check-zorder.ps1` → **45/45 通过**（10 个场景），连跑 3 次一致。

## 0.4.6 置顶位又被抹掉：认不出「插到具体 HWND 之后」（2026-11-12）

用户跑满 6.5 小时后又报同一个症状，导出的 dump 依旧是 `pinned=true` 但 `exstyle=0x40110`。
这次窗口还被拖动过（`bounds` 变了），于是先把「拖动 / 折叠 / 悬停 / 点按 / Alt+Tab /
任务栏显示桌面 / Win+M / 虚拟桌面」逐条用真实鼠标键盘重放了一遍——**全部没复现**。

改用「模拟外部攻击」才定位到：直接对一个已置顶的便签调
`SetWindowPos(HWND_NOTOPMOST)`，一次就把位清掉了。加 trace 后看到真相：

```
[wz] CHANGING top=true  after=919580 flags=0x13 self=false
[wz] -> freeze=false                  ← 没拦住
[wz] CHANGED  top=false               ← 位被清掉
```

0.4.5 只精确匹配 `hwndInsertAfter == HWND_NOTOPMOST`（-2），而实际消息里的
`after` 是**具体 HWND**——「插到某个窗口之后」同样会让便签掉出置顶层、连带清掉
`WS_EX_TOPMOST`。加上 `should_freeze` 里还有几条放行口子（前台窗口 / 鼠标正压着 /
刚按过），一旦命中就漏。这正好解释「偶发、要跑几小时才出现一次」：取决于那一刻
鼠标和焦点在哪。

修法：对**置顶窗口**不再逐条判断放行条件，直接定一条铁律——

> 只要这次 z 序改动不是我们自己发起、且插入目标不是 `HWND_TOPMOST`，就加
> `SWP_NOZORDER` 原地冻结。

置顶窗口本来就该待在最顶层，被插到任何别处都是错的；原地不动没有视觉副作用。
我们自己的 `place()` 期间 `SELF_ZORDER` 为真，所以 `set_user_pinned(false)` 照常生效。

**同时修掉一个长期潜伏的缺陷**：`explorer.exe` 重启后 Progman 换了新句柄，owner 绑定
失效——置顶位还在，但抗 Win+D 失效（Win+D 时被桌面盖住），表现极像「置顶失效」。
现在在窗口过程里处理 `TaskbarCreated` 广播自动重绑。实测：杀掉 explorer 后 owner
从旧句柄自动改绑到新 Progman（`132258 → 331112`），置顶位保持 `0x40118`。

攻击矩阵（全部被挡住，6/6）：`SetWindowLongPtr` 清位、`HWND_NOTOPMOST`、
`HWND_BOTTOM`、`HWND_TOP`、伪造 `WM_STYLECHANGED`、`TOPMOST→NOTOPMOST` 组合。
反向也验过：取消置顶 / 重新置顶仍然正常生效，没有把功能锁死。

计算机操作验证（真实鼠标键盘，13 组）：Win+D 多轮、任务栏「显示桌面」、Win+M、
Alt+Tab、鼠标悬停时 Win+D、点击后立即 Win+D、拖动窗口后 Win+D、UI 点图钉双向、
折叠/展开、折叠态 Win+D、3 窗口叠加、explorer 重启。全程 300 秒后台监控
`WS_EX_TOPMOST` 位，除刻意切换置顶外**零意外翻转**。

回归新增场景「owner 链完好」（只读断言，不重启 explorer），
`powershell -File scripts\check-zorder.ps1` → **46/46 通过**（11 个场景），连跑 3 次一致。

## 0.5.0 设置面板独立成窗 + 交互规范化（2026-11-16）

这一版几乎全是**修 UI 交互的历史包袱**，功能没增加多少，但把一类反复出现的
bug（"同一事实有多个源"）从根上收掉了。规则固化在 [ui-conventions.md](ui-conventions.md)。

### 设置面板改成独立窗口

面板不再画在便签卡片里，而是一个 300px 宽的独立小窗口（`settings-<noteId>`），
贴在便签右侧；右侧放不下翻到左侧，两侧都放不下就盖在便签上。

原因：便签可能只有 40px 高（折叠态）或 240px 宽（最窄），面板塞不进去只能加滚动条。
也考虑过"放大便签窗口、面板画在透明留白上"，否决理由见 ui-conventions.md 第 3 条
（透明区照样捕获鼠标，真穿透需要整窗开关 `set_ignore_cursor_events`，会抖）。

面板高度由**内容**决定：前端 `ResizeObserver` 量出真实高度报给后端，
后端按这个值调窗口，不再写死常量（写死会被字号 / 标题换行撑破）。

### 多窗口状态同步

新增 `events.rs`，两个事件：

- `note-updated`：标题 / 外观变了 → 便签窗口和面板窗口各自重读
- `settings-state`：面板开关 → 便签窗口同步齿轮高亮

开关状态**不再由前端猜**：齿轮调 `toggle_settings_panel`，后端按"窗口是否存在"
决定开还是关。修掉"点一次没反应、要点两次"。

收到远端更新时用 `syncingRef` 挡住回写，避免
"事件 → setStyle → 保存 → 再广播"的无限回环（症状是"已保存"提示永远不消失）。

### 几何统一

- 标题栏高度与折叠态窗口高度**都改成 40px**（原来是 36 / 48，切换时文字上下跳）
- 浮动按钮组引用同一个 `BAR_HEIGHT` 常量（原来写死 `h-9`=36px，差 4px 导致图标跳）
- 标题栏整条都能拖动：`data-tauri-drag-region` **不继承**，纯展示元素各自补上

### 交互与入口去重

- 标题改为纯展示 + 拖动，**不响应右键、不可编辑**；改名移到设置面板
- 折叠态**不弹右键菜单**（40px 高必然被裁，且当时只有标题、没有可操作项）
- 右键菜单只留「新建便签」+ 文字编辑项（删掉折叠 / 设置 / 删除的重复入口）
- 设置面板删掉「窗口置顶」（与卡片图钉重复）
- 去掉所有原生 `title` 属性（9 处），改 `aria-label`——原生 tooltip 又慢又丑

### 修复：便签拖出屏幕后，面板跳到固定位置（必定触发）

`ust
// 旧写法
let area = work_area_at(monitors, x, y).unwrap_or((0, 0, 1920, 1080));
`

便签移到所有显示器范围外后 `work_area_at` 返回 `None`，退到这个**编造的**
1920×1080 假工作区，面板随之被夹进虚构区域，所以每次都落到同一个点。

改法：新增 `work_area_for()`，找不到时退到**距离最近的显示器**；
且便签在屏幕外时面板**不做屏幕裁剪**，位置纯由便签位置推导。

实测（便签→面板，屏宽 3840）：

| 便签 | 面板 |
|---|---|
| (4200, 300) | (4696, 300) |
| (4200, 1000) | (4696, 693) |
| (-900, 1500) | (-404, 1500) |
| (2000, 2600) | (2496, 2600) |

修复前这四次都会是同一个固定坐标。x 恒等于便签右侧 + 16px。

### 验证

- `npm run build`（tsc --noEmit + vite build）通过
- `cargo check` 通过、无 warning
- 真实鼠标（`mouse_event` 驱动，200% DPI）：
  - 折叠 ↔ 展开：标题与图钉/齿轮位置不跳（折叠条 80 物理像素 = 40 逻辑像素）
  - 从标题栏中间拖动：窗口从 y=584 移到 y=722，证明死区已消除
  - 拖动便签时面板实时跟随（便签 y=912 → 面板 y=912），不是松手才瞬移
  - 置顶联动：便签置顶 → 面板 `WS_EX_TOPMOST` 置位；取消 → 双双取消
  - 折叠态打开面板：600×747 完整显示、无滚动条、底部"数据文件"不被裁
  - 面板改配色：便签即时变色（樱粉 → 薄荷双向验证）
  - 面板关闭后齿轮高亮同步消失；连续开关面板点一次即开
  - 展开态 / 折叠态右键标题：均**不弹菜单**
  - 鼠标悬停标题、图钉按钮各 3 秒：无原生 tooltip

## 0.5.1 正文 / 待办分割线（2026-11-17）

用户要求：「自由输入区和待办区域中间有一条横线，希望鼠标可以通过这条横线上下拖动来自由调节两个区域的大小」。

- 那条横线升级成 `role="separator"` 的分割线：热区 9px（视觉仍是 1px 线，
  hover / 拖动时染强调色），按住上下拖动实时改变两块高度，双击复位成自适应
- 拖的是**比例**不是像素：`store.json` 新增 `splitRatio`（待办区占比）。
  存像素的话窗口一拉高待办区就顶满整张便签。`0` 是哨兵 = 用户没调过，
  此时走改造前的自适应布局（正文 `flex-1` + 待办按内容撑开最多 44%）
- 上下限按像素算而不是写死比例（正文 ≥72px / 待办 ≥88px）：同一个 30% 在 260px 高的
  便签里是 78px、在 840px 里是 252px，只有像素下限才跟"能不能用"对得上
- 落盘时机：拖动过程只改本地 state，松手（或方向键）才调一次
  `set_note_split_ratio`，不做每帧 IPC + 写文件
- `↑`/`↓` 也能调（Shift ×3）：键盘可达，不是只服务鼠标
- 规则固化在 [ui-conventions.md](ui-conventions.md) 第 8 条

### 验证（release exe + WebView2 CDP 量真实几何，200% DPI）

`npm run build`（tsc --noEmit + vite build）通过、`cargo check` 无 warning、
`cargo build --release` 通过。以下几何值都是 CDP 直接读 DOM 的 `getBoundingClientRect`：

- 拖动前 `textH=145.23 / todoH=103.76 / splitter=9`，三者之和 `257.99` = 容器 `258`：
  比例口径与 flex-basis 的分母一致，**没有 9px 累积误差**
- 上拖 80px：`todoRatio 0.4167 → 0.7108`，`textH` 停在 `72.01`（= `MIN_TEXT_PX` 生效）
- 下拖 160px（越过中点）：`textH=161 / todoH=88`，`todoH` 停在 `88`（= `MIN_TODO_PX` 生效）
- 双击：`aria-valuenow` 变 `null`、待办 `maxHeight` 回到 `44%`、textarea `flex` 回到 `1 1 0%`
  ——自适应布局完整回来，`splitRatio=0` 落盘
- 3 次 `ArrowUp`：`0.3534 → 0.3934`，与 `KEY_STEP=0.02` 的 3 步相符
- 窗口高度 500 → 260：比例保持，`todoH` 被 CSS `clamp()` 兜在 `88`，
  没有出现"待办区被压成 30px 看不见"
- 真实鼠标（`mouse_event` 驱动，窗口 480×520 物理）：在分割线上按下上拖，
  `store.json` 里 `splitRatio` 落成 `0.4167`，与 CDP 量的 DOM 高度一致

## 0.5.2 修复待办区右键菜单不对（2026-11-20）

用户反馈：「待办区域右键菜单有点奇怪」。

**根因**：右键处理散在四个组件里，待办区的两个 `input`（待办文字 / 添加待办）**没有 handler**，
事件冒泡到卡片 → 拿到的是卡片菜单。而卡片菜单的定义是「分隔线 + 新建便签」，所以表现为
**只有一条「新建便签」、顶上还悬着一条分隔线**；同时根节点无条件 `preventDefault` 掉了原生菜单，
**待办里根本没法右键粘贴**。

**改法（不是补一处 handler，是把规则收敛成一个）**：

- 删掉 `openFieldMenu` / `openCardMenu` 以及正文 textarea、卡片、TopBar 两处、Splitter 上的
  5 处 `onContextMenu`；改由 `App.tsx` 一个 document 级 `contextmenu` 监听判定：
  命中 `textarea, input` → 编辑菜单，否则 → 卡片菜单。`TodoList.tsx` 零改动即自动生效；
- 「不弹菜单」的区域改成 `data-no-menu` 标记：标题栏整条、分割线、菜单自身；
  菜单的全屏遮罩用 `data-menu-dismiss`：右键它只关闭、不在原地重开；
- 删掉 `menu.target` 里永远产生不出来的 `"title"` 分支；
- 卡片菜单不再以分隔线开头（单条菜单顶着横线像渲染坏了）；
- `ContextMenu` 量完尺寸后把 `maxHeight` 夹进窗口并自身滚动——窗口最小 240×260，
  菜单比窗口高时以前会被窗口边界直接切掉。

规则固化在 [ui-conventions.md](ui-conventions.md) 第 9 条。

### 验证

- `npm run build`（tsc --noEmit + vite build）通过
- 改动均为前端，Rust 侧未动（`cargo check` 结论不变）
- `npm run tauri build` 打包通过（`Rust Sticky Notes_0.5.2_x64-setup.exe`）
- release 实测（真实鼠标 `mouse_event` 在「添加待办」输入框右键）：
  弹出「剪切 / 复制 / 粘贴 / 全选 · ─── · 新建便签」，无选区时剪切 / 复制置灰，
  分隔线位置正确、顶部无悬空横线

### 顺带记录：验收时踩的两个构建坑

写进 [diagnostics.md](diagnostics.md) 的「交付前自检清单」：

1. **用 `cargo build --release` 的产物验收 → 窗口里是"localhost 拒绝连接"**。
   它不带 `custom-protocol` 特性，是 dev 版二进制，会去拉 `devUrl` 而不是内嵌的 `dist/`。
   验收一律 `npm run tauri build`；`cargo check` 只证明"能编译"，不能用来验收 UI。
2. **实例没退出就打包 → `failed to remove ...exe: 拒绝访问 (os error 5)`**。
   便签常驻托盘会锁住 exe，先从托盘点「退出应用」。

## 1.0.1 修复双击弹黑框（2026-12-04）

### 根因

`src/main.rs` 漏了 `#![windows_subsystem = "windows"]`，PE 头 Subsystem 字段是
`WINDOWS_CUI(3)`。Windows 给 CUI 程序分配控制台，双击必然先弹黑框。旧 Tauri 版有这行
（`legacy/src-tauri/src/main.rs:2`），Slint 重写时漏了。

```text
1.0.0 dist\rust-sticky-notes.exe   subsystem=3  ← 弹黑框
1.0.1 target\release\...exe        subsystem=2  ← GUI，无黑框
```

### 连带：切 GUI 子系统后 stdout 没人接了

必须一起改，否则两种启动方式各坏一次：双击时 `println!` 全部丢弃（诊断失踪）；
从 cmd 启动时句柄被继承，日志混进 `--dump > out.json` 把 JSON 弄脏。

crate 内 27 处 `println!` / `eprintln!` 全部换成 `logln!` / `logerr!`，新增
[`src/log.rs`](../src/log.rs) 统一追加到 `%APPDATA%\com.ruststicky.notes\app.log`：
一行一条带时间戳，超过 512 KB 轮转成 `app.log.1`，写失败静默，便携模式仍写 AppData；
另装 panic hook（release 是 `panic = "abort"`，否则崩溃现场无处可留）。

`--dump` / `--check` 的完成提示保留 `AttachConsole(ATTACH_PARENT_PROCESS)`：
从 cmd 手工执行能回显，双击安静跳过。**没有改成 MessageBox** —— 那会让
`--exit-after-dump` 等用户点掉才退出，`scripts/check-zorder.ps1` 直接卡死。

### 验证

- `cargo check --release` / `cargo build --release` 通过
- PE 头 Subsystem 实测 `2`（GUI）
- 双击启动：进程存活、无子进程、`app.log` 正常写入
- `--dump --out`：JSON 生成，`notes=1 windows=1`，未被日志污染

## 1.0.2 待办拖动排序与可读性改进（2026-12-18）

### 改动

- 每条待办新增独立拖拽手柄；拖动时高亮来源行并显示目标落点，松手后立即保存新顺序。
- 排序保留待办原有的 `id`、文字和完成状态；相同下标及越界请求不会改动列表。
- 标题、计数、「已保存」、占位文字与 toast 字号整体上调；「清除已完成」进一步放大、
  加粗并扩大点击内边距。

### 验证

- `cargo test`：18 项通过
- `cargo check`、`cargo build --release` 通过
- 240px 宽窗口实测无重叠或截断
- 首项向下拖到第三行后，`store.json` 中顺序为 `b,c,a,d,e`，字段完整保留；向上拖回后恢复原顺序
