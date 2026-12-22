# 独立双向私聊渠道

OpenCoT Agent v0.9.23 支持独立签名的 `adapter` 插件。开发者用 [渠道 SDK](https://github.com/opencots/opencot-plugins/blob/main/docs/channel-sdk.md) 在独立进程中实现平台连接。安装清单不会下载或运行发布者的脚本。接入前单独审查外部客户端，尽量使用低权限账户。客户端负责验证平台事件来源和发送人，平台令牌由客户端持有。主机只发给它一份绑定到一个私聊的凭据，凭据持有人可以代表这个私聊发起模型请求，请像管理密码一样保护。

## 试用信使

本机普通实例先完成模型配置并启动，进入「插件市场」选择「信使 · 独立私聊」，查看权限，核对签名作者指纹后安装。信使示例的公钥指纹为 `22c5a88d11cfbe3f247db32c977a6f99cc86300a3ee3a235d98b9ea08a370a44`，与 v0.9.20 最初三个离线示例不同。也可以用以下 PowerShell 命令预览和安装。

```powershell
$p = opencot-agent plugin review builtin:courier --json | ConvertFrom-Json
$p | Format-List name,version,description,author,permissions,steps
if ($p.id -ne 'courier' -or $p.author -ne '22c5a88d11cfbe3f247db32c977a6f99cc86300a3ee3a235d98b9ea08a370a44') { throw '请核对公钥和 ID' }
@{ review=$p.review; author=$p.author } | ConvertTo-Json -Compress | opencot-agent plugin external-install courier --confirm
```

在本机 CLI 中绑定唯一的主人和会话。以下示例只使用本机模拟身份，需在已审查的 [插件仓库](https://github.com/opencots/opencot-plugins) 根目录使用 Node.js 22.16 或更高版本运行。示例私聊会调用实际配置的模型，可能产生费用。

```powershell
$pair = '{"owner":"demo-owner","conversation":"demo-private"}' | opencot-agent plugin external-bind courier --confirm --json
if ($LASTEXITCODE -ne 0 -or !$pair) { throw '请检查主人绑定' }
opencot-agent plugin external-enable courier --confirm
@($pair, 'Hello') | node examples/courier/client.mjs
```

认证配置只在绑定时返回一次。不要在终端中显示 `$pair`，不要把它传给模型、日志、版本库、命令行参数或环境变量。只在可信客户端的标准输入中使用它。示例读完标准输入就退出，Agent 进程仍在运行。使用同一凭据重新启动客户端可继续同一个私聊。需要换绑时先停用，再绑定并启用。要立即撤销，运行以下命令。

```powershell
opencot-agent plugin external-unbind courier --confirm
Remove-Variable pair
```

## 收发和恢复

- 主机和 Rust 内核检查主人与会话是否均匹配，只允许私聊文字。每个绑定的模型会话独立。适配器不会得到普通会话的工具、私有记忆、远程审批权或切换模型的权限。
- 每个绑定的总待处理量上限 10 条，按 UTC 自然分钟和自然日分别最多接收 20 和 200 条新消息。相同消息 ID 和正文可幂等重交。被拒绝的消息不会进入模型队列。
- 用 `opencot-agent plugin external-queue courier` 查看最近 40 条状态。未交给客户端或明确未提交的回复按 2、8、30 秒节奏最多重试三次。客户端取走后未确认的回复进入 `uncertain`。确认平台没有收到后，才可以用 `opencot-agent plugin external-retry courier 12 --confirm` 手动重投第 12 条。此操作复用已有回复和投递 ID。
- 本机重启可继续未撤销的绑定。停用、撤销、安装更新、回退或卸载会吊销凭据，原队列不转交给新绑定。已提交的模型请求和外部消息无法撤回。恢复备份后请重新绑定并启用。
- 平台客户端只连接同机的 Windows 命名管道或 Unix 域套接字。Unix 用户请使用较短的实例目录。Windows 的配对密钥由当前用户的 DPAPI 保护，其他平台请保护实例目录及其中的本机密钥。把外部客户端运行在同一 OS 账户下并不会自动隔离其文件权限，请明确限制其可访问的资源。
