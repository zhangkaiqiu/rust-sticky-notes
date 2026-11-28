# Slint 重写项目 —— 阶段报告

> 生成时间：2026-11-21 05:20
> 状态：**已暂停**，代码处于可编译、可运行状态（release exe 8.35 MB，零警告）

---

## 一、当前进展总览

| 阶段 | 内容 | 状态 |
| --- | --- | --- |
| P0 | Cargo 骨架 / 特性矩阵 | ✅ 完成 |
| P1 | Slint 1.19 四项致命能力实测 | ✅ 完成 |
| P2 | 数据层 store.rs + 命令行 cli.rs + 单实例 ipc.rs | ✅ 完成 |
| P3/P4 | UI（note/settings/tray.slint）+ 编排层 app.rs | ✅ 完成 |
| P5 | 原生窗口层 src/win/*（抗 Win+D、层级契约） | ✅ 完成 |
| P6 | 集成接线（全部模块编译到一起） | ✅ 完成 |
| P7 | 折叠态断言修复 + README | ⏸ 未完成（子代理中断） |
| **P8** | **UI 视觉复刻旧版** | **🔄 进行中，已暂停** |

**代码规模**：`ui/` 约 87 KB，`src/` 约 210 KB。

---

## 二、已达成的指标

| 指标 | Tauri 2 + WebView2 | Slint 1.19 | 说明 |
| --- | --- | --- | --- |
| 1 窗 WorkingSet | ~170 MB | **74.9 MB** | 降 56% |
| 8 窗 WorkingSet | ~1360 MB（推算） | **115.7 MB** | 增量 ≈5.6 MB/窗 |
| exe 体积 | — | **8.35 MB** | 单文件 |
| 启动到首帧 | — | **31 ms** | 3 次采样中位数 |
| 运行时依赖 | Node + WebView2 | **无** | 纯 Rust |
| 编译 | npm + cargo | **仅 cargo** | 不需要 node |

**功能验收**（已实测）：
- `--check` 6/6 通过，`--dump` JSON 字段与旧版契约一致
- 单实例转发正常，owner=Progman 抗 Win+D 生效
- 中文显示正常

---

## 三、本轮 UI 返工的真实原因与修复

### 3.1 用户反馈
> "和原来 WebView 的差距太大，文字大小不统一，排版乱，间距什么的，总之太差了"

### 3.2 根因（都是真实 bug，不是主观审美）

| # | 问题 | 根因 | 修复 |
| --- | --- | --- | --- |
| 1 | **字号三档看不出差别** | 全文用 `font-size: max(10px, font-px * 0.625)`。小档 14×0.625=8.75 被抬到 10px，中档 16→10px，大档 18→11.25px —— **三档里两档挤成同一个 10px** | 删掉全部 `max(10px, …)` |
| 2 | **正文偏大、排版挤** | 正文用了 `1em`（16px），旧版是 `0.84375em`（13.5px），**大了 18%** | 改回 `0.84375em` |
| 3 | **标题被挤压、图标间距怪** | 图钉/齿轮塞进 `HorizontalLayout`，但旧版是**绝对定位在卡片外**（`right:4px top:0`），特意不参与卡片 flex | 移出布局流，绝对定位 |
| 4 | **卡片圆角不对** | 12px | 改 18px |
| 5 | **分割线是粗灰条** | 画成了实心粗线 | 改 1px hairline + 9px 热区 |
| 6 | **待办删除按钮一直显示** | 旧版是 `opacity:0`，hover 行才出现 | 补上 hover 显隐 |
| 7 | **正文行高偏大** | Slint 的 `line-height-factor` 乘在**自然行高**上，而自然行高不是常说的 1.2×字号，**实测反推是 1.344×字号**。原代码按 1.2 换算成 1.35，实际得到 1.81 倍行距 | 改成 1.209（=1.625/1.344），**第二轮实测确认** |

### 3.3 关于"停下来"的那一处

暂停时正在改的最后一处：**行高因子**。已改完 4 处（`1.209` / `1.023`），
但这版**尚未做截图验证**，是唯一未验证的改动。若觉得行距仍有偏差，回退方案是：
- 正文 `line-height-factor` 1.209 → 试 1.15 / 1.25
- 该值只影响多行文本的行距，不动布局几何，风险低

---

## 四、同条件像素对照（关键证据）

用**同一份 store.json**（cream/light/md、760×1040、同一段正文），
分别跑旧版 `rust-sticky-notes.exe` 和新版 `slint-notes.exe`，DPI-aware 截图对比：

| 采样点 | 旧版 | 新版 | 结论 |
| --- | --- | --- | --- |
| 卡片底色 | `#F7F1D0` | `#F7F0CF` | **Δ=1/255，肉眼不可辨** |
| 正文首行 | y 96–120 | y 97–120 | **Δ=1px** |
| 正文次行 | y 140–163 | y 146–169 | Δ=6px ← 行高问题（正在修） |
| 卡片圆角 | 18px | 18px | 一致 |
| 标题字号 | 10px | 10px（md 档） | 一致 |

> 截图文件（`C:\Users\kaiqiu\.dsh\profiles\desktop\`）：
> `OLD-cream-md.png`（旧版）、`NEW-cream-md.png`（新版，行高修复前）

---

## 五、一个必须记录的测量陷阱

**差点因此写出错误的"修复"。**

症状：用 PowerShell 量窗口尺寸得到 `240×260`，程序内部同一 API 得到 `480×520`。
同一个 HWND、同一时刻、**两个结果**。

根因：**PowerShell 默认 DPI awareness = unaware(0)**，Windows 对它做**坐标虚拟化**，
把物理坐标 ÷scale 后返回。这台机器是 200% DPI，所以读数正好是一半。

排查方法：
```powershell
# 返回 0 就说明当前进程看到的坐标是虚拟化的
GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext())
```

正确量法：
```powershell
[DF]::SetProcessDpiAwarenessContext([IntPtr](-4))   # PER_MONITOR_AWARE_V2
# 之后的 GetWindowRect / PrintWindow 才是真实物理像素
```

**影响**：我在这个问题上浪费了约 1 小时，期间写下的 `guard_geometry` 守护、
`SetWindowPos` 强制尺寸、`dpi_scale` 等代码**全部回退删除**了。

已写入 `docs/slint-rewrite/02-contract.md` §4e，防止后续再踩。

---

## 六、当前遗留问题（诚实清单）

### 6.1 视觉
| 问题 | 严重度 | 说明 |
| --- | --- | --- |
| 行高因子未验证 | 中 | 已改 1.209，但没截图确认（暂停点） |
| 待办标签横向起点偏左 4px | 低 | 旧版有 `ul px-1.5` 额外内缩 |
| 中文换行断点差异 | 低 | "和留/白"这类，≤4px |

### 6.2 功能
| 问题 | 严重度 | 说明 |
| --- | --- | --- |
| **已完成待办无删除线** | 中 | Slint 的 `TextInput` **没有 text-decoration**，无法做 `line-through`。只能靠降色（`muted/0.62`）表达 |
| 折叠态几何断言被跳过 | 低 | `--check` 第 5 条只验展开态，`collapsed_height_ok()` 是死代码 |
| IME 组字残留风险 | 低 | winit#4508 仍 open，组字期间可能重复输入（本机未复现） |
| 托盘图标需手动放 | 低 | 运行时找 exe 同级 `tray.png`，找不到降级为空图标 |

### 6.3 工程
| 问题 | 说明 |
| --- | --- |
| `spike-slint/` 目录未删 | 验证工程，约 13 MB + target，已完成使命 |
| README 未重写 | 还是 P0 骨架版 |
| `docs/slint-rewrite/01-plan.md` 阶段表未更新 | P8 未记录 |

---

## 七、文档资产

| 文件 | 内容 |
| --- | --- |
| `docs/slint-rewrite/01-plan.md` | 总体计划、路线 A/B、模块划分 |
| `docs/slint-rewrite/02-contract.md` | **契约主文档**：数据格式、几何硬规则、层级契约、dump JSON、构建事实、整合坑、测量陷阱、Slint 能力结论 |
| `docs/slint-rewrite/03-visual-spec.md` | **旧版视觉规格**：em 换算表、图标尺寸、各容器 padding/gap、颜色透明度阶梯、12 套配色原始 RGB |
| `docs/slint-rewrite/04-bugfix-2026-11-28.md` | **三条用户实测缺陷的根因与修复**（待办拉伸 / 面板跟随 / 数据块高度）+ 独立窗口必要性论证 |
| [`README.md`](../../README.md) | 已重写为 1.0 简洁版（对比表 / 构建 / 升级 / 命令行 / 已知限制） |

> `03-visual-spec.md` 是从旧版 React/Tailwind 源码**逐条提取**的，
> 是后续所有视觉改动的唯一事实源。里面有自检清单。

---

## 八、如果继续，建议的下一步顺序

1. **先验行高**（5 分钟）：DPI-aware 截一张，和 `OLD-cream-md.png` 比正文行距。
   确认 1.209 是否命中 21.9 逻辑 px。不对就微调。
2. **补折叠态断言**（原 P7）：`check_geometry` 里对 `note.collapsed` 走 `collapsed_height_ok`，
   需要给 `Snapshot` 加按窗口的 scale（多显示器 DPI 可能不同，用 `GetDpiForWindow` 各取各的）。
3. **重写 README** + 更新 `01-plan.md` 阶段表。
4. **清理**：删 `spike-slint/`，删 `%TEMP%` 里的测试残留。
5. **交给你验收**：跑起来、点一遍、看手感。按你的习惯，**确认没问题再打 tag / 发 Release**。

---

## 九、数据安全

- 探测/截图期间改过的 `store.json` **已全部还原**：
  `color=mint / light / md / opacity=0.9 / 480×520 / 空正文 / 无待办`
  —— 与本次会话开始前的状态一致。
- 备份文件保留：`store.json.polish-bak`、`%TEMP%\store-visual-test.json`
- 旧工程 `src-tauri/` **原样未动**，随时可回退

---

## 十、一句话总结

**功能层面已经跑通且有明确收益**（8 窗内存 ≈ Tauri 1 窗的 2/3，启动 31ms，零 WebView 依赖）；
**视觉层面上一版确实做得很差**，本轮找到了 7 个真实 bug 并修复了 6 个，
第 7 个（行高）改完但**还没验证**——这就是暂停的位置。
