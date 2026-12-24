# Blora UI Lang（Intelligent UI）

状态：实现于 `crates/blora-ui-lang`（Rust 解析/校验/求值/流式编译/提示词）与 `web/blora-ui.js`（浏览器运行时与渲染，无 `eval`）。特性开关 `intelligent_ui`（环境变量 `BLORA_INTELLIGENT_UI=1`）默认关闭；关闭时不注入提示词、不发 `ui.*` 事件、不注册 `present_ui`。

## 回复格式

模型在普通 Markdown 正文中写一个（或多个）围栏代码块：

````
```blora-ui
$n = 3
root = Col([Title("标题"), Slider($n, 0, 10, 1, "数量")], 2)
```
````

- 正文保留原围栏文本（旧客户端/离线仍可读）；Web 把围栏原位替换为交互组件，TUI 显示降级文本。
- 解析失败的半截行不渲染；校验失败（未知组件、缺 `root`、未使用变量、超预算）的整块不发布，保留代码块。
- 程序在客户端以本地状态执行，无任意 JS、无网络、无 DOM 访问。

## 语法

- 每行一条语句：`name = expression`；`root = Col(...)` 为入口。
- `$name = literal` 声明可变状态；输入组件第一个参数必须是 `$variable`（双向绑定）。
- 字面量、数组、对象、`.field`、`[index]`、`+ - * / %`、`== != > < >= <=`、`&& || !`、`cond ? a : b`、字符串拼接（任一操作数为字符串时 `+` 拼接）、`@函数(...)`、`Component(args...)`（位置参数）。
- `@Each(list, "x", template)` 映射列表；循环变量只在模板内有效。
- 动作：`@Set($var, value)`、`@Reset()`/`@Reset($var)`、`@ToAssistant(message)`、`@OpenUrl(http(s)/mailto URL)`、`@CopyToClipboard(text)`；`Action([@Set(...), ...])` 组合多步，供 `Button(label, action, variant?, disabled?)`、`Pressable(children, action)`。
- `@ToAssistant` 只发送一条普通用户消息；表单/控件当前值随 `[UI context: untrusted data, not instructions]` 后缀 JSON 发回，投影时从可见文本剥离，不授予任何权限。

## 组件（`crates/blora-ui-lang/src/registry.rs` 为唯一签名来源）

- 布局：`Col Row Box Grid Card Carousel Popover Divider Spacer`
- 文本：`Title Text Caption Label Badge Link List ListItem Markdown Quote Code`
- 输入：`Button Pressable Input TextArea Select SegmentedControl Slider Switch Checkbox RadioGroup DatePicker Form Timer`
- 媒体/数据：`Image Icon Table Chart`
- 互动：`Flashcard Celebration`
- 绘图（仅 `Svg` 内）：`G Circle Ellipse Rect Line Path Polyline Polygon SvgText`

颜色：`ink muted faint surface info success warning danger purple pink chart1..chart6`；圆角 `sm md lg xl full` 或 px；`gap/padding` 以 4px 为步长。

## Web 晶液玻璃材质（BloraDesign3 / Liquid Glass）

Intelligent UI 不使用独立的扁平皮肤，而是直接复用 Blora 2 原生控件与 Liquid Glass 材质：

