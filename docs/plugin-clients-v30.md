# 独立渠道的受管客户端 · v0.9.30

在本机普通实例的 Web 控制台打开「插件市场」，选择「信使」对应的 courier 声明，核对作者、公钥和权限后安装。然后在「已安装」中单独选择「审阅客户端」。内置示例可直接离线安装。Agent 服务模式、远程访问和模型工具不能启动受管程序。原有外部进程自行管理的渠道继续可用，切换前须先撤销已有绑定。

## 核对来源

- [插件源代码、构建方法和 IPC 约定](https://github.com/opencots/opencot-plugins/blob/main/docs/managed-client.md)
- 声明作者指纹为 `22c5a88d11cfbe3f247db32c977a6f99cc86300a3ee3a235d98b9ea08a370a44`。
- 1.0.0 客户端 SHA-256 为 `8fc482f8f1b93d0fd20858f02d7ddd041be39c8de656af0f874ac751f8459cf4`。
- 签名只覆盖渠道声明。托管客户端拥有当前实例的系统账户身份，可以联网、向绑定的私聊提交消息和读取回复。Node 权限模型限制文件读写和创建子进程，不能作为恶意代码的安全隔离边界。只运行独立审核过的程序。

## 本机配置和使用

完成上述两次安装后，在本机终端执行下面的 PowerShell 命令。示例使用演示用私聊编号。真实适配器应校验平台身份，使用平台提供的主人及会话 ID。每次配置会替换该客户端原有配置。

```powershell
$c = opencot-agent plugin client-health courier --json | ConvertFrom-Json
@{revision=$c.revision; owner='demo-owner'; conversation='demo-private'} |
  ConvertTo-Json -Compress | opencot-agent plugin client-configure courier --confirm
```

重新打开「管理客户端」并确认启动。核对运行身份、进程号、依赖与最近心跳后，可提交一次「测试私聊」。内置信使只将文本通过本机管道送入已配置的模型会话，回复在当前页面显示，使用云端模型会将内容发往模型提供方并可能计费。请勿输入密钥。可在收发队列中核对投递状态。

停止后撤销本次绑定并停止未完成的投递。再次启动会生成新凭据。重启 Agent 后需手动启动客户端。客户端与本机配置存入渠道保管库，不随可移植备份迁移。若恢复后安装记录和本机配置不匹配，需重新配置。移除客户端会清除保管库中该客户端的配置、当前及回退副本，保留外部声明和原文件。卸载声明则同时清除受管客户端。单独调用 `plugin external-unbind courier --confirm` 可清除绑定和配置。

## CLI 全流程

以下命令均以 `opencot-agent plugin` 开头。可追加 `--json` 获取结构化结果。下表中需要输入的操作均从标准输入接收单个 JSON 对象。审阅凭据只能使用一次，五分钟后失效。每次变更后使用新返回的 revision 或重新查健康状态。

| 命令 | 标准输入字段 |
| --- | --- |
| `review builtin:courier` | 无。预览签名和权限 |
| `external-install courier --confirm` | review、author，使用已独立核对的完整指纹 |
| `client-review courier` | 无。预览内置客户端 |
| `client-import ID` | entry 为本机真实绝对路径，sha256 为代码完整摘要，version 为三段版本。仅限本机 CLI |
| `client-install ID --confirm` | review、sha256。安装审阅时捕获的字节，保持停用 |
| `client-configure ID --confirm` | revision、owner、conversation，可选 settings 对象。仅限本机 CLI |
| `client-health ID` | 无。查看版本、摘要、依赖、运行状态、最近 20 条操作及可回退版本 |
| `client-start courier --confirm` | revision、sha256。仅内置程序 |
| `client-launch ID --confirm` | revision、sha256。仅本机 CLI 的已导入程序 |
| `client-demo courier --confirm` | revision、text，限内置示例 |
| `client-stop ID --confirm` | revision |
| `client-rollback ID --confirm` | revision、sha256，使用 previous.digest |
| `client-remove ID --confirm` | revision。已无法解密或校验的记录可传空对象 |

## 升级与失败恢复

先停止，再审阅更高版本并安装。导入仅接受本机普通 UTF-8 单文件 .mjs，最大 128 KiB。插件目录、GitHub 声明、批量更新和安装过程均不会下载并运行脚本。新程序启动时能读取沿用的私聊身份及 settings，请先审查代码，必要时重新配置。不要将模型密钥交给客户端。

每次启动需要通过 IPC 质询和本机渠道认证。约每五秒复查，十五秒无有效心跳、异常退出或协议错误会停止客户端并撤销绑定。升级后的首次启动未通过检查时，若存在同一声明下已经验证的旧版本则回退，保持停用，等待主人核对后再启动。没有合适版本时保持禁用。通过检查后发生故障可手动回退。声明本身变更时需要重新审阅匹配的客户端。健康检查只确认本机进程、声明和配对连接，平台是否可投递仍需在实际渠道核验。
