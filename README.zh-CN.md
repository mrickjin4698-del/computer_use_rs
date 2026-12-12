# Alice Computer Use

[English](README.md) | [简体中文](README.zh-CN.md)

一个使用 Rust 编写、面向 Windows 和 macOS 的安全优先、模型无关的计算机操作运行时。

本项目可以捕获桌面画面、在平台后端支持时读取原生 UI 元素、执行语义操作或像素操作，
并在智能体与原生输入注入之间提供策略和审批 Broker。它既可以通过 Rust API 嵌入应用，
也可以作为长期运行的 Sidecar 或本地 MCP Server 使用。

> 当前状态：实验性。1.0 版本之前，协议和公开 Rust API 可能发生变化。

## 设计目标

- 将原生桌面访问能力隔离在模型宿主进程之外。
- 优先执行 UI Automation 语义操作，而不是坐标点击。
- 将元素引用绑定到观测代次，拒绝过期操作。
- 将密码输入框、高权限窗口、安全桌面和用户操作干扰视为明确的安全边界。
- 输入分发前必须经过宿主拥有的租约和审批策略。
- 截图和审计证据必须有容量限制，并且默认不保留。

## Workspace 结构

| Crate | 用途 |
| --- | --- |
| `alice-computer-use-core` | 共享领域类型、观测结果、操作、能力声明和错误类型 |
| `alice-computer-use-runtime` | 原生显示器截图、窗口检查和输入执行 |
| `alice-computer-use-sidecar-protocol` | Sidecar 使用的长度分帧 JSON RPC 协议 |
| `alice-computer-use-sidecar-client` | 宿主侧进程和会话客户端 |
| `alice-computer-use-broker` | 租约、策略、审批、干扰检测、审计和幂等分发 |
| `alice-computer-browser` | 隔离的 Chromium 进程、CDP 通信、标签页及页面控件引用 |
| `alice-computer-files` | 浏览器与桌面共用的文件目录授权、私有副本和会话限额 |
| `alice-computer` | 长期运行的原生 Sidecar 可执行程序 |
| `alice-computer-mcp` | 对外提供 Broker 工具的本地 stdio MCP Server |

本仓库有意排除了原应用的 Tauri 适配层以及特定智能体的提示词和工具集成。
接入方需要自行实现审批界面、生命周期管理和策略配置。

## 平台支持

原生运行时支持 Windows 10/11 和 macOS。macOS 支持显示器枚举、逐显示器和跨显示器
虚拟桌面 PNG 截图、窗口元数据、后台优先的 AX/PID 输入、Accessibility 窗口激活，
以及 CoreGraphics 输入活动监控。macOS 上的 AXUIElement 现已支持有界语义观测，以及
聚焦、调用、值设置、切换、选择、展开/折叠和范围值操作；没有可移植实现的滚动到可见
位置操作仍会明确报告为能力缺口。

Windows 可通过 UI Automation 操作另一个进程的非前台窗口，并通过 Windows Graphics Capture
单独截取目标窗口。若要保留自己的鼠标和键盘，请显式选择 `background_only`。
详见 [Windows 后台控制与验收](docs/windows-background.md)。

在 macOS 上，发布版可以额外打包 Swift 原生 helper。它使用稳定的
`com.alice.computer.native` App 身份和 designated requirement 管理 TCC，并使用
ScreenCaptureKit 截图；Rust 仍负责 Broker、安全策略、坐标契约、帧缓存和
CoreGraphics 输入：

```text
cargo build --release -p alice-computer -p alice-computer-mcp
sh scripts/build-macos-native-app.sh release
```

helper 会自动从发布版程序旁边发现。第一次截取显示器未获授权时，它会请求“屏幕录制”，
如果 macOS 没有弹出标准对话框则打开对应的系统设置页。请授权名为
`Alice Computer Native` 的条目。如果之前已经添加过旧的 ad-hoc
`AliceComputerNative`，切换到稳定 requirement 后需要先移除再重新添加一次；没有
app 包的部署会继续使用 CoreGraphics 回退路径。

单窗口截图只检查已有的录屏授权，缺少权限时直接失败，避免打开系统设置。
未使用 helper 时，录屏权限由 Sidecar 所在进程持有。macOS 还需为输入开启
“辅助功能”权限，为 Broker 的用户活动监控开启“输入监控”权限。输入活动监控不可用时，
Broker 会拒绝有副作用的操作，但仍允许观测。

## 构建与测试

安装当前稳定版 Rust 工具链，然后运行：

```text
cargo build --workspace
cargo test --workspace
```

常规测试包含使用模拟 Sidecar 的 stdio 集成测试 `capture_stdio`，不会向真实应用发送输入。
仓库中的交互式验收 fixture 属于 examples，不会被常规测试命令构建；请在对应平台上
使用 `cargo run --features interactive-e2e --example ...` 手动运行具体 fixture。

