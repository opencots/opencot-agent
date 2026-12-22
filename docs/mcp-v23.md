# 使用本机 MCP 工具

v0.9.23 在本机普通实例支持 MCP 标准输入输出传输。首次登记只能在本机命令行完成。脚本在登记时就会启动以列出工具，请先自行审查全部代码。仅登记可信、无需其他依赖的单文件 Node.js 模块。请使用受限目录，避免他人替换脚本。Node 权限限制和精简的子进程环境无法隔离网络，也无法保证不可信代码的安全性。不要输入密钥或敏感资料。

## 在本机试用行统计

在 [opencot-plugins](https://github.com/opencots/opencot-plugins) 仓库根目录查看 [示例源码](https://github.com/opencots/opencot-plugins/blob/main/examples/mcp-echo/server.mjs)。以下命令假设已启动 Agent，且仓库位于 Agent 任务工作区以外。Windows 安装版可在安装目录使用 `opencot-agent.cmd` 的完整路径。

```powershell
$entry = (Resolve-Path .\examples\mcp-echo\server.mjs).Path
$sha = (Get-FileHash -LiteralPath $entry -Algorithm SHA256).Hash.ToLowerInvariant()
@{entry=$entry;sha256=$sha;tools=@('summarize_lines')} | ConvertTo-Json -Compress | opencot-agent mcp register lines --confirm
opencot-agent mcp list
opencot-agent mcp enable lines --confirm
$p = '{"text":"one\ntwo\none"}' | opencot-agent mcp review lines summarize_lines --json | ConvertFrom-Json
$p.review | ConvertTo-Json
```

确认接收程序和参数无误，在两分钟内执行一次。

```powershell
opencot-agent mcp call lines $p.ticket --confirm
```

示例返回 3 个非空行、2 个不同的行和去重结果。也可在本机「插件市场 → 本地 MCP 工具」中试用。创建自主目标或电脑任务时，可选择允许申请工具，逐次核对参数和回执。外部输出可能含错误或误导内容，分享给模型前请先检查。

## 限制及撤销

- 实现初始化、工具枚举及调用，使用按行分隔的 JSON-RPC 消息。仅支持文本结果，最多返回 8000 个字符。暂不提供 HTTP、资源、提示模板、任意命令行参数或用户自定义环境变量。
- 最多登记 8 个服务，每个选择 1 至 6 个工具。入口须为工作区外的规范绝对路径，普通单链接文件，至多 2 MiB。入参为最多 16 个标量字段的对象，可用字符串、布尔、整数或数字。请求参数上限为 8000 字节。服务端仍需自行检查参数及权限。
- 入口摘要或工具声明变化后，重新审查源码，移除原登记并重新登记。恢复备份后同样需要重新登记。本地 MCP 不开放给远程 Web 或 Windows 系统服务。
- 运行 `opencot-agent mcp disable lines --confirm` 停用，或 `opencot-agent mcp remove lines --confirm` 移除登记。程序文件由你管理。超时或中断时，先核实工具是否已产生外部影响。