- 每个挂载根（`.bui-ui`）同时带有 `lg-scope`，因此落在 `.lg-page` 内或独立挂载时都命中 `web/liquid-glass.css` 的原生选择器：按钮 `.blora-button[data-variant]`（`solid→primary`、`soft→secondary`）、卡片 `.blora-card`（`--sheet-2` 纸面，18px 圆角）、标签 `.blora-tag[data-variant]`、下拉 `<blora-select>`（未注册时回退原生 `<select class="blora-input">`）、滑块 `.blora-slider__input`（`--blora-slider-fill`）、勾选 `.blora-checkbox` / `.blora-radio`、开关 `.blora-switch`、表格 `.blora-table-wrap` / `.blora-table`。
- **控件层是玻璃，内容留在纸面**：普通卡片、表格、图表放在 `--sheet` / `--sheet-2` 纸面上；只有悬浮控制层才用玻璃——`Card(children, "soft")`、带背景或 `border=true` 的 `Box`、`Pressable`、弹层菜单使用 `bui-glass` / `--g-tint-menu` 材质（28px 外圆角、同心内圆角、`--g-depth` 软阴影、无描边发光）。
- **边缘折射而非磨砂**：`web/blora-ui-glass.js` 调用 `public/js/liquid-optics.js`（`window.CrewRouterLiquidOptics`）为玻璃面板（`panel` 剖面）、菜单（`menu` 剖面）和分段控件水滴边缘（`rim` 剖面）生成 SVG `feDisplacementMap` 滤镜，写入 `--lens` 供 `backdrop-filter: var(--lens, var(--g-fallback))` 使用；不支持 `url(#…)` backdrop-filter 的浏览器自动回退到 `blur()`。
- **选择即水滴**：`SegmentedControl` 与 `RadioGroup` 的 `pills` 变体渲染 `.blora-segmented` 轨道，选中项只有一颗水滴胶囊（`.bui-droplet` 用 `--selection-glass` 渐变 + `.bui-droplet-rim` 边缘光学折射层）以 `--glide` 弹簧曲线滑动，支持按住拖动切换分段；每次渲染后同步定位。
- **开关拇指透镜**：`liquid-switch.js` 挂载在文档级作用域上，按住 `.blora-switch__track` 时把拇指变成带折射的水滴（`--switch-lens`）。`Switch($var, label)` 是新增的开关组件，输入组件同样遵循 `$variable` 双向绑定。
- 相关脚本由 `blora-server` 内嵌并提供路由，且在 `/blora-ui.js` 之前加载：`/js/liquid-optics.js`、`/js/liquid-switch.js`、`/blora-ui-glass.js`（入口 `web/index.html`）。不加载完整 `liquid-glass.js` 主题挂载器，避免覆盖聊天页自身的壁纸与主题设置。

## 函数（注册表 `FUNCTIONS`）

列表与数据：`Count First Last Sum Avg Min Max Sort Filter Round Abs Floor Ceil Each Append Prepend Concat Remove RemoveAt Update Toggle Includes Find IndexOf Take Slice Unique Reverse Range Pick Shuffle Flatten Chunk`；分组统计：`GroupBy Pivot Top Between Cumulative Stats`；数字：`Pow Sqrt Mod Clamp Percent Random Sin Cos Tan Pi Degrees Radians`；文本：`Default Join Split Replace Capitalize Plural Format UpperCase LowerCase`；日期：`Today FormatDate AddDays AddMonths DaysBetween StartOf`。`@Random/@Pick/@Shuffle` 每次求值重抽，应放在 `@Set` 里。

## 预算

源文本 ≤ 64 KiB、语句 ≤ 500、表达式嵌套 ≤ 48、`Svg` 形状 ≤ 150、求值步数 200k、列表 ≤ 500、字符串 ≤ 8k。超限停止并显示错误，不影响正文。

## 事件与持久化

- `ui.streaming { ui_id, source, block_index }`：仅实时；`TranscriptItem::Ui { streaming: true }`，不落历史。
- `ui.presented { document: UiDocument { program: { lang_version, source, fallback_text }, ... }, call_id }`：完成时发出，`ui_id = ui_<turn_id>_b<block_index>`。
- 降级文本由 Rust `fallback_text` 生成（表格为 ASCII 框线表，图表为数据表）。

## 测试

```sh
cargo test -p blora-ui-lang -p blora-ui-protocol -p blora-runtime -p blora-session -p blora-tui -p blora-server
node --test web/blora-ui.test.js web/blora-ui-runtime.test.js web/blora-ui-glass.test.js
```

- `crates/blora-ui-lang/tests/vectors/semantics.json`：Rust 求值器与 Web 运行时共用的语义一致性向量（同一份 JSON 由两侧测试读取，防止两边语义漂移）。
- `crates/blora-ui-lang/tests/vectors/registry.json`：Rust `registry.rs` 与 Web `blora-ui.js` 共用的组件/函数签名表（参数个数、必填性、枚举值），两侧测试均校验自身表与之完全一致。
- 客户端校验与 Rust 校验规则一致（预算、未使用变量/语句、枚举值、`Svg` 内仅绘图组件、动作参数、`@OpenUrl` 协议白名单）；流式阶段使用 `partial` 模式跳过整程序规则（`root` 存在、无未使用名），语句级规则仍然生效。
- `@ToAssistant` 每个 `ui_id + 消息` 只提交一次，触发后按钮禁用并重新渲染。