构建发布版 Sidecar 和 MCP Server：

```text
cargo build --release -p alice-computer -p alice-computer-mcp
```

生成的程序位于 `target/release/`。

## Python 和 TypeScript SDK

[Python 3.9+](sdk/python/README.md) 和 [Node.js 20+](sdk/typescript/README.md)
客户端复用一个本地 MCP 进程，运行时均无第三方依赖。先构建上面的发布版程序。
在仓库根目录执行 `python3 -m pip install ./sdk/python` 后，可直接读取窗口和显示器数量。

```python
from alice_computer import Computer

with Computer() as computer:
    view = computer.observe(display_metadata=True)
    print(len(view.data["windows"]), len(view.data["display"]))
```

使用 TypeScript 时，在仓库根目录执行 `npm --prefix sdk/typescript ci --ignore-scripts` 和
`npm --prefix sdk/typescript run build`。两个 SDK 都用 `data`、`png` 和 `capture_id`
返回结果。请求超时后会关闭会话。操作结果不确定时请重新观测，避免直接重试。

安装 Node.js 开发依赖后，运行 `python3 scripts/test-sdks.py`，通过真实 MCP 和模拟
Sidecar 检查两种客户端。macOS 可另行运行 `python3 scripts/test-macos-ax.py`，需要
已解锁、空闲的桌面、Swift、辅助功能及输入监控权限。脚本会创建两个同名窗口，仅调用
右侧测试按钮，检查前台应用、光标和两个窗口的状态，然后退出。该测试不截图。

构建发布版和 Swift helper 并授予录屏权限后，可运行以下两项验收。脚本只截取和操作
各自创建的测试窗口。测试期间请保持桌面空闲，脚本会核对前台应用和真实光标位置。

- `python3 scripts/test-macos-window.py` 检查两个同名窗口完全重叠时的图像、移动后旧图失效、下层按钮回调和操作后的窗口图像。
- `python3 scripts/test-macos-gestures.py` 检查右键菜单回调、横纵滑块读写、两轴滚动条的双向调整，以及跨控件拒绝和不确定结果不重放。

在空闲且已解锁的桌面上，运行 `sh scripts/build-macos-native-app.sh release` 和
`python3 scripts/test-macos-files.py` 可验证后台文件投递。脚本会创建两个测试进程，
核对副本内容、接收回调、临时文件清理、前台应用、光标位置和普通剪贴板变更计数。
另加 `--include-open` 可测试应用级打开，测试应用可能变成前台。脚本会区分后台打开成功和
接收方变成前台导致的结果未知，并核对打开次数。

要验证真人操作与后台动作能否并行，可在已有辅助功能和输入监控权限的终端运行
`python3 scripts/test-macos-concurrency.py --run`。点击蓝色测试区域，看到「测试中」后，
在里面反复轻按 A 并滚动或点击，持续约 10 秒。看到结束提示后停止输入，再关闭窗口。
脚本核对硬件事件归属、前台窗口和另一个进程的 12 次后台按钮回调。
测试只统计事件，不记录输入内容，不截图或模拟键鼠。

## 浏览器原生控制

