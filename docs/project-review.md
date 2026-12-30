# 项目修改与只读审查

## 在手机或桌面对话中委派修改

在 Agent 托管的项目会话里，主人可以直接输入下列请求，也可以点输入框的 Codex 按钮填入起始文本，编辑后再发送。手机需通过主人身份连接。桌面窗口可以关闭，Windows 用户仍需登录，用户执行器须在线，该用户已登录 Microsoft Store 版 Codex。当前项目须有唯一可读取项目的 WS Reviewer，并允许外部审查。

```text
让 Codex 修改 `src/quantity.js` 和 `src/total.js`：数量必须是正整数，总价按数量乘以单价计算。
Ask Codex to modify "src/quantity.js" and "src/total.js": Reject zero quantities and multiply quantity by unit price.
```

1. 写明需要修改的每个相对路径和具体要求。每次支持 1 至 6 个现有 UTF-8 源文件，原文合计最多 32 KiB。含空格的路径用反引号或双引号括起。不支持通配符、新建、删除、移动或只读目录。不要提交含机密的代码。
2. **确认外发**。核对文件全文、要求与验收专家，确认后才把选中的源码和要求提交给 Codex。它只能返回提案。此时工作区保持原样。模型调用可能产生费用。
3. **确认写入**。检查所有文件的完整差异，合计最多 48 KiB。选择整批写入或拒绝，不能只应用其中一部分。两次确认分别有 15 分钟时限，可以换设备在同一会话继续。文件版本或权限已变化时请重新发起。
4. Agent 先暂存全部文件，再逐个原子替换。JavaScript 会先检查语法。WS Reviewer 在无工具的隔离会话里对照要求和全部改动做一次静态验收，不运行项目测试。可在原会话查看结果。

写入过程不保证其他程序在同一时刻看到所有新文件。写入失败、验收失败或中断恢复时会按相反顺序撤回本次写入。若文件被其他程序修改或替换，会保留外部修改并报告回滚冲突，请核对原文。任一确认前服务重启会使提案失效，需重新发起。

## 从命令行只读审查

从本机主人命令行预览并确认一次审查。Codex 检查一份文件快照，当前工作区的专家复核后把结果发回原会话。主人可以从桌面和已授权的手机查看、停止或确认收到。访客不能操作这条审查。

## 使用本机 Codex 登录

选择已登录 Codex 的交互用户，使用其默认登录目录。检查本机原生程序的来源和摘要。CLI 需要支持 `exec --ephemeral --ignore-user-config --ignore-rules --sandbox read-only --json`。把以下 PowerShell 示例中的实例名换成实际值。

```powershell
$instance = '维特'
$entry = (Get-Command codex.exe -CommandType Application).Source
& $entry login status
$sha = (Get-FileHash -LiteralPath $entry -Algorithm SHA256).Hash.ToLowerInvariant()
@{kind='codex'; entry=$entry; sha256=$sha; model='default'; auth='codex-login'} |
  ConvertTo-Json -Compress | opencot-agent --instance $instance runtime register review-cli --confirm
opencot-agent --instance $instance runtime enable review-cli --confirm
```

这种登记不需要给服务提供 Codex 密钥。它只用于项目审查或生成修改提案，不能用于通用对话、评测或切换执行引擎。程序升级后需要重新核对摘要并登记。已有专用 API Key 的 Codex 引擎也可以使用下面的预览、确认与回执命令。

## 预览与确认

使用该实例中项目会话的内部编号、同一项目已授权专家的完整全局 ID，以及项目内的相对文件名。只支持一份不超过 32 KiB 的文本源码。预览显示将发给 Codex 的输入，可能含有私人信息。检查内容并确认可向 Codex 和专家模型提供该文件。两个步骤都可能消耗额度。

```powershell
$rid = [guid]::NewGuid().ToString()
$spec = @{session=(Read-Host '会话编号'); expertUid=(Read-Host '专家全局 ID');
          file=(Read-Host '相对文件名'); requestId=$rid}
$preview = $spec | ConvertTo-Json -Compress |
  opencot-agent --instance $instance runtime preview-project review-cli --json | ConvertFrom-Json
$preview | Select-Object file,sha256,expert,model,reviewModel,input | Format-List
```

确认预览无误后，在两分钟内执行下面的命令。使用本机登录时，保持本机命令行运行到 Codex 交回结果。命令返回后，专家复核仍可能在后台进行。

