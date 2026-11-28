# 旧版视觉规格（逐像素对照表）—— Slint 版必须严格复刻

> 本文从旧版 React/Tailwind 源码逐条提取，是**唯一视觉事实源**。
> 用户明确要求："和原来 WebView 的差距太大，文字大小不统一，排版乱，间距什么的，总之太差了"。
> 所以不要再自由发挥，**按这张表复刻**。

## 0. 核心机制：一切都是 em

旧版 `1em = 便签字号`（`--note-font-size` = 14 / 16 / 18px）。**所有字号、图标尺寸都是 em 的倍数**，
所以切字号档位时整张便签等比缩放。

> ⚠️ 当前 Slint 版犯的**最大错误**：写成 `font-size: max(10px, root.font-px * 0.625)`。
> 小字号档（14px）时 `14 * 0.625 = 8.75`，被 `max(10px, …)` 抬到 10px；
> 中档 16→10px、大档 18→11.25px。**三档里有两档挤成同一个 10px**，
> 这正是"文字大小不统一"的根因。**删掉所有 `max(10px, …)`**。

## 1. 字号换算表（单位 em × 三档）

| 元素 | em 系数 | sm(14) | md(16) | lg(18) | 旧版 class |
| --- | --- | --- | --- | --- | --- |
| 标题 / 「待办」标签 / 「已保存」 | `0.625em` | 8.75 | 10.0 | 11.25 | `text-[0.625em]` |
| **正文**（textarea） | `0.84375em` | 11.8 | 13.5 | 15.2 | `text-[0.84375em]` |
| **待办文字 / 添加待办** | `0.78125em` | 10.9 | 12.5 | 14.1 | `text-[0.78125em]` |
| 待办「＋」号 | `0.75em` | 10.5 | 12.0 | 13.5 | `text-[0.75em]` |
| 删除已完成 / 危险文案 | `0.6875em` | 9.6 | 11.0 | 12.4 | `text-[0.6875em]` |
| 字号 toast | `0.6875em` | 9.6 | 11.0 | 12.4 | `text-[0.6875em]` |

> **注意**：正文 0.84375em 比待办文字 0.78125em **大**。这个层级关系必须保住。
> 当前 Slint 版正文直接用了 `font-px`（1em），比旧版大了 18% —— 这也是"排版乱"的来源之一。

## 2. 图标尺寸（em）

| 图标 | em | sm | md | lg | 说明 |
| --- | --- | --- | --- | --- | --- |
| 折叠箭头 Chevron | `0.875em` | 12.3 | 14.0 | 15.8 | 按钮 `p-2`（8px padding） |
| 图钉 Pin | `0.9375em` | 13.1 | 15.0 | 16.9 | 按钮 `p-[7px]`（7px padding） |
| 齿轮 Gear | `0.9375em` | 13.1 | 15.0 | 16.9 | 按钮 `p-[7px]` |
| checkbox 方框 | `0.9375em` | 13.1 | 15.0 | 16.9 | `rounded-[5px]` |
| checkbox 勾 | `0.5625em` | 7.9 | 9.0 | 10.1 | |
| 删除按钮图标 | `0.75em` | 10.5 | 12.0 | 13.5 | |

## 3. 标题栏（高度固定 40px，唯一常量）

### 3.1 浮动按钮组（图钉 + 齿轮）—— 在卡片**外面**
旧版 DOM 结构（`App.tsx`）：
```jsx
<div className="note-root relative h-full w-full">
  {/* ① 浮动按钮组：绝对定位，在 note-card 之外 */}
  <div style={{height: 40}} className="pointer-events-none absolute right-1 top-0 z-20 flex items-center gap-0.5">
     <button className="...rounded-full p-[7px]"><PinIcon  className="h-[0.9375em] w-[0.9375em]"/></button>
     <button className="...rounded-full p-[7px]"><GearIcon className="h-[0.9375em] w-[0.9375em]"/></button>
  </div>

  {/* ② 卡片本体 */}
  <div className="note-card ... rounded-[18px] border overflow-hidden">
     <TopBar />               {/* ③ 标题栏 */}
     {!collapsed && <>...</>}  {/* ④ 正文 + 分割线 + 待办 */}
  </div>
</div>
```

**为什么按钮在卡片外面**（源码注释原话）：
> 它们绝对定位、不参与卡片内的 flex，便签被拖窄时也不会被挤出去、
> 更不会被卡片的 `overflow-hidden` 裁掉，视觉上就是浮在便签右上角。

