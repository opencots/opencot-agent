# opencot-agent

用命令行启动一个个人智能体。它在后台运行 OpenCoT Rust 内核，能够持续对话、按会话保存历史，并在指定工作区读取和搜索文件。关掉聊天终端后，服务仍可接收下一次请求。整个过程无需 Electron 或 OpenCoT 桌面端。

[下载 v0.1.0](https://github.com/opencots/opencot-agent/releases/tag/v0.1.0) · [从源码构建](#从源码构建) · [内核源码与署名](kernel/README.md)

## Windows x64 快速开始

安装 **64 位 Node.js 22.16 或更高版本**，确认 `node -v` 和 `npm -v` 可用。在 PowerShell 中执行以下命令。安装包包含已编译的 Rust 内核，无需安装 Rust。

```powershell
npm install -g https://github.com/opencots/opencot-agent/releases/download/v0.1.0/opencot-agent-0.1.0-win32-x64.tgz
opencot-agent --version
```

如需先校验文件，从发布页下载 `.tgz` 和 `SHA256SUMS`，用 `Get-FileHash .\opencot-agent-0.1.0-win32-x64.tgz -Algorithm SHA256` 核对后，在下载目录执行 `npm install -g .\opencot-agent-0.1.0-win32-x64.tgz`。

### 首次对话

需要一个支持 **OpenAI Chat Completions、流式响应和工具调用** 的模型服务。安装包不含模型权重。下面的例子假设本机已在端口 11434 提供 `qwen2.5:7b`，请按实际服务调整地址和模型名。地址填到 `/v1` 这一级。

```powershell
opencot-agent init --base-url http://127.0.0.1:11434/v1 --model qwen2.5:7b
opencot-agent start
opencot-agent doctor
opencot-agent chat "你好，请介绍一下你的能力。"
```

`start` 返回 `ready` 表示内核已就绪。`doctor` 只检查本地配置、运行文件和内核连接。执行 `opencot-agent doctor --probe` 会用独立会话向模型发送一次真实请求，远程服务可能收费。

### 使用远程模型

远程地址要求 HTTPS，默认从服务启动时的 `OPENCOT_AGENT_API_KEY` 获取密钥。下面的示例在 PowerShell 7 中隐藏键盘输入，按实际情况替换域名和模型名。如果已初始化，先停止服务，再给 `init` 加上 `--force` 并传入完整的新配置。

```powershell
opencot-agent init --base-url https://api.example.com/v1 --model your-model --auth env
$env:OPENCOT_AGENT_API_KEY = Read-Host "API key" -MaskInput
try { opencot-agent start } finally { Remove-Item Env:OPENCOT_AGENT_API_KEY }
opencot-agent doctor --probe
```

- `--auth env` 在每次启动服务时读取密钥。服务内部重启内核时会恢复当前配置。
- Windows 也可通过标准输入将密钥交给内核，用当前 Windows 用户的 DPAPI 保护并保存。将上面示例的初始化替换为 `Read-Host "API key" -MaskInput | opencot-agent init --base-url https://api.example.com/v1 --model your-model --key-stdin`，此后直接运行 `opencot-agent start`。
- 回环地址默认 `--auth none`，需要密钥时显式指定 `--auth env`。请勿将密钥放在命令参数、URL 或工作区文件中。

## 日常使用

| 命令 | 用途 |
| --- | --- |
| `opencot-agent chat` | 交互对话，输入 `/exit` 退出，后台服务继续运行 |
| `opencot-agent chat --session docs "列出当前目录的文档"` | 使用名为 `docs` 的会话，重启后可用同名会话继续 |
| `"请给出三条建议" \| opencot-agent chat --json` | 从标准输入读取，返回会话名、运行 ID 和最终回答 |
| `opencot-agent status --json` | 查看服务状态、进程号、模型、工作区、活跃轮次和内核重启次数 |
| `opencot-agent stop` | 停止该实例。若有对话正在运行，请等它结束 |
| `opencot-agent start --foreground` | 在前台运行，适合调试或交给外部进程管理器 |

默认会话为 `main`。会话名支持 1 至 64 位英文字母、数字、下划线或短横线。不同会话可以并发，同一会话一次只接受一轮。内核异常退出后，后台进程会尝试重新启动它。已中断的请求需要手动重发。

### 工作区与数据

默认数据目录为 `~/.opencot-agent`。通过 `--home DIR` 或 `OPENCOT_AGENT_HOME` 为一组命令选择其他独立目录。一个目录同时只允许一个服务写入。目录内有配置、访问凭据、会话数据库和运行状态，请放在仅本人可访问的位置，不要提交到 Git。

```powershell
$env:OPENCOT_AGENT_HOME = "$HOME\.opencot-agent-docs"
opencot-agent init --workspace "$HOME\Documents\agent-demo"
opencot-agent start
opencot-agent chat "这个目录里有什么？"
opencot-agent stop
```

默认工作区为数据目录下的 `workspace`。用 `--workspace` 指定可供模型阅读的文件夹，请只放愿意提交给当前模型服务的数据。工作区不能等于或包含数据目录。`init --force` 会替换设置并保留历史记录。如果不同项目或模型服务之间需要隔离历史，请分别使用不同的 `--home`。

### P0 范围

- 本地 CLI 通过 Windows 命名管道或 Unix 套接字连接后台进程。后台进程通过标准输入输出调用内核，不开放网络控制端口。
- 模型可使用工作区的只读文件工具。需要人工审批或补充输入的轮次会被取消。请在受信任的本机账户下运行，工具过滤不能替代操作系统隔离。
- 本版本提供用户会话内的后台运行。注销后常驻、开机启动、聊天平台接入、主人绑定和定时推送留待后续版本。
- 预编译包和端到端测试覆盖 Windows x64。其他平台需自行构建，尚未验证。部分 Node.js 版本会对内置 SQLite 打印实验性功能提示。

## 从源码构建

需要 Git、Node.js、稳定版 Rust/Cargo 及本机 C/C++ 构建工具。Windows 需 MSVC C++ Build Tools 和 Windows SDK。首次构建需要下载 Cargo 锁定的依赖。JavaScript 部分仅用 Node.js 内置模块。

```sh
git clone https://github.com/opencots/opencot-agent.git
cd opencot-agent
npm run build
npm test
npm pack
npm install -g ./opencot-agent-0.1.0.tgz
```

测试使用临时数据目录、独立内核和本地模拟模型服务，无需真实密钥。卸载前运行 `opencot-agent stop`，然后执行 `npm uninstall -g opencot-agent`。卸载程序会保留数据目录。

## 许可

命令行、后台管理程序和构建脚本采用 [MIT](LICENSE)。随包的 OpenCoT Rust 内核保留 [LGPL-3.0-or-later](kernel/LICENSE)、[GPL v3 全文](kernel/LICENSE-GPL-3.0)、[原项目署名](kernel/NOTICE)及 [pi 上游署名](kernel/native/opencot-llm-rs/NOTICE)。每个发布包都带有内核源码和锁文件。重新构建和替换内核的方法见[内核说明](kernel/README.md)。