```powershell
opencot-agent --instance $instance runtime run-project $rid $preview.ticket --confirm
opencot-agent --instance $instance runtime review-status $rid
```

## 停止与送达

审查或复核过程中可点「停止审查」，也可运行 `opencot-agent --instance $instance runtime stop-review $rid --confirm`。开始发回结果后停止按钮消失。已产生的调用费用可能仍会结算。

看到原会话里的汇总后，点「确认收到」，或运行 `opencot-agent --instance $instance runtime ack-review $rid --confirm`。另一端刷新后会移除同一提示。重复确认只保留第一次确认的时间。命令行状态中的 `done` 表示结果已经写回，`acknowledgedAt` 表示主人已确认。

断线时用同一个编号查询状态。服务重启时未确认结果的工作会标记为 `unknown`，不会自动重派。先查原会话和回执，再决定是否重新预览。停止、失败或结果待核实的提示可点「知道了」关闭，操作不会改变执行结果。

## 从命令行生成单文件修改提案并由工作区专家验收

沿用上面的执行器登记。主人在本机选择项目会话和同工作区已授权的专家，例如 WS Reviewer。一次只处理一个已有的 UTF-8 源文件，大小不超过 32 KiB。提案不支持新建、删除、移动文件或操作只读工作目录。请先检查要提供给两个模型的内容，避免发送机密资料。

```powershell
$rid = [guid]::NewGuid().ToString()
$spec = @{session=(Read-Host '项目会话编号'); expertUid=(Read-Host '验收专家全局 ID');
          file=(Read-Host '相对文件名'); instruction=(Read-Host '修改要求'); requestId=$rid}
$preview = $spec | ConvertTo-Json -Compress |
  opencot-agent --instance $instance runtime preview-change review-cli --json | ConvertFrom-Json
$preview | Select-Object file,sha256,expert,model,reviewModel,input | Format-List
```

核对外发内容，两分钟内调用以下命令。这里的 `--confirm` 只同意向 Codex 提交选定内容。使用本机登录时，在 Codex 交回提案前保持命令行开启。

```powershell
opencot-agent --instance $instance runtime run-change $rid $preview.ticket --confirm
opencot-agent --instance $instance runtime change-status $rid
```

1. 在主人手机或桌面打开原项目会话。Agent 校验每处替换的原文唯一且不重叠，自行生成完整差异。差异超过 48 KiB 会拒绝本次提案。生成期间可停止。
2. 展开差异，检查任务、文件和全部改动，在 15 分钟内选择写入或拒绝。断线时重新打开原会话核对进度。只有同一提案的一次明确批准可触发写入，访客无权查看或确认。文件、模型、专家、执行器、工作区或账号授权变化后需重新预览。
3. 批准后 Agent 在同目录原子替换文件。JavaScript 先做语法检查，随后由选定专家在无工具的隔离会话中对照需求、原文和新内容验收。专家只做静态评审，不执行项目代码或测试套件。
4. `done` 表示验收通过。验收失败、无法判断、超时或写入后进程重启时，Agent 检查当前版本再尝试恢复。若看到 `rolled-back`，原文已恢复。若看到 `rollback-conflict`，请保留现场、核对文件和备份，避免丢失他人的编辑。不要重复提交。

默认只在进程中保留候选内容，重启不会重放任务。审批后会在本机任务库临时保存回滚原文，验收通过或恢复成功后清空该字段。发生回滚冲突时保留原文供人工恢复。专家任务会保留验收输入与结果。关闭外部审查 `runtime review-policy off --confirm` 会停用新提案、中止现有提案并清除本实例的恢复点。

## 项目验证和恢复点

桌面和手机在批准前分别显示 JS 语法、项目测试、专家验收和写入状态。JS 语法检查仅读取候选文本。没有登记隔离测试时，项目测试显示未运行。专家意见只更新专家验收一栏。

主人可用已绑定项目的会话编号为该项目设置测试与恢复策略。每次配置都替换该项目的旧策略，使已有提案失效，并删除原恢复点。默认都不开启。

```powershell
$session = $spec.session
'{"engine":"suite","required":true,"retain":true}' |
  opencot-agent --instance $instance runtime change-policy $session --confirm
opencot-agent --instance $instance runtime change-points $session
```

