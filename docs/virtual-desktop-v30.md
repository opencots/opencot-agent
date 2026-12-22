# 专用虚拟桌面与跨平台控件

从 v0.9.30 起，Linux 普通用户可以在没有图形会话的机器上启动独立 Xvfb 工作区。Windows 和 macOS 可以作为主控，经已配对的 Linux 节点分配任务。每次任务只开放随包提供的 OpenCoT Pad，适合核对短文本、演练控件操作和验证审批流程。当前不支持在虚拟桌面启动任意软件、浏览器、远程桌面或命令行。

## 启动和验证

在 Linux x64 或 ARM64 节点安装[对应平台的完整包](portable-v20.md)，以普通用户运行 Agent。以下为 Debian 系的系统组件示例，安装需由该设备的管理员授权。

```sh
sudo apt-get install --no-install-recommends python3 python3-gi xvfb dbus-daemon at-spi2-core \
  gir1.2-atspi-2.0 gir1.2-gtk-3.0 libx11-6 libxtst6 libxss1 libxres1 libxcomposite1 libxext6 \
  fonts-dejavu-core
```

如需在画面中查看中文，另装系统中文字体。选择「插件与渠道 → 电脑操作 → 启动专用虚拟桌面」，或在该节点执行以下命令。

```sh
opencot-agent computer list
opencot-agent computer virtual --confirm
opencot-agent computer windows
```

`virtualAvailable` 表示非 root 运行且检测到主要依赖，启动时还会实际验证显示器、凭据、窗口身份和控件接口。打开成功后，`backend` 为 `virtual`，`virtualExpires` 为到期时间戳（毫秒）。打开「选择窗口 → OpenCoT Pad → 控件预览」，选择模型，要求“在 Note 填入已核对，点击 Apply 并核对结果”。每次填写和点击都需要审批。结束后使用「断开连接」或 `opencot-agent computer disconnect --confirm`。手动打开的工作区在断开或到期前可继续使用，自动派发需先断开手动控制器。

## 从 Windows 主控派发

1. 在主控和 Linux 节点分别从「可复用技能 → 内置示例」预览并导入「专用桌面填表」，也可以在两端导入下方同一份 JSON。导入后仍须分别授权。修改技能内容后从本地重新导出，主控和节点需使用同一版本。
2. 在 Linux 节点确认专用虚拟桌面授权、标题 `OpenCoT Pad`、接收模型和允许已配对主控调用。若希望主控可以审批动作，还需允许回传审批详情和结果正文。未授权回传时只能由节点本机审批。选择勾选项前请核对数据范围和模型费用。
3. 在主控注册允许使用 `private-pad` 的设备，用该凭据将 Linux 节点加入主控。主控的技能选择「仅用于分配到其他节点」，选择对应设备或自动分配。
4. 派发任务后核对每次审批和新观察。任务结束、撤销、节点检测到主控失联或租期到期时，节点关闭本次启动的工作区。已派发但结果不明的操作必须人工核对。

```json
{"spec":{"format":"opencot.desktop/1","id":"private-pad","name":"专用桌面填表","kind":"window","goal":"在 Note 填入已核对，点击 Apply 并核对结果。","steps":[],"app":"opencot-pad","lane":"semantic","limit":8},"hash":"ce2bf2cda41b349b80ac1ad0e7940e97651fce0d0f669135e9b2ce18a3dba2a5"}
```

## 隔离边界

- 每个工作区使用新的显示器、随机 Xauthority 凭据、私有目录和 D-Bus 会话。Xvfb 关闭 TCP，控制器检查 X 服务器和工作区进程身份。主桌面的 DISPLAY、会话总线、模型密钥和用户 HOME 不传入工作区。专用模式不允许工作区文件、附件、预设命令、主机剪贴板或其他软件。已有控制器忙碌或专用桌面启动失败时，任务不会切换至主桌面。
- 最长运行 15 分钟。控制管道关闭时，监管进程终止其子进程组并清理工作目录。工作区内容不会保存，Agent 的任务、审批和结果记录仍受原有数据策略管理。正在派发的操作无法撤回。
- 同一用户下的进程仍共享系统权限。需要运行不可信代码时请另外使用隔离虚拟机、容器或专用低权限账户。宿主宕机或监管进程被强制终止可能留下临时目录，须由管理员核对后处理。

## 本机 Linux 与 macOS 控件

使用[原生桌面控制器](portable-desktop-v25.md)时，Linux X11 可通过 AT-SPI 访问普通应用控件。需要上述 AT-SPI 组件和标准本地用户会话总线。macOS 15 及以上的 Apple Silicon 设备使用系统辅助功能 AX，仍需授权屏幕录制与辅助功能。选择窗口、控件预览和批准动作后，在提示的 3 秒内切回目标窗口，并保持其可见。

只为能够核对身份、焦点且公开相应控件的窗口提供控件模式。支持普通文本、标签和按钮，控件列出的可用操作包括 `set_text` 和 `invoke`。控件模式会在本地核对画面和控件，发送给模型的观察不含截图。名称与内容可能被截断。密码控件被跳过，但普通应用也可能显示敏感信息，预览时请人工核对。应用未公开控件时仍可手动选择截图预览，前提是桌面与系统权限检查通过。已选控件模式遇到异常会停止当前操作，不会自动改用截图。

## 隔离测试

在已安装上述组件和 xauth 的非 root Linux 测试环境运行以下命令。测试使用专用显示和模拟模型，覆盖窗口限制、中文控件输入、重复请求、授权、主控审批、撤销和管道关闭清理。

```sh
xvfb-run -a env OPENCOT_X11_FIXTURE=1 XDG_SESSION_TYPE=x11 \
  node --test test/portable-desktop.test.mjs test/virtual-desktop.test.mjs
```
