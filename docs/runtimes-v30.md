# 每个任务选择引擎

在本机普通实例中打开「插件市场 → 执行引擎与评测」，或运行 `opencot-agent runtime list`。登记、解锁、离线镜像和受信程序的要求见[引擎登记](engines-v25.md)。不需要安装 Electron 或 NOCA。此处的引擎授权不改变主人的聊天模型、定时任务、桌面控制器或其他已提交目标。

## 自主目标

在「插件与渠道 → 技能与协作 → 新建自主目标」里按阶段选择引擎。也可以提交 JSON，以下示例假设已登记名为 writer 的可用引擎。

```powershell
@{
  input='核对需求并写一份三条要点的摘要。材料为研发完成、联调中、验收未开始。'
  engines=@{planner='native';executor='writer';assessor='native'}
  teamwork=$true
  continuous=$true
  limit=8
} | ConvertTo-Json -Depth 6 -Compress | opencot-agent studio preview
```

核对接收方、材料、权限和预算后，使用返回的票据运行 `opencot-agent studio submit TICKET`。请勿把原始密钥放入材料、命令参数或截图中。

| 阶段 | 用途 | 返回值 |
| --- | --- | --- |
| planner | 拆解步骤、提出工具请求、根据已分享回执推进 | 按提示返回结构化计划或下一步选择 |
| executor | 独立分工、处理步骤、必要时修订成品 | 非空文本 |
| assessor | 核对成品、给出依据和修订意见 | 按顺序提交逐项结论和原文引文 |

三个阶段都可能接收已批准材料。选择 native 时采用本机选定的模型，复杂步骤、规划与复核可指定专家模型。外部 CLI 会使用已登记的专用密钥访问其模型服务，仍具备本机用户权限。每次调用使用独立临时目录，不复用主聊天上下文。全程选外部引擎时无需指定内核模型。使用 engines 时不能再同时指定旧版 runtime、按角色指定的模型表、自动备用模型或单价。仅提供旧版 runtime 时仍只委托执行和修订。

选择「限定全程离线」或传入 `"offline":true` 时，三个阶段必须都是本地 Docker 引擎，不允许工具和渠道提醒。每次调用使用只读、无网络、无主机目录挂载的独立容器，限制为 1 CPU、192 MiB 内存、48 个进程、16 MiB 临时目录和 24 秒。镜像须已在本机，脚本需要理解相应阶段的输出格式。普通统计脚本不适合规划或验收。该限制只作用于本次目标。不会更改整台设备或其他任务的联网状态。

## 暂停和交接

在任务详情选择「暂停并保留进度 → 更换引擎」。先检查原接收方、新接收方、已用次数、计划、原始材料、已确认回执和已完成结果。更换成功后仍为暂停状态。确认预算后单独选择「继续未完成部分」。命令行等价操作如下，已经中断时跳过第一条。

```powershell
opencot-agent runtime pause GOAL_ID --confirm
@{engines=@{planner='native';executor='writer';assessor='native'}} |
  ConvertTo-Json -Compress | opencot-agent runtime route GOAL_ID
opencot-agent runtime switch GOAL_ID TICKET --confirm
opencot-agent studio show GOAL_ID
opencot-agent studio resume GOAL_ID
```

- 交接票据有效两分钟，只能使用一次。更换授权、替换文件、重新解锁、任务状态变化或重启后需重新预览。离线任务不能改为联网执行。需要更换失效的内核模型时，可在 route 的输入中传 main 和可选的 expert 对象，每个对象取自 `studio models` 中同一项的 name、model 和 providerId。
- 不转移待审批或结果未确认的工具。固定模型分工、单价、渠道来源、项目和长期跟进等受限任务需按原授权处理。完成过引擎交接的目标不再自动参与学习和长期跟进。
- 失败、暂停和结果不明的已发起调用计入次数，实际计费由供应方确定。不会重做已完成的步骤。切换后不会自动启用备用模型。外部引擎不可用时先核对本机程序、专用凭据和授权。

## 独立对话

进入「插件市场 → 独立对话」或将 `{"session":"work","input":"本轮问题"}` 通过标准输入交给 `opencot-agent runtime dialog ID`。预览实际输入后运行 `opencot-agent runtime turn ID TICKET --confirm`。内核引擎编号为 native。每轮独立确认，按引擎授权和会话名隔离，最多保留最近 3 轮和 21,000 字符的上下文。进程内最多 16 组，闲置 30 分钟或重启后失效。该模式关闭工具，不自动导入普通聊天、工作区或记忆。

## 工作流中的文本核对

在调度中心的工作流编辑器中粘贴以下示例。运行时要核对引擎、输入和完整期望文本，再批准这一步。去除首尾空白后必须完全一致，部分匹配不算通过。一次尝试扣一次工作流预算，中断后需重新批准。请检查实际计费情况。

```json
{"title":"核对格式","steps":[{"id":"format","op":"runtime","engine":"native","input":"只返回 abc 的英文大写形式","expected":"ABC"}]}
```

默认只传本步输入。显式指定 `"parents":true` 且填写 after 时，会把最多三个直接前序的证据放入预览并随输入一起发送。任何模型建议均须先经本机主人的预览和审批。该步骤不参与工具技能自动提炼。