先按[引擎登记说明](engines-v25.md)启用专用 Docker 测试引擎 `suite`。仅支持本机已登记的固定脚本、Docker 客户端和镜像摘要。两次独立运行分别接收原版和候选文件，禁用网络和宿主目录挂载。脚本用 `JSON.parse(input).files` 读取数组，每项含相对名 `file` 与内容 `text`。脚本以退出码 0 结束，标准输出只写一份 `{"passed":true}` 或 `{"passed":false}`。不要让被测代码自己生成这份回执。

默认只传入提案涉及的文件。若测试需要项目里的其他源码，可在上述配置加入 `"dependencies":["src/tax.js","tests/price.js"]`，最多 8 个已有 UTF-8 文件，使用正斜杠相对路径。不得与提案文件重合。每个文件仍受 32 KiB、凭据、链接和路径检查限制。两份输入使用同一批只读依赖，每份序列化后最多 64000 个字符。这是所选文件的验证范围。依赖清单中的源码不会发往提案模型或评审模型。

结果区分两版都通过、两版都失败、新增失败和已修复。隔离环境不可用、超出输入限制或回执无效时显示未运行。开启 `required` 后，只有候选测试通过才允许批准。JS 语法检查失败始终禁止写入。输入 `{"retain":true}` 仅启用恢复点。输入 `{}` 恢复默认设置。

Windows 系统服务可在支持隔离测试的用户执行器上线后选择已启用的 Docker 引擎。请由本机主人在当前模式下重新确认测试策略。服务经原有认证通道传递已固定的脚本、文件输入与摘要。用户执行器只使用 Docker Desktop 的标准安装路径，复核客户端和脚本摘要，在本机离线镜像内测试。此通道不能设置宿主机程序、参数、目录或挂载。执行器离线、撤权、版本不支持时不回退到服务进程运行 Docker。撤权后需再次确认策略。

开启 `retain` 后，本机使用凭据库密钥加密保存待审批内容和成功修改的恢复点。由手机发起时也可用 `change-points` 找到本机请求编号。主动重启前可先挂起待审批提案。重启后原审批失效，重新打开会核对项目、账号、授权、专家、文件与配置并重新检查候选，仍按原来的 15 分钟期限计算。不会再次发送给 Codex，仍需在原会话打开新差异并批准。

```powershell
opencot-agent --instance $instance runtime suspend-change $rid --confirm
opencot-agent --instance $instance runtime restore-change $rid --confirm
```

验收通过后可在 7 天内撤销。先预览所有反向差异，确认无误再使用两分钟内有效的单次票据。文件被其他程序改过，即使内容改回来，也可能因文件身份不同而拒绝操作。撤销后的原验收记录仍保留，`change-status` 中的 `evidence.write` 更新为 `rolled-back`。如遇 `conflict`，请保留现场并手工核对。恢复备份会清除测试配置和恢复点。

```powershell
$undo = opencot-agent --instance $instance runtime preview-undo $rid --json | ConvertFrom-Json
$undo.files | Format-List file,diff
opencot-agent --instance $instance runtime undo-change $rid $undo.ticket --confirm
```

普通备份与升级回退不会重放备份中的文件写入或撤销。过期清理仅处理本机数据库记录。旧版单文件日志缺少发布时的文件身份，无法确认当前文件是否仍是该次修改的结果时，会标记冲突并保留现场。

## 操作来源

外发和生成差异期间必须保持原用户执行器连接，断开后不会自动重发。差异生成后可在有效期内换端审阅，执行器临时重连不影响已返回的差异。显式关闭该实例的执行器会撤销待处理授权，即使重新开启也不能复用。批准时仍校验当前身份、文件原文、工作区、专家和授权，版本变化必须重新发起。

主人在当前项目会话中可查看最近 20 笔代码修改任务。发起、确认发送给 Codex、批准写入或拒绝分别记录设备短码与 Agent 接受操作的时间。命令行单文件提案的外发在发起时一并确认。批准后如验收失败，批准记录仍然保留，最终结果以任务状态为准。确认收到结果后仍能查看。升级前没有记录的设备不会补猜。

网页短码对应当前实例下的一份浏览器登记。同一浏览器重新连接时短码不变，换浏览器、切换浏览器配置或清除站点数据后可能变化。桌面端与本机命令行按入口区分。短码只帮助辨认来源，不代表硬件序列号，不能用于授权。记录按实例、会话及当前授权范围隔离，访客不能查看。
