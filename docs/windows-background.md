# Windows 后台控制与验收

在另一个进程的非前台窗口上执行操作时，请显式使用 `background_only`。
Windows 默认的 `background_preferred` 仍然使用前台路径。应用自身可能激活窗口或弹窗。
严格模式禁止驱动移动系统鼠标、激活目标、发送全局按键或在失败后回退到前台。

## 先运行验收

需要已解锁的 Windows 交互桌面、Python 3.9 或更新版本。单窗口捕获使用
[Windows Graphics Capture 的 CreateForWindow](https://learn.microsoft.com/en-us/windows/win32/api/windows.graphics.capture.interop/nf-windows-graphics-capture-interop-igraphicscaptureiteminterop-createforwindow)
接口，需要 Windows 10 1903 或更新版本、D3D11 和系统允许捕获。系统可能显示捕获边框。
保护内容、已最小化的窗口、无可用图形设备或停止绘制的应用可能无法返回有效画面。

在解压后的 Windows x64 开发包根目录运行以下命令。包内含 Python 客户端，无需安装 Rust。
源码仓库中可去掉 `--bin-dir .`，由脚本用本机 Cargo 编译程序和测试窗口。

```powershell
python scripts/test-windows-background.py --run --bin-dir .
```

此项需要桌面保持空闲。脚本创建两个重叠的非前台窗口，分别检查像素、旧截图失效、
虚拟光标、按钮回调、文本、勾选、滑块、列表滚动和文件投递。它还检查前台窗口、
系统光标和剪贴板序号。文件授权只指向临时测试目录和测试进程。

第二项需要真人操作。在独立的终端中运行并等待蓝色窗口，点击蓝色区域，持续轻按
A 键并滚动滚轮，看到结束提示后停下并关闭蓝色窗口。期间不要切换窗口。

```powershell
python scripts/test-windows-background.py --concurrency --bin-dir .
```

通过条件包括后台按钮恰好收到 32 次回调，前台测试窗收到键盘和滚轮输入，Broker 在派发
期间也观测到两种硬件输入，且前台归属没有变化。构建、离线单测和 CI 编译均不能替代这两项测试。

## 调用方式

`computer_health` 报告 `background_only_supported`、`input_monitor_available` 和
`window_capture_supported`。这些字段反映后端能力，每个窗口和控件仍需单独验证。
从开发包根目录使用 Python 枚举目标，按实际应用和控件确认后再执行操作。

```python
import sys
from pathlib import Path

root = Path.cwd()
sys.path.insert(0, str(root / "sdk/python"))
from alice_computer import Computer

with Computer(root / "alice-computer-mcp.exe", execution_mode="background_only") as driver:
    windows = driver.observe().data["windows"]
    for window in windows:
        if not window["active"]:
            print(window["id"], window["title"])
    window_id = input("请输入已确认的非前台窗口 ID > ").strip()
    tree = driver.observe(window_id=window_id, semantic=True).data["semantic"]
    for element in tree["elements"]:
        if element["control_type"] == "button" and element["enabled"]:
            print(element["id"], element.get("name"))
    button_id = input("要调用的按钮 ID，留空退出 > ").strip()
    if button_id:
        result = driver.execute({"operation": "invoke", "element_id": button_id},
                                strategy="semantic_only")
        print(result.data["final_outcome"], result.data["verification"]["verified"])
```

- UI Automation 支持调用、切换、选择、展开、折叠、写值、写范围和滚动到可见位置。
  写入编辑框使用 `set_value`，目标控件必须公开相应的可写接口。自绘画布、游戏等可能缺少此接口。
- 空间操作先调用 `frame = driver.screenshot(window_id=window_id)`。在这张图中确定物理像素点，
  然后调用 `driver.click(x, y, capture_id=frame.capture_id)`。坐标原点位于包含标题栏的
  窗口左上角。每张图的引用只允许一个指针动作，窗口移动后应重新截图。捕获失败不会改取全屏。
- 移动只绘制会话虚拟光标。支持唯一可识别控件的单次左键点击、同一滑块的两点拖动和
  单轴滚动。焦点切换、全局快捷键、模拟打字、自由拖动与无法确认目标的操作会被拒绝。
- 真人可同时操作另一个前台进程。输入监控依据事件到达时的前台、鼠标捕获和命中窗口推断归属。
  无法确认归属、窗口变化或检测到冲突时可能停止。收到不确定结果时先检查目标状态，避免重复操作。

## 接收文件

`open_files` 和 `drop_files` 都要求目标 Windows 应用主动集成
`alice_computer_use_runtime::WindowsFileReceiver`。两个操作只向已运行的目标应用传递副本。
没有接收器的第三方应用不能直接接收。宿主在启动 MCP 前配置以下环境变量。

| 变量 | 含义 |
| --- | --- |
| `ALICE_COMPUTER_DESKTOP_FILE_ROOT` | 受限本地目录的绝对路径，使用私有 ACL。只允许目录内的普通文件，每次 1–32 个，每会话最多 128 个、共 64 MiB。 |
| `ALICE_COMPUTER_DESKTOP_DROP_PIPE` | 接收器名称，1–128 个 ASCII 字母、数字、下划线或连字符。两种操作都需要。 |
| `ALICE_COMPUTER_DESKTOP_OPEN_APP` | 允许打开文件的目标程序绝对路径，指向对应的 .exe。仅 `open_files` 需要。 |

在拥有窗口的 UI 线程注册接收器。设置每显示器 DPI 感知，提供可信的 sidecar 绝对路径和
窗口句柄。接收器只处理本机连接，发送方核对服务进程 PID，接收方核对客户端可执行文件。
保护好程序目录和临时目录，同一用户下恶意进程可能干扰这些检查。

```rust
use alice_computer_use_runtime::WindowsFileReceiver;

// 保存在窗口状态中。最后一个参数允许 open_files。
let mut receiver = WindowsFileReceiver::bind(
    "my_import", sidecar_path, window, Some(drop_view), true,
)?;

// 在 UI 线程的定时器中轮询。回调应快速完成，避免重入。
receiver.poll(|paths, point| match point {
    Some([x, y]) => accept_drop(paths, x, y),
    None => accept_open(paths),
})?;
```

`drop_files` 的点是相对整个窗口左上角的物理像素。仅当注册视图命中并确认接受时返回
`verified=true`。`open_files` 的成功只确认请求已送达，`verified=false`，需要自行核对导入。
接收方应在会话关闭前读完副本。回调后拒绝、超时或丢失确认时结果可能未知，禁止自动重试。
销毁接收器即可撤销注册。完整示例见
[Win32 测试窗口](../alice-computer-use-runtime/examples/windows_background_fixture.rs)。
