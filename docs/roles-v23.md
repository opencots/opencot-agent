# 为任务指定规划、执行和验收模型

本机 Web 控制台的「自主目标」和「电脑操作」都支持模型分工。每次创建任务时可选择启用，已有任务、普通对话、消息渠道和主模型配置保持原来的设置。同一个模型也可以承担三个角色。每个阶段单独发起请求，验收模型只负责提供判断依据。

## 先确认接收方

1. 在「账号与模型」中确认可用的模型。若要向第三方模型发送任务，请先核对其服务地址、隐私约定及费用。
2. 打开「插件与渠道」，在「技能与协作」中新建自主目标，或在「电脑操作」中选择一个窗口并预览。
3. 勾选「分别指定规划、执行和验收模型」。为每个角色选择本机可用的模型。使用截图模式时，三个角色都需支持图片。模型名称只能提供参考。
4. 检查任务输入、材料、工具、模型及总调用次数。三个接收方都可能收到授权的材料、窗口内容和另行确认分享的回执。确认后再提交。若不希望分享这些内容，应返回并取消选择。
5. 从任务详情查看各角色实际调用次数和验收依据。电脑操作仍需按现有权限核对每次动作、分享新观察及最终验收，随时可接管。

| 角色 | 自主目标 | 电脑操作 |
| --- | --- | --- |
| 规划 | 提出有序步骤、方法和 1 至 5 项验收标准，可建议工具或专业分工 | 根据目标与当前观察提出 1 至 10 个步骤，只接受计划 |
| 执行 | 执行步骤、汇总专业分工、使用已分享的回执、修订成果 | 指定计划步骤并提出一个动作，或提交附证据编号的候选结果 |
| 验收 | 逐项复核成果，通过项需逐字引用成品中的依据，最多 200 字 | 按原始要求逐条给出核对说明和已提供的证据编号，至少一项必须引用最新观察 |

自主目标可选的「动态分工」负责将子问题分配给多个独立分析任务，启用模型分工时由执行模型分别处理，消耗同一个调用预算。已确认的后续跟进保留三位接收者，每轮使用新预算，仅按既有跟进规则携带上轮成果。

## 费用、回执和中断

- 自主目标首次可分配 3 至 10 次调用，默认 7 次。未通过复核的目标可在预算内修订一次并重新验收。普通目标如遇预算不足，可人工追加，每次最多 5 次，总计上限 15 次。
- 分角色电脑任务为 3 至 24 次。三次仅够规划、一次状态判断和验收。实际操作还需为动作后的新观察、检查或纠正预留次数。恢复分角色电脑任务需要重新核对同一组模型和窗口，至少需剩余三次调用。任务中已派发且结果不明的动作须先人工检查。
- 以调用尝试计数，发起请求前写入记录。失败、取消及状态不明的尝试可能收费，也占用预算。预算不限制 Token 或具体金额，请按模型提供商的计费规则核对成本。
- 选定分工后，本次任务固定各模型配置名称、模型编号和提供方标识，不启用备用线路。模型停用、身份变化或调用失败时任务中断，检查设置后再继续。无法满足验收格式、证据不匹配或预算耗尽时不会自动记为成功。
- 浏览器、搜索、预设命令和已登记的 MCP 工具均受宿主权限限制。来自模型的计划或建议不会自动取得工具授权。实际执行前核对参数和权限，待分享的工具回执需再次确认。调用记录里的参数摘要与回执摘要供核查使用。模型核对不能代替对外部效果的人工确认。

## CLI 示例

先运行 `opencot-agent studio models`。以下 PowerShell 示例默认把三个角色都指向同一配置。请先检查模型列表，按需把规划或验收角色的索引改为其他已核对的配置。

```powershell
$catalog = opencot-agent studio models --json | ConvertFrom-Json
$catalog.choices | Format-Table name, model, kind
if (!$catalog.choices.Count) { throw '请先配置模型' }
$roles = @{
  planner  = $catalog.choices[0] | Select-Object name, model, providerId
  executor = $catalog.choices[0] | Select-Object name, model, providerId
  assessor = $catalog.choices[0] | Select-Object name, model, providerId
}
$goal = @{input='本周五发布。请整理一份交付清单。'; roles=$roles; limit=7}
$preview = $goal | ConvertTo-Json -Depth 6 -Compress | opencot-agent studio preview --json | ConvertFrom-Json
$preview | ConvertTo-Json -Depth 6
```

在使用 UTF-8 的终端检查预览输出。确认全部接收方、材料和预算后再执行以下指令。票据单次有效，五分钟到期，重启后失效。

```powershell
$job = opencot-agent studio submit $preview.ticket --json | ConvertFrom-Json
opencot-agent studio show $job.id
```

`studio goal` 不直接接受角色配置。分角色任务必须经过 `studio preview` 与 `studio submit`。电脑任务在 `computer preview` 得到的 `models` 中选择同样结构的 `roles`，随 `computer start` 或 `computer resume` 的 JSON 一并提交，外层的 `model` 与 `providerId` 沿用执行角色。窗口预览有效期两分钟。

两类分角色任务的 `show` 都在 `execution` 下返回 `routes`、`usage`、`budget`、`steps` 和 `checks`，分别表示固定配置、调用次数、剩余预算、计划步骤和验收结果。
