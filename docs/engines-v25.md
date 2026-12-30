# 选择执行引擎与隔离环境

v0.9.30 的多阶段交接与隔离对话见[运行时指南](runtimes-v30.md)。以下保留旧版参数和登记步骤。

v0.9.86 起，单文件只读审查也可以[使用本机已登录的 Codex，由项目专家复核](project-review.md)。这种登记只供审查使用。

v0.9.25 保留 OpenCoT Rust 内核负责身份、任务、审批、模型选择和记忆。普通聊天、定时任务、电脑操作和现有目标保持原有路径。**新建自主目标**时，可以给该目标的执行和修订步骤选一个独立引擎。规划、工具选择和最终复核仍由配置的模型完成。每次尝试计一次预算，失败不会自动改投其他引擎。次数无法估算 CLI 内部的调用量和实际费用。

| 引擎 | 输入及执行范围 | 准备工作 |
| --- | --- | --- |
| 内核 | 按任务原有模型配置执行，可使用三角色分工 | 已配置可用模型 |
| Codex CLI | 在新临时目录中接收文本，用只读模式、独立配置和临时会话执行 | 本机可信原生程序和专用 API Key |
| Claude Code | 在新临时目录中接收文本，关闭内置工具和会话持久化 | 本机可信原生程序和专用 API Key |
| Docker | 在本机离线容器中通过标准输入运行核对过的单文件 JavaScript | 本机 Docker Linux 引擎和本地 Node 镜像 |

外部运行时限普通本机实例。Windows 系统服务、远程 Web 和消息渠道均不能登记或解锁。不要登记不受信任的程序。CLI 会以本机用户身份运行，可连接外部服务。独立目录和工具限制无法提供操作系统级隔离。需要离线处理时，选择 Docker，且注意自主目标的规划和复核仍会使用配置的模型。只想在本地运行脚本时，请用「试运行」。

## 项目专用登录与网关

已登录 Codex 的本机用户可单独授权项目代码提案。旧的 `codex-login` 仍只允许审查。新登记使用独立编号，启动后需再次核对程序摘要并解锁。系统服务和普通运行时调用无法使用此授权。CLI 运行于临时目录，使用原生登录、只读模式和临时会话，禁用内置 shell、搜索和额外工具。授权前仍需核对程序和登录的账户，提交预览内的源码会发送给模型服务。

```powershell
$entry = (Resolve-Path -LiteralPath (Read-Host 'Codex 原生程序完整路径')).Path
$sha = (Get-FileHash -Algorithm SHA256 -LiteralPath $entry).Hash.ToLowerInvariant()
@{kind='codex';auth='codex-project';entry=$entry;sha256=$sha;model='default'} |
  ConvertTo-Json -Compress | opencot-agent runtime register project-codex --confirm
opencot-agent runtime enable project-codex --confirm
@{auth='codex-project';sha256=$sha} |
  ConvertTo-Json -Compress | opencot-agent runtime unlock project-codex --confirm
```

使用下文的 Claude Code API Key 方式时，如需自有网关，在登记、解锁两次输入中都提供同一 `baseUrl`。仅接受规范的 HTTPS URL 或带端口的 `http://127.0.0.1`，不接受账号密码、查询参数及片段。URL 会保存在登记信息及预览中，请勿放入密钥。网关会收到专用密钥和外发材料，核实接收方后才能解锁。未登记网关时沿用 CLI 默认服务。解锁会使旧预览失效，更换授权后请在下一轮重新核对并保存岗位绑定。

## 登记本机 CLI

核对[Codex CLI](https://developers.openai.com/codex/cli/reference/) 或 [Claude Code](https://code.claude.com/docs/en/cli-reference) 程序来源、版本和模型 ID。请选择工作区以外真实的单链接文件，Windows 必须使用底层 .exe，不能选 .cmd 或 .ps1 包装器。请勿把专用密钥写进命令、配置、脚本、聊天或评测报告。

```powershell
$entry = (Resolve-Path (Read-Host '可信 CLI 的完整路径')).Path
$sha = (Get-FileHash -LiteralPath $entry).Hash.ToLowerInvariant()
$model = Read-Host '该服务已授权的模型 ID'
@{kind='codex';entry=$entry;sha256=$sha;model=$model} | ConvertTo-Json -Compress | opencot-agent runtime register writer --confirm
opencot-agent runtime enable writer --confirm
$secret = Read-Host '专用 API Key' -AsSecureString
try {
  @{apiKey=[Net.NetworkCredential]::new('', $secret).Password} | ConvertTo-Json -Compress | opencot-agent runtime unlock writer --confirm
} finally {
  $secret.Dispose()
}
opencot-agent runtime list
```

Claude Code 使用 `kind='claude'` 和独立的登记编号。最多登记 8 个引擎。安装版未加入 PATH 时，用安装目录下的 `app\opencot-agent.cmd` 运行命令。独立 Key 只保留在当前 Agent 进程内存中，调用时传入对应子进程的环境。重启、停用或更换密钥后，旧授权不再有效。程序更新后核对文件再移除并重新登记。恢复备份后需重新登记。

## 试运行与自主目标

在本机「插件市场 → 执行引擎与评测」核对文件摘要后启用。点击「试运行」核对输入并单次确认。命令行也可预览，两分钟内确认一次。

```powershell
$r = '{"input":"Write a one-line greeting."}' | opencot-agent runtime review writer --json | ConvertFrom-Json
$r | ConvertTo-Json
opencot-agent runtime run writer $r.ticket --confirm
```

进入「技能与协作 → 新建自主目标」，选择执行引擎，关闭持续推进、动态分工、模型分工和备用模型。外部程序会收到执行步骤中的目标、选中材料、已审核记忆、已有结果及获准分享的回执。请核对目标预览中的引擎、模型、完整摘要和材料后再提交。CLI 使用 `studio preview` 并在 JSON 中添加 `"runtime":"writer"`，核对后运行 `studio submit TICKET`。运行详情记录引擎和调用状态。明确停用或移除后，关联目标不能继续沿用原授权。

## Docker 和评测

详见[插件仓的离线日志统计与评测示例](https://github.com/opencots/opencot-plugins/blob/main/docs/engines-v25.md)。镜像必须已经存在于本机，以完整镜像 ID 固定。不会自动拉取镜像，不挂载主机文件、Docker 接口或工作区。容器禁用网络、丢弃全部 capabilities、使用非 root 用户和只读根文件系统，临时空间 16 MiB，内存 192 MiB，CPU 限额 1 核，最多 48 个进程。单次超时 24 秒，外部 CLI 为 90 秒。若 Docker 守护进程失联，请在本机核实临时容器是否已移除。

执行 `opencot-agent runtime evaluate native --confirm` 评测主模型，或把 native 换成已登记并启用的引擎编号。每次发送三个固定的合成样例，最多产生三次外层调用。用 `runtime scores` 查看最近 30 次的分项状态、得分和耗时。样例检查 JSON 排序、数值提取和数据内指令的处理，仅作小范围回归检查。专用脚本可能不支持这些通用任务。结果不代表实际业务成功率。