本项目借鉴了 [Cua Driver 的浏览器操作流程](https://cua.ai/docs/cua-driver/guides/browsers)。
Rust 通过 Chrome DevTools Protocol（CDP）直接控制 Chromium。纯浏览器操作无需桌面 Sidecar、
系统截图、真实鼠标或键盘。只有显式使用桌面协同时才需要原生窗口及 Sidecar。
每条 MCP 连接一次可绑定一个浏览器，默认启动新的临时无头实例。

仅使用浏览器时，构建 `cargo build --locked --release -p alice-computer-mcp` 即可。
程序会在常见安装目录查找 Chrome、Edge、Chromium 和 Brave。也可在启动前将
`ALICE_COMPUTER_BROWSER_PATH` 设为浏览器可执行文件的绝对路径。
macOS 请指向 `.app/Contents/MacOS/` 下的程序。模型不能传入启动参数、调试地址或用户目录。

安装上面的 Python SDK 后，以下示例在独立标签页打开公开示例网站并查找链接。

```python
from alice_computer import Computer

with Computer() as computer:
    ready = computer.browser_prepare(allow_launch=True).data
    page = {"target_id": ready["target_id"], "tab_id": ready["tab_id"]}
    try:
        computer.browser_navigate(**page, url="https://example.org/")
        view = computer.get_browser_state(**page, query="link", wait_ms=2000)
        print(view.data["snapshot"]["outline"])
    finally:
        computer.browser_close(target_id=ready["target_id"])
```

| MCP 工具 | 用法 |
| --- | --- |
| `browser_prepare` | 选择浏览器模式，获取 `target_id`、初始 `tab_id`、标签页列表和 `lifecycle`。 |
| `browser_reconnect` | 用原 `target_id` 显式重连仍在运行的浏览器，取得新目标和标签页 ID。重新读取页面后才能取得控件引用。 |
| `browser_events` | 对一个或全部标签页启动监听、按游标读取事件或停止。可选 HTTP(S) 请求元数据。 |
| `browser_desktop` | 用 `inspect` 查找可见隔离实例的原生窗口，用 `activate` 显式选中标签页。 |
| `get_browser_state` | 只传 `target_id` 获取标签页列表。加上 `tab_id` 获取页面大纲、可操作的 `refs`、只读的 `content_refs` 和遍历范围 `coverage`。可用 `include_screenshot=true` 获取整个标签页视口 PNG。 |
| `browser_navigate` | 指定标签页和不含用户名密码的 HTTP(S) 网址。导航使旧引用失效。 |
| `browser_click`、`browser_type` | 传入目标、标签页和最新的 `ref`。输入还需要 `text`，可用 `replace=true` 替换已有内容。默认 `mode=insert_text` 支持 Unicode，`mode=keystrokes` 逐键发送 1 至 256 个可打印 ASCII 字符。 |
| `browser_press_key` | 指定支持 `press_key` 的控件和一个 `key`。支持 Enter、Tab、Shift+Tab、Escape、Backspace、Delete、四个方向键、Home、End 和 Space。 |
| `browser_pointer` | `kind` 支持 `hover`、`right_click`、`double_click`、`scroll`、`drag`。滚动量使用 CSS 像素，至少一个轴非零。文档引用仅用于滚动。 |
| `browser_dialog` | 指定目标和标签页，传入 `action=inspect` 查看 `dialog`，无弹窗时返回 null。用当前 `dialog_id` 执行 `accept` 或 `dismiss`。只有接受输入框时可传入 `prompt_text`，上限 4096 个 UTF-8 字节。 |
| `browser_set_input_files` | 用具有 `upload` 操作的 `ref` 和 `files` 选择文件。返回文件数，页面可立即读取所选内容。 |
| `browser_drop_files` | 将 `files` 中获准的文件副本拖入主文档内具有 `drop_files` 操作的 `ref`。返回派发的文件数，需检查网页是否接收。 |
| `browser_download` | 用具有 `download` 操作的 `ref` 和 `destination_root` 保存文件，返回生成的文件名 `download_id` 和字节数 `bytes`。 |
| `browser_tab`、`browser_close` | `action=new` 新建空白标签页，`action=close` 配合 `tab_id` 关闭单页。`browser_close` 结束当前绑定。 |

### 浏览器复用

在启动 MCP 前，由宿主设置所需的环境变量。工具调用不能自行开放目录或指定调试端点。

| `browser_prepare` 的 `profile` | `allow_launch` | 关闭绑定或 MCP 连接时 |
| --- | --- | --- |
| 省略或 `{"mode":"isolated_new"}` | `true` | 退出浏览器并删除临时配置 |
| `{"mode":"isolated_named","name":"research"}` | `true` | 退出浏览器并保留命名配置，可跨会话复用网站状态 |
| `{"mode":"existing"}` | `false` | 断开连接，保留宿主原有的浏览器进程及标签页 |

命名模式要求 `ALICE_COMPUTER_BROWSER_PROFILE_ROOT` 指向已存在的私有绝对目录。
Unix 上要求当前用户拥有该目录且其他用户无权访问，例如权限 `0700`。Windows 上请配置私有 ACL。
名称长 1 至 48 个字符，以 ASCII 字母或数字开头，还可包含 `-`、`_`。同名配置一次只能启动一个实例。
Cookie 和网站本地存储可能保留，登录是否仍有效由网站决定。每次重新绑定都要重新取得标签页和控件引用。

已有实例模式要求宿主通过 `ALICE_COMPUTER_BROWSER_WS_ENDPOINT` 指定专用测试浏览器的
`ws://127.0.0.1:<port>/devtools/browser/<uuid>` 端点。驱动不会搜索个人浏览器或开启调试。
此授权可操作实例内的多个标签页。请先根据返回的 `tabs` 选定目标，初始 `tab_id` 不代表前台标签页。

若 **MCP 连接仍在而 CDP 连接中断**，用原 `target_id` 调用 `browser_reconnect`。
驱动只重连最初绑定的调试端点，不会启动新进程或重放之前的操作。成功后所有旧 ID、引用和游标失效。
从新的标签页列表确认目标并重新观察页面，尤其是上次操作返回 `outcome_unknown=true` 时。
正在处理的对话框需先解决。浏览器进程退出、端点变更或 MCP 进程退出后需重新建立会话。

### 多标签页与网络事件

每个隔离实例同时支持一个订阅。先用 `action="start"` 开启，指定 `tab_id` 只监听该页，
省略则包含后续新开的标签页。默认记录打开、标题或网址变化、关闭事件
（`tab_opened`、`tab_changed`、`tab_closed`）。`network=true` 额外记录
`request`、`response`、`finished`、`failed`，用 `request_id` 串联同一请求。
HTTP 404 也可能正常传输完毕，应结合 `status` 和 `kind` 判断。

以下示例在上述浏览器会话中监听一次导航，`page` 包含目标和标签页 ID。

```python
target = page["target_id"]
stream = computer.browser_events(target_id=target, action="start", network=True).data
try:
    computer.browser_navigate(**page, url="https://example.org/")
    after = stream["next_after"]
    while True:
        batch = computer.browser_events(target_id=target, action="read", after=after, wait_ms=1000).data
        if batch["dropped"] or batch["tabs_truncated"] or batch["network_partial"]:
            print("事件记录可能不完整")
        for event in batch["events"]:
            print(event["tab_id"], event["kind"], event.get("request_id"), event.get("status"))
        after = batch["next_after"]
        if not batch["has_more"]:
            break
finally:
    computer.browser_events(target_id=target, action="stop")
```

- 最近 512 条事件可重复读取。每次默认取 64 条，`limit` 为 1 至 256。下一次读取传入
  `after=next_after`。若游标过旧，`dropped` 给出漏读条数。停止或重连会清空订阅。
- `wait_ms` 默认 0，最长 10000 毫秒。长轮询会占用当前 MCP 连接。检查 `timed_out`。
  `has_more=false` 仅表示已读完现有队列，后续请求仍可能继续产生事件。
- 请求仅返回来源、方法、资源类型等元数据。若浏览器提供，还会返回状态码、磁盘缓存标记
  `from_disk_cache`、耗时 `duration_ms` 和传输字节数 `encoded_bytes`。
  不记录路径、查询串、请求头或正文。新标签页开始监听前的首批请求可能遗漏。
  检查 `tabs_truncated` 和 `network_partial` 了解已知的覆盖缺口。已有实例模式不开放订阅。

### 浏览器与桌面协同

要操作浏览器原生界面，先构建两个程序并在启动 MCP 前由宿主设置
`ALICE_COMPUTER_BROWSER_DESKTOP=1`，再用 `browser_prepare(allow_launch=True, headless=False)`
创建可见隔离实例。默认仍为无头。已有实例不接受 `headless`，也不能使用桌面协同。

1. 用 `browser_desktop(**page, action="inspect")` 查找原生窗口。显式调用 `activate`
   可以选中指定标签页，可能改变桌面前台。分别检查 `tab_visible` 和 `active`。
2. 向 `computer_use` 同时传入 `window_id`、`browser_target_id` 和 `browser_tab_id`。
   每次输入前检查进程、窗口和标签页，拒绝全局切换快捷键。指针坐标来自桌面截图，
   所有拖动路径点都要落在窗口内。桌面输入权限、租约和执行模式仍然生效。
3. 选中标签页或尝试原生操作后，用 `get_browser_state` 重新获取引用并核对效果。
   窗口不明确或标签页已隐藏时应重新观察。不要自动重放已分发的操作。

完整示例见 [Python SDK](sdk/python/README.md#use-native-input-in-a-visible-browser)
和 [TypeScript SDK](sdk/typescript/README.md)。在空闲交互桌面执行
`python3 scripts/test-browser.py --desktop` 可用独立可见测试窗口验证原生输入。
该测试会切换标签页并输入测试文本。macOS 需要辅助功能权限。

### 文件传输

临时和命名隔离模式可独立授权以下三个目录，已有实例模式不开放文件传输工具。

- `ALICE_COMPUTER_BROWSER_UPLOAD_ROOT` 指向可供文件选择控件读取的目录。多文件要求控件支持 `multiple`。
- `ALICE_COMPUTER_BROWSER_DROP_ROOT` 指定允许拖入网页的文件所在目录。目标需位于主文档或其开放的 Shadow DOM，声明 `ondrop`、`ondragover` 或 `aria-dropeffect="copy"`。页面需在 `dragover` 中调用 `preventDefault()`，并允许 `copy`。驱动等待目标稳定，逐阶段复查命中节点、位置和遮挡。目标拒收、移动或被替换时中止，已开始派发的动作不自动重放。
- `ALICE_COMPUTER_BROWSER_DOWNLOAD_ROOT` 指向允许保存的目录。`destination_root` 必须是该目录或已存在的子目录的绝对路径。仅支持主文档内同源的 `a[download]`，单个文件最多 32 MiB。若跳转后的地址与目标不一致，驱动不会交付文件。使用生成的 `download_id` 定位结果，驱动不会按网站建议的文件名覆盖已有文件。

选择或拖入文件时，每次传入 1 至 32 个普通文件的绝对路径。两种操作在每个浏览器会话内
合计最多暂存 128 个文件、64 MiB。中断后结果未知的传输也计入额度。
页面可立即读取文件，操作前请核对网站和文件内容。
文件选择、拖入、下载和命名配置请使用独立的私有目录。参考 [Python 示例](sdk/python/README.md) 和 [TypeScript 示例](sdk/typescript/README.md)。

### 快照与操作

只选用 `actions` 包含所需操作的唯一控件。每次重新获取该标签页的快照或尝试输入后，
都应重新获取引用。控件被替换、遮挡或跨标签页时，驱动会拒绝操作。若目标在视口外，
先取未筛选快照中的 `document` 引用，滚动后重新观测。
`effect=dispatched` 只表示已分发，请重新读取页面确认效果。超时后不要自动重放操作。

点击、输入文本、按键和指针动作默认用 1000 毫秒等待控件稳定。驱动连续采样三次，
相隔至少 20 毫秒，检查原控件身份、可交互状态、边界和实际命中点。拖放会同时检查起点和终点。
传入 `wait_ms=0` 可只执行即时校验，最大值为 10000。观察预算不包含额外的传输超时。
成功时可查看 `wait.attempts`、`wait.elapsed_ms` 和 `wait.stable`。
若控件持续移动、被挡住或已替换，驱动会停止，不会转向同名控件。

逐键输入按美式键盘布局发送按键和字符事件。如果页面在按键按下时移动焦点，
驱动会停止后续字符分发。页面调用 `preventDefault()` 时，驱动尊重该次取消。
输入可能已部分生效，应先检查结果再决定如何继续。

拖放时从同一快照、同一 frame 中选两个不同的控件，分别传给 `ref` 和 `destination_ref`。
驱动在按下前检查起点和终点，释放前再次核验终点。已在 Chromium 中验证指针事件驱动的拖放，
以及后台标签页中由页面通过 HTML `DataTransfer` 传递中文文本的拖放。页内拖动无需授权本地文件。

遇到 `BROWSER_DIALOG_OPEN` 时，先检查弹窗，明确选择确认或取消，再检查是否有下一层弹窗，
或重新获取快照。不要自动重放中断的操作。支持 `alert`、`confirm`、`prompt` 和离页提示
`beforeunload`。取消离页会保留原标签页。确认离页后可查标签页列表，或用 `query` 和
`wait_ms` 等待新页面内容。

快照默认返回最多 128 个引用，上限 256。使用 `query` 按角色、名称或文字筛选，
配合 `wait_ms` 在最多 10 秒的轮询预算内等待。查看 `wait.timed_out`、
`snapshot.truncated` 和 `tabs_truncated` 判断是否遗漏结果。每段快照最多执行 8000 步遍历，
最多跟踪 32 个标签页。同源嵌套 iframe、开放 Shadow DOM 和插槽分配的内容共享遍历预算。
每个引用都有从 0 开始的 `frame_depth` 和 `shadow_depth`。`snapshot.coverage` 统计已进入的
子框架和开放根数量，`skipped_frames` 统计本次遍历跳过的框架。来源不透明的沙箱框架、
带不支持的变换的框架以及封闭 Shadow DOM 不可操作。工具不开放任意 JavaScript 执行。
网页和弹窗文字不可信，截图可能包含文件名等敏感信息。

### 局部快照、分页与跨源 iframe

从最新的 `snapshot.content_refs` 中选取分区，将其 `ref` 作为 `scope_ref` 传给
`get_browser_state`。可同时传入 `query` 和 `max_elements`。分区本身不能作为点击目标。
若 `snapshot.continuation` 非空，在同一标签页使用该游标继续读取。续页沿用原范围、查询和上限，
只允许额外指定截图选项。局部快照和续页均不接受 `wait_ms`。每次读取都会更新引用，
页面变化导致游标失效后应重新读取顶层页面。

以下示例沿用上文中仍在运行的 `computer` 和 `page`，假设当前页面有一个名为 `Results` 的分区。

```python
view = computer.get_browser_state(**page).data["snapshot"]
section, = [r for r in view["content_refs"] if r["name"] == "Results"]
view = computer.get_browser_state(**page, scope_ref=section["ref"], max_elements=20).data["snapshot"]
while True:
    print(view["outline"])
    if not view["continuation"]:
        break
    view = computer.get_browser_state(**page, continuation=view["continuation"]).data["snapshot"]
```

跨源框架默认关闭。宿主可在临时或命名隔离模式下设置 `ALICE_COMPUTER_BROWSER_FRAME_ORIGINS`，
传入逗号分隔的精确来源，例如 `https://editor.example.org,https://preview.example.org:8443`。
核对 `role=iframe` 的只读引用及其 `origin`，再用 `scope_ref` 显式进入。驱动复核实际加载的来源，
并在快照中返回 `frame_origin`。一次只跨一层来源边界。跨源快照不提供文件传输，
截图始终覆盖整个标签页视口。省略 `scope_ref` 和 `continuation` 可返回顶层。

运行 `python3 scripts/test-browser.py` 可使用本地测试页验收短暂弹窗、多标签事件、网络元数据、
动画与遮挡等待、可信输入、
滚动、截图、异步等待、跨源框架、按键、分区分页、拖放、对话框、过期引用拒绝、命名配置复用、
文件传输，以及丢失点击回执后的显式重连。
脚本需要可用的 Chromium 和发布版 MCP。它只连接脚本自己创建的测试实例。
`ALICE_COMPUTER_MCP_REQUIRE_APPROVAL=1` 会阻止自动启动和操作浏览器。
正常关闭浏览器或 MCP 连接会清理临时配置，强制终止进程可能遗留浏览器和临时文件。

## MCP Server

先构建两个可执行程序，然后运行：

```text
target/release/alice-computer-mcp --sidecar target/release/alice-computer
```

MCP Server 通过 stdio 通信。标准输出必须仅用于协议帧，诊断信息会写入标准错误。
单条请求上限为 4 MiB。工具参数放在 `params.arguments` 中，未声明的参数会被拒绝。
请同时更新 Sidecar 和 MCP 程序，确保二者都支持 `display.topology`。

MCP Adapter 和 Sidecar 会惰性启动原生桌面运行时。显示器暂不可用时，健康检查会返回结构化错误，
唤醒后可在不重启 MCP stdio 进程的情况下重试。健康检查通过后，截图和输入仍各自需要系统授权。
只包含 `wait` 的 `computer_use` 批次不会启动桌面 session，也不会枚举窗口。

Server 提供桌面观测和操作工具。需要兼容 Codex/Computer Use 动作循环时，使用
`computer_use`：传入一个 `actions` 数组，动作类型包括 `click`、`double_click`、
`scroll`、`type`、`wait`、`keypress`、`drag`、`move` 和 `screenshot`。坐标是当前
截图中的像素坐标。默认情况下，指针动作和显式 `screenshot` 动作会返回图像，
纯键盘和文本批次只返回紧凑的动作结果。可以设置 `include_screenshot=true` 或 `false`
来强制返回或禁用图像。

### 筛选并等待控件

`computer_observe` 默认只枚举窗口。传入 `{"display_metadata":true}` 可同时获取
`display` 和 `display_topology`，全程不捕获画面。可用当前窗口 ID 查询具体控件。

```json
{"window_id":"<window_id>","semantic":true,"compact":true,"query":{"text":"保存","actionable_only":true},"wait_ms":1500}
```

- `query` 的条件需同时满足。`role` 按平台角色名完整匹配，如 macOS 的 `AXButton`。
  `text` 匹配名称、文本摘要或值摘要中的子串。两者均忽略大小写。
  `actionable_only` 只保留启用、在屏幕内、可聚焦或支持语义操作的控件。
- 默认只读取一次。指定 `wait_ms`（0 到 10000）后，在预算内每隔约 100 毫秒重新查询，
  有匹配即返回。已发出的原生读取可能超出预算。检查 `query.matched_count`、
  `query.scanned_count`、`query.timed_out` 和 `truncated`。树被截断时，零匹配无法证明控件不存在。
- `compact` 省略控件的空值、子节点列表和为假的能力标志，保留状态、边界和父节点引用。
  筛选后的列表可能不含父节点。取 `semantic.elements[i].id` 作为 `element_id`，
  只使用最新一代引用。`computer_validate` 同时收到窗口和控件 ID 时会核对归属。

### 用观测结果执行下一步

这条流程参考 [Cua Driver 的观测与操作模型](https://cua.ai/docs/cua-driver/concepts/how-cua-driver-works)，
保留 Alice 的 MCP 工具名和 Broker。先用 `computer_observe` 传入 `{}` 取得窗口 ID，
再将选定窗口的 ID 填入下一次 `computer_observe` 的参数。

```json
{"window_id":"<window_id>","semantic":true,"include_screenshot":true}
```

默认返回该窗口的语义树和**整个主显示器**的 PNG。两者按顺序读取，期间界面可能变化。
默认的 `screenshot_scope="display"` 可能包含其他窗口。只需语义信息时省略 `include_screenshot`。
单独设置 `screenshot_metadata=true` 可获取帧尺寸和坐标信息，省去 PNG 编码和传输。

在 macOS 和支持单窗口捕获的 Windows 上，若只需要目标窗口的内容，可指定 `screenshot_scope="window"`。例如

```json
{"window_id":"<window_id>","semantic":true,"screenshot_scope":"window","include_screenshot":true}
```

只要图像时，调用 `computer_screenshot` 并传入 `{"window_id":"<window_id>"}`，不要同时指定
`screen_id`。元数据中的 `capture_scope` 为 `window`，`capture_window_id` 标明源窗口。
窗口必须仍在当前桌面的窗口列表内，允许被其他窗口完全遮挡。无法独立截图时直接报错。
PNG 包含窗口自身的标题栏和内容。语义边界为桌面坐标，转换到图像内的像素时，每个轴使用
`(桌面坐标 - desktop_origin) × pixel_to_desktop_scale`。

优先将语义树中的控件 ID 作为 `element_id` 传给 `computer_execute`。需要按图操作时，取出
`structuredContent.screenshot.capture_id`，传给下一次 `computer_use`。下面的 macOS 示例
使用截图像素坐标移动虚拟光标。请用当前返回的引用和坐标替换示例值。

```json
{"capture_id":"<capture_id>","execution_mode":"background_only","actions":[{"type":"move","x":120,"y":80}]}
```

- `capture_id` 绑定最新返回的图片及其 `capture_window_id`。从截图开始计时，60 秒内
  可供一个指针动作使用一次。后续输入会使旧引用失效。目标或前台变化、帧被逐出、显示器变化、
  会话重启或用户干扰均可能导致拒绝。收到 `STALE_CAPTURE` 后重新观测。窗口内部内容仍可能自行更新。
- 单窗口图像的 `capture_id` 强制使用 `background_only`，拒绝 `takeover_only` 和不匹配的
  `window_id`。默认的操作后截图仍只取源窗口。省略 `capture_id` 时，单独传入 `window_id`
  不会把坐标切换到窗口内部。Windows 严格后台指针操作要求提供单窗口截图引用。
  在 macOS 上，若同一应用的另一个窗口挡住目标，左键单击只在目标窗口下能
  唯一定位一个可用的直接子按钮时执行。复杂控件优先使用 `element_id`。
- 用 `computer_screenshot` 的 `screen_id` 选择其他显示器，引用位于 `structuredContent.metadata.capture_id`。
  坐标沿用该显示器的原始帧，结果截图也来自该显示器。没有可绑定窗口时只返回图像和元数据。
  省略 `capture_id` 时，指针批次仍会重新捕获主显示器。诊断字段 `frame_id` 不可代替 `capture_id`。
- `computer_use` 先检查整批动作的参数和坐标，最多接受 64 个动作。批次没有回滚机制。
  执行中途或最后截图失败时，检查 `structuredContent.actions` 中已执行的步骤。
  `performed` 表示操作已发出。若 `verified=false` 或结果未知，重新观测目标状态，避免重复执行。

### 后台模式与审批

| `execution_mode` | 行为 |
| --- | --- |
| `background_preferred`（默认） | macOS 优先通过 AX、PID 和虚拟光标操作，明确不支持时允许前台接管。Windows 沿用前台执行。 |
| `background_only` | macOS 和 Windows 均禁止驱动激活窗口、使用全局输入或接管真实光标。全局快捷键、跨控件拖放等缺少后台路径的操作返回 `BACKGROUND_UNAVAILABLE`。 |
| `takeover_only` | 使用原有前台路径。 |

Windows 后台支持调用、切换、选择、展开与折叠、设置文本和范围值、滚动到可见位置。
优先用新观测的控件 ID，写文本用 `set_value`。单窗口截图还支持移动虚拟光标、左键单击
可识别控件、两点拖动滑块和单轴滚动。虚拟光标只在返回的图像上显示，不触发悬停。
应用仍可能自行弹窗或激活窗口。打开和投递文件都需要接收应用集成
[WindowsFileReceiver](docs/windows-background.md)。

普通键盘和文本输入在 macOS 上绑定到已观测的进程，指针操作绑定到窗口。
在允许全局输入的模式下，`⌘Tab`、`⌘Space` 等快捷键可能切换前台，后续动作会重新绑定。
后台模式约束驱动的分发方式，应用自身仍可能弹窗或切换焦点。权限错误、过期坐标及结果不确定的
后台操作不会自动转为前台重试。
若同一应用的多个窗口无法唯一匹配，或者控件已被替换，macOS 会拒绝操作。
AX 写入超时会使旧控件引用失效，需要重新观测以确认实际结果。

- 单次右键要求控件公开 `AXShowMenu`。成功表示已派发请求，菜单是否显示需另行确认。
- 两点左键拖动支持同一可写的横向或纵向 `AXSlider`、`AXScrollBar`。从当前滑块位置开始，
  滚动条还要求命中滑块本体和同一滚动条的翻页区域。驱动只写一次 `AXValue` 并回读，
  回读不符会标记结果未知。自由绘制没有严格后台路径。传递文件请使用下方的独立接口。
- 严格后台动作可与另一个前台应用的键鼠操作并行。仅在监控能把相关硬件事件全部归属到
  同一个前台进程、前台和目标窗口身份及位置均稳定时放行。进程级键盘输入还要求目标进程
  只有一个可见窗口。无法确认归属时沿用干扰拦截，派发后发现冲突应重新观察，避免重放。

`computer_health` 报告输入监控、审批配置和平台后台支持。`window_capture_supported` 表示
后端提供单窗口截图接口，录屏权限仍需单独授予。stdio 没有审批恢复界面，`computer_use` 和 `computer_execute` 默认使用
Autonomous。启动前设置 `ALICE_COMPUTER_MCP_REQUIRE_APPROVAL=1` 会使两者都使用 Conservative，
需要审批的操作会以 `APPROVAL_REQUIRED` 停止。两种配置均保留 Broker 的租约、目标安全和干扰检查。
只接入可信本地 Agent，登录、支付、删除等操作仍应保留人工确认。

在 macOS 上，`DisplayPhysical` 缩放使用当前显示模式的真实像素尺寸；每个截图帧另外报告
其实际图像 backing scale。这样 Retina 或降采样显示器在截图像素与 Quartz 桌面坐标之间转换时
保持一致。

### macOS 后台文件投递

在启动 MCP 前，将 `ALICE_COMPUTER_DESKTOP_FILE_ROOT` 设为只含获准文件的私有目录。
这项授权与浏览器的文件权限相互独立。用 `computer_observe` 选择另一个后台应用的可见窗口。
每次传入 1 至 32 个普通文件的绝对路径。拒绝符号链接和多重硬链接。
桌面会话累计最多保留 128 份副本、共 64 MiB，接收方读完前请保持会话打开。

| `computer_execute` 操作 | 适用场景和回执 |
| --- | --- |
| `open_files` | 默认关闭。将 `ALICE_COMPUTER_DESKTOP_OPEN_APP` 设为可信应用的 `.app` 绝对路径，仅允许该应用的唯一运行实例打开副本。应用可能切换到前台。系统收到请求后返回 `verified=false`，需另行确认打开结果。 |
| `drop_files` | 指定已接入 [AliceFileDrop](macos-native-helper/README.md) 的控件。宿主还需配置 `ALICE_COMPUTER_DESKTOP_DROP_SOCKET`。以整个窗口左上角为原点，含标题栏，按 macOS 点向右、向下计算 `x`、`y`。控件确认接收后才返回 `verified=true`，异步导入可能仍在进行。 |

例如，向已注册的控件发送一个副本时，使用以下 `computer_execute` 参数。

```json
{"intent":{"operation":"drop_files","target_window_id":"<window_id>","files":["/approved/report.txt"],"x":180,"y":135},"strategy":"pixel_only","execution_mode":"background_only","fallback_policy":"deny"}
```

应用级打开时将 `operation` 改为 `open_files` 并去掉 `x` 和 `y`。两种操作都不会操纵真实鼠标、
改写普通剪贴板或自动切换到前台重试。应用自身仍可能切换焦点或弹窗。`open_files` 保留常规键鼠
干扰检查，不适用前后台并发豁免。如果不能接受焦点变化，请保持该操作关闭。若回执丢失或结果未知，
请先检查接收方。未接入的第三方控件无法通过该接口接收定点拖放。网页请使用 `browser_drop_files`。

## 安全模型

计算机操作软件能够控制当前登录用户的桌面。不要将 Sidecar 或 MCP 进程暴露给不可信
网络，也不要在生产环境中绕过 Broker。

项目实现的主要安全保护包括：

- 拒绝过期画面帧和过期 UI 元素；
- 识别受保护窗口和高权限目标；
- 隐去密码控件内容并禁止修改其值；
- 验证前台窗口和观测代次；
- 使用短时桌面租约；
- 检测用户输入和外部操作干扰；
- 根据策略决定是否需要审批；
- 仅记录有容量限制的审计元数据，不记录原始 Windows 安全令牌。

集成本项目之前，请阅读 [SECURITY.md](SECURITY.md)。

## 仓库来源

本仓库从 Project Alice 独立实现的计算机操作子系统中提取。仓库不包含 OpenAI、
Anthropic 或 Tauri 的源代码。浏览器驱动由本项目独立实现。第三方 Rust 依赖仍遵循各自的许可证。

## 许可证

本项目使用 Apache License 2.0，详情请参阅 [LICENSE](LICENSE)。