Slint 复刻要点：
- 按钮组是 `NoteWindow` 根下、卡片 `Rectangle` **之前**（= 下面一层会盖住，所以要放最后或提高 z）
- Slint 没有 z-index，**声明顺序即层级**：按钮组必须声明在卡片**之后**
- `right: 4px`（`right-1`）、`top: 0`、高度 40px、`gap: 2px`
- 每个按钮 `padding: 7px`、圆形（`border-radius: 999px`）
- 图标 0.9375em

### 3.2 标题栏本体
```
容器：height 40px, padding-left 4px (pl-1), padding-right 72px (pr-[4.5rem]), gap 4px (gap-1),
     display flex, align-items center, user-select none
```
`pr-[4.5rem]` = 72px 是**给浮动按钮组让位**（4px 右距 + 2×(14+7×2)=56px 按钮 ≈ 60px，留 72px 富余）。

标题文字：
- `0.625em`，`font-weight 600`，`letter-spacing 0.14em`，`text-transform uppercase`
- 颜色 `rgb(--note-icon / 0.45)` —— 是**弱化**的，不是正文色
- `flex-1 min-w-0 truncate`（单行省略）

折叠箭头按钮：
- `padding: 8px`（`p-2`），圆形
- 图标 `0.875em`
- 折叠时 `rotate-180`（Slint 里换 path commands）
- 颜色 `icon/0.55`，hover `icon/0.82`

「已保存」提示：`0.625em`，颜色 `icon/0.40`，**折叠态不渲染**，出现 1.4s 后淡出。

## 4. 卡片

- `border-radius: 18px`（**不是 12px**）
- `border-width: 1px`，颜色 `rgb(--note-border / alpha × 0.16)` —— **极淡**
- 底色 `rgb(--note-surface / alpha)`
- 低透明度（<60%）时加内描边：`inset 0 0 0 1px rgb(border / 0.3)` + `inset 0 1px 0 rgb(255 255 255 / 0.06)`
- **旧版没有外阴影**（WebView 里没加 box-shadow 到卡片），不要自己加投影

## 5. 正文区

```
Textarea: padding-left/right 16px (px-4), padding-top 2px (pt-0.5), padding-bottom 4px (pb-1)
        font-size 0.84375em, line-height 1.625 (leading-relaxed)
        min-height 72px
placeholder 颜色：rgb(--note-muted / 0.5)
```

## 6. 正文/待办分割线

```
外容器：height 9px, margin-left/right 12px (mx-3), cursor row-resize
内部线：height 1px, background rgb(--note-border / alpha × 0.11)
hover/拖动：background rgb(--note-accent / 0.75) + box-shadow 0 0 0 1px rgb(accent / 0.28)
```
> 视觉上是"一条 1px 细线"，9px 是热区。当前版画成了实灰粗线，很土。

## 7. 待办区

```
section: padding-top 6px (pt-1.5)
header:  padding-left/right 14px (px-3.5), padding-bottom 4px (pb-1)
  标签「待办」：0.625em, font-weight 600, letter-spacing 0.14em, uppercase, 颜色 icon/0.45
  计数「1/3」：0.625em, normal weight, margin-left 4px, 颜色 icon/0.4
  「清除已完成」：0.6875em, 颜色 icon/0.4, hover 变 danger 色
列表 ul: padding-left/right 6px (px-1.5)
每一行 li: padding-left/right 8px (px-2), padding-top/bottom 3px (py-[3px]),
          gap 8px (gap-2), border-radius 6px (rounded-md), hover 底色 icon/0.09
  checkbox: 0.9375em 见方, border-radius 5px, border 1px rgb(--note-border / alpha × 0.28)
            hover border 变 accent/0.7
            完成态: 背景 accent, 边框透明, 勾颜色 on-accent, 勾尺寸 0.5625em
  文字 input: 0.78125em, line-height 1.375 (leading-snug)
            完成态: 颜色 muted/0.62, 加删除线
  删除按钮: padding 2px (p-0.5), 图标 0.75em, 颜色 icon/0.4,
            **默认 opacity 0，hover 行时才显示**（group-hover:opacity-100）
输入栏 form: padding-left/right 12px (px-3), padding-top 4px (pt-1), padding-bottom 8px (pb-2)
  容器: border-radius 8px (rounded-lg), padding-left/right 8px (px-2), padding-top/bottom 4px (py-1),
        gap 6px (gap-1.5), 底色 rgb(--note-icon / alpha × 0.05),
        focus 时变 rgb(--note-icon / alpha × 0.08)
  「＋」: 0.75em, 颜色 icon/0.4
  输入框: 0.78125em, placeholder 颜色 rgb(--note-muted / 0.5)
```

## 8. 颜色应用规则（透明度阶梯，全部乘 card-alpha）

