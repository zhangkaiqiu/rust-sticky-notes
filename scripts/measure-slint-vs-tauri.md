# 内存 / 启动 实测脚本

对比 **旧版（Tauri2 + WebView2）** 与 **新版（Slint）**：空载内存、N 张便签时的内存、
冷启动到首帧可见的耗时。

```powershell
powershell -File scripts\measure-slint-vs-tauri.ps1
```

## 指标口径

| 指标 | 取法 | 说明 |
| --- | --- | --- |
| `WorkingSet` | `Get-Process` 的 `WorkingSet64` | 任务管理器「内存」列同源，含 WebView2 子进程时按进程树求和 |
| `PrivateBytes` | `(Get-Counter '\Process(name)\Private Bytes')` 或 `GetProcessMemoryInfo` | 更接近"真实占用" |
| 进程树求和 | 按 `ParentProcessId` 递归（`Get-CimInstance Win32_Process`） | Tauri 版必须算 WebView2 子进程，否则严重低估 |
| 启动耗时 | 从 `Start-Process` 到窗口 `IsWindowVisible` 的墙钟 | 轮询 `EnumWindows` 找目标进程的可见顶层窗口，5ms 间隔 |

## 测量方法（两次都这么做，保证可比）

1. 关掉所有实例，等 3 秒让文件句柄释放；
2. `Start-Process` 启动，立即开始轮询窗口可见；
3. 稳定后（启动后固定等 8 秒，让 WebView2 / GL 上下文都初始化完）采样内存；
4. 用同一份 `store.json`（同一批便签数）测 1 张 / 4 张 / 8 张；
5. 每组连测 3 次取中位数（本机会被鼠标/其它进程干扰，单次不可信）。

## 结果

> 待实测后填写。

| 场景 | 旧版 WorkingSet | 新版 WorkingSet | 降幅 |
| --- | --- | --- | --- |
| 1 张便签 | | | |
| 4 张便签 | | | |
| 8 张便签 | | | |

| 场景 | 旧版启动 | 新版启动 | 降幅 |
| --- | --- | --- | --- |
| 冷启动到首帧 | | | |
| exe 体积 | | | |
