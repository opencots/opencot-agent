# 项目记忆与跨渠道接力

在普通实例的本机 Web 控制台打开「调度中心 → 项目接力」。每个项目有一个固定编号。工作进度从原执行器的检查点读取，步骤完成后自动反映在项目摘要里。此功能不需要为总结调用模型。

## 让同一件事在电脑和手机上接着做

1. 选择「新建项目」，例如「季度盘点」。写下本机备注，如“先核对库存差异”。名称会出现在你以后授权的私聊里，避免填写任何密钥、链接或敏感信息。
2. 进入项目详情，选择「编辑记忆」。如果想让某个本机会话的模型接收项目名称、备注和进度，填写会话名并勾选共享。留空会话名可解除关联。每个会话只能绑定一个项目。同一个账号下其他会话及远程 Web 不自动获得该项目上下文。
3. 「安排计划」会建立一个或多个纯文本步骤，使用本机主模型，可能计费。勾选共享才会附加此刻的项目记忆快照。后续编辑备注不改变已经安排的快照。通过「关联任务」添加已有目标、分步计划、电脑任务或设备任务时，只汇总状态，执行和审批继续留在原任务。
4. 本机问“我的项目”或“项目进度 季度盘点”即可查看进度。需要让手机接力时，先绑定 Telegram，或启用已配置的官方渠道并完成一次主人私聊。选择「私聊授权」，指定渠道、1 至 168 小时有效期，以及可选的共享短句。可给多个渠道分别授权。
5. 在获准的私聊里发送“项目进度 季度盘点”或 `/project 项目编号`。只获准一个项目时也可问“上午那个项目分析得怎么样了？”。返回名称、项目编号、任务数量和状态摘要，以及你单独填写的短句。不会发送本机备注、原始对话、任务正文、文件、工具回执或完整模型输出。
6. 如授权时勾选允许继续，在同一私聊发送“继续项目 季度盘点”。只有在项目处于活动状态且恰有一个由该项目安排的中断计划时，系统才会给出已完成步骤和一次性确认码。核对后在两分钟内回复“确认接力 确认码”。继续只重试未完成步骤，可能产生重复费用。重启、撤销、检查点变化或换绑会使确认失效。仅关联的任务、外部运行时、桌面操作、工具审批不能通过该指令恢复或批准。
7. 如另行勾选完成通知，全部任务完成时会将摘要推送到获准私聊一次。通知不包含模型输出。已完成的项目不会因为补授权而追发。发送前再次检查有效期、绑定和任务版本。外部平台若已接收消息，撤销不能收回它。

已授权渠道可以来自不同设备，但应接入同一个 Agent 实例。每个渠道单独校验绑定。群聊、未经绑定的用户、独立第三方适配器和远程 Web 没有这项权限。共享信息由 Agent 直接答复，不进入该渠道的模型上下文。关联或新增任务会撤销该项目的所有私聊授权，需要重新核对范围后再授权。相同渠道重新授权会替换原记录。

## 调度与休眠

- 新计划可设本地最早启动时间和四档优先级。队列按步骤调度，执行中不抢占。到达最早启动时间后，每等待一分钟提升一档，最高为紧急，同档按最早启动时间排序。
- 休眠暂停该项目分步计划的新步骤、本机会话的项目上下文注入和完成提醒。私聊仍可在授权期限内查进度。已有模型请求和仅关联的任务继续由原执行器处理。可设置自动唤醒时间，或手工唤醒。尚未到期和主动休眠的计划不会触发队列停滞提示。
- 归档前需先完成或取消由项目创建的计划。归档时解除会话和私聊授权，保留项目记录。最多 40 个活动及休眠项目，每个最多 24 个关联任务。
- 恢复备份后项目进入休眠，原授权和旧接力凭据失效，计划按备份恢复规则转入待核对状态。请先核对记录和已有动作，再决定是否唤醒、继续或重新授权。

## 本机 CLI

以下 PowerShell 示例假设本机实例已启动且 CLI 可用。正式安装版也可使用安装目录下的 `opencot-agent.cmd`。JSON 通过标准输入传递。

```powershell
$p = '{"name":"Quarterly","note":"Check the totals"}' | opencot-agent project create --confirm --json | ConvertFrom-Json
@{revision=$p.revision;steps=@('Make a checklist','Review it');priority=2;share=$true} | ConvertTo-Json -Compress | opencot-agent project schedule $p.id --confirm
opencot-agent project list
$p = opencot-agent project show $p.id --json | ConvertFrom-Json
$p | Format-List id,name,summary,revision
$p.choices | Format-Table channel,binding
```

核对待共享的摘要，选择目标私聊。下面展示只向 Telegram 共享查询权限的写法。可替换为已列出的官方渠道编号。不要在脚本中硬编码绑定标记，换绑后旧标记不再可用。

```powershell
$dest = $p.choices | Where-Object channel -eq 'telegram'
if (!$dest) { throw 'Choose a bound DM first' }
@{revision=$p.revision;channel=$dest.channel;binding=$dest.binding;hours=8;relay=$false;notify=$false} | ConvertTo-Json -Compress | opencot-agent project grant $p.id --confirm
```

如需撤销，在 `project show` 的 `grants` 中核对授权编号，再执行以下命令。

```powershell
@{grant='GRANT_ID'} | ConvertTo-Json -Compress | opencot-agent project revoke $p.id --confirm
opencot-agent project pause $p.id --confirm
opencot-agent project wake $p.id --confirm
```

命令 `project note` 使用 `note` 和可选的 `session`、`share`。命令 `project link` 使用完整的 `task` 编号。`project schedule` 的 `due` 可填未来一年内的 Unix 毫秒时间戳。`project resume` 使用项目详情中的 `task` 与 `checkpoint`，后者取对应任务的 `revision`。这些变更都要提供项目编号和 `--confirm`。