| 用途 | 颜色表达式 |
| --- | --- |
| 卡片底 | `surface / alpha` |
| 卡片边框 | `border / (alpha × 0.16)` |
| 分割线 | `border / (alpha × 0.11)` |
| 标题 / 标签 | `icon / 0.45` |
| 已保存 / 淡文字 | `icon / 0.40` |
| 图标按钮默认 | `icon / 0.55` |
| 图标按钮 hover | `icon / 0.82` |
| 图钉置顶态 | `icon / 0.82` |
| 设置按钮展开 | `icon / 0.85` + 底 `icon / (alpha × 0.12)` |
| hover 底色 | `icon / (alpha × 0.09)` |
| 弱底（输入栏） | `icon / (alpha × 0.05)` |
| checkbox 边框 | `border / (alpha × 0.28)` |
| 正文文字 | `text / 1.0` |
| 次要文字 | `muted / 0.8` |
| 完成态文字 | `muted / 0.62` |
| placeholder | `muted / 0.5` |
| 强调（勾选/滑块） | `accent / 1.0`，其上一律 `on-accent` |
| 危险 | `danger / 1.0` |

## 9. 配色板（theme.ts 原始值，RGB 通道）

**必须逐值照搬，不许自己调。** 格式 `surface | border | text | muted | icon | accent | onAccent | danger`

```
cream / light:    255 248 214 | 120 53 15  | 41 37 36  | 120 113 108 | 120 53 15  | 245 158 11 | 255 255 255 | 220 38 38
cream / dark:     42 38 34    | 174 148 104| 243 235 221| 185 172 152 | 216 194 156| 224 166 60 | 26 21 14    | 248 113 113
mint / light:     228 243 231 | 6 78 59    | 28 58 44   | 91 122 106  | 16 101 74  | 52 168 124 | 255 255 255 | 220 38 38
mint / dark:      34 48 41    | 127 185 159| 232 244 236| 170 198 184 | 154 211 185| 77 190 146 | 16 28 22    | 248 113 113
rose / light:     251 230 233 | 131 24 67  | 61 31 42   | 138 91 106  | 159 18 57  | 228 99 138 | 255 255 255 | 220 38 38
rose / dark:      51 35 42    | 192 142 158| 247 231 235| 201 169 179 | 226 165 183| 233 122 158| 32 18 23    | 248 113 113
sky / light:      230 240 251 | 30 58 138  | 27 43 64   | 91 110 133  | 29 78 137  | 59 130 196 | 255 255 255 | 220 38 38
sky / dark:       32 43 56    | 129 158 190| 230 239 249| 169 189 211 | 158 196 232| 90 169 230 | 16 26 36    | 248 113 113
sand / light:     245 233 207 | 120 87 30  | 59 50 32   | 124 108 76  | 138 106 36 | 201 154 46 | 255 255 255 | 220 38 38
sand / dark:      50 44 34    | 189 163 118| 243 234 216| 198 183 156 | 217 191 140| 216 172 76 | 28 23 15    | 248 113 113
graphite / light: 236 236 237 | 82 82 91   | 39 39 42   | 98 98 107   | 63 63 70   | 113 113 122| 255 255 255 | 220 38 38
graphite / dark:  38 38 42    | 142 142 152| 236 236 240| 173 173 182 | 198 198 206| 156 163 175| 24 24 27    | 248 113 113
```

## 10. Slint 实现约束（改写时必须遵守）

1. **`Rectangle` 不能写 `%` 宽度**做布局，用 `Layout.preferred-*` 或 stretch
2. 布局的直接子元素**不许写 `width`/`height`**，只能 `preferred-width` / `preferred-height`
3. `length` 互除必须显式 `/ 1px`
4. `Rectangle` 不能旋转（图钉旋转靠换 path commands）
5. **绝对定位**：用 `x:` / `y:` 直接写坐标（不在布局里的元素可以）
6. 组件名、所有 `in property` / `callback` 名字**一个都不能改**（`app.rs` 按名接线）

## 11. 自检清单（改完逐条对）

- [ ] 全文没有 `max(10px, …)` 这种吃掉档差的写法
- [ ] 正文 0.84375em > 待办 0.78125em > 标签 0.625em，层级正确
- [ ] 图钉/齿轮是绝对定位，不在标题栏 HorizontalLayout 里
- [ ] 卡片圆角 18px
- [ ] 分割线是 1px 细线 + 9px 热区，不是粗灰条
- [ ] 待办删除按钮默认不可见，hover 行才出
- [ ] 三档字号切换时，**所有元素等比缩放**（不是只有正文变）
