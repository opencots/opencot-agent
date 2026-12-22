# 独立插件的安装与管理

从 v0.9.20 起，普通用户可在本机控制台或 CLI 审核独立插件。插件通过 `opencot.package/1` 描述步骤，无需修改宿主清单。原有飞书、微信等官方适配器仍按原来的方式安装和升级，独立包不获得它们的凭据。

从 v0.9.23 起，第四个示例 [Courier](channels-v23.md) 使用独立签名，公钥 SHA-256 为 `22c5a88d11cfbe3f247db32c977a6f99cc86300a3ee3a235d98b9ea08a370a44`。它需要单独绑定和启动。

## 批量审阅 GitHub 更新

在本机插件市场选择「批量审阅」，或运行 `opencot-agent plugin external-batch-review`。仅检查从 GitHub 安装的插件，固定到某个提交的来源不会跟踪新提交。需要重新绑定的独立渠道、被已启用插件依赖的工具、校验失败或有冲突的包都须单独处理。请核对可安装列表、跳过项、版本、来源提交、指纹、权限和执行步骤。

确认后点击「确认全部指纹并更新」，或在五分钟内运行 `opencot-agent plugin external-batch-apply TICKET --confirm`。同一实例只保留最近一次有效批次。提交只使用已核对的内容，不再下载。任一项状态变化或安装失败时，已写入的同批变更也会撤销。成功后逐项启用，或按需回退上一版。

## 离线试用

启动本机实例，用 PowerShell 查看示例并预览工具。预览有效期为 5 分钟，实例重启后失效。

```powershell
opencot-agent plugin catalog
$p = opencot-agent plugin review builtin:tidy-notes | ConvertFrom-Json
$p | Format-List
```

这个示例将多行文本去重并编号。请核对所有步骤和权限，再独立比对作者公钥指纹。v0.9.20 自带的三个示例的签名公钥 SHA-256 都是 `7b1a8538d7c368e7f6aeb3ab0cc8342ab681b2b3d1e7f49ffdf6c6373a5d1d97`。第三方作者应通过你信任的独立渠道提供指纹。不要只复制预览页面的值作为作者身份证明。

```powershell
$author = '7b1a8538d7c368e7f6aeb3ab0cc8342ab681b2b3d1e7f49ffdf6c6373a5d1d97'
if ($p.author -ne $author -or $p.id -ne 'tidy-notes') { throw '核对作者与插件 ID' }
@{review=$p.review; author=$author} | ConvertTo-Json -Compress | opencot-agent plugin external-install tidy-notes --confirm
opencot-agent plugin external-enable tidy-notes --confirm
opencot-agent plugin external-run tidy-notes "核对进度`n准备材料`n核对进度" --confirm
```

也可以在本机普通对话输入 `/plugin tidy-notes`，后接空格和待整理的多行文本。请勿将凭据或敏感资料作为输入。

## 从公开仓库安装

执行 `opencot-agent plugin refresh` 刷新当前进程的官方目录，再运行 `opencot-agent plugin catalog` 查看可发现的独立包。目录更新不会自动下载或启用这些包。按目录地址预览时，签名内容必须与目录中的作者和摘要匹配，仍须手动核实发布者。未收录的包可以直接填写公开仓库地址。

```powershell
opencot-agent plugin review github:opencots/opencot-plugins
opencot-agent plugin review github:opencots/opencot-plugins/examples/brief@main
opencot-agent plugin review github:opencots/opencot-plugins/examples/summary-channel
```

仓库地址支持 `github:owner/repo[/目录][@分支、标签或完整提交号]`。未指定版本时使用默认分支。宿主先解析不可变的提交号，再读取该提交下的 `opencot.plugin.json`，核对格式、签名、来源、最低宿主版本和依赖。检查 `source` 和 `ref` 可以看到原地址和固定的提交号。网络受限时，可通过 UTF-8 标准输入传入完整的签名 JSON，例如在 Bash 运行 `opencot-agent plugin review < opencot.plugin.json`。

按上节方式保存预览结果、核对作者、安装并单独启用。安装只使用刚才核对的内容。相同版本无需重复安装。每个配置最多同时安装 40 个独立包。

| 示例 | 权限和行为 |
| --- | --- |
| `tidy-notes` | 纯文本工具，只在本机按允许的步骤处理输入 |
| `brief-review` | 模型技能，使用本机普通实例的模型配置。审核所有提示词后再运行，输入会发往所选服务商，可能产生费用 |
| `summary-channel` | 渠道模板，只能通过预先绑定的本地回环适配器发送。运行只生成预览，发送须另行确认 |

渠道包只允许格式化文本并指定受支持的目标适配器。宿主决定接收人，只允许当前主人私聊。启用并配置回环、完成一次回环私聊后，可以试用确认发送。

```powershell
$preview = opencot-agent plugin external-run summary-channel "整理需求`n核对进度" --confirm | ConvertFrom-Json
$preview | Format-List
```

核对 `channel`、`result` 和 `available` 后，决定发送才执行下一条命令。

```powershell
@{delivery=$preview.delivery} | ConvertTo-Json -Compress | opencot-agent plugin external-send summary-channel --confirm
opencot-agent plugin queue loopback
```

预览与目标绑定、私聊和插件版本关联。5 分钟后或目标变化时要重新预览。已入队的消息可能继续发送，停用或卸载插件无法撤销已提交的操作。

## 更新与恢复

- `plugin external-list` 列出已安装的独立包及来源。执行 `plugin external-updates` 只检查 GitHub 来源。固定到提交号的来源始终读取原提交。离线包和内置示例需手动提供新版本。
- 新版本沿用预览、核对指纹、安装、启用流程。插件 ID 固定到签名作者与仓库，卸载后仍保留公钥指纹、来源和历史最高版本摘要，防止其他作者接管。作者需要换密钥时请另用新 ID。
- `plugin external-disable ID --confirm` 停用，`plugin external-rollback ID --confirm` 回退到最近保留的版本，`plugin external-uninstall ID --confirm` 移除安装内容。变更被其他已启用插件依赖的工具前，须先停用依赖方。
- 已安装的独立包保存在任务数据库中，安装、升级、回退及备份恢复后需重新启用。原有渠道账号、密钥和消息仍遵循各自的备份范围。

作者可参阅[签名插件开发指南](https://github.com/opencots/opencot-plugins/blob/main/docs/signed-plugins.md)。
