# opencot-agent

用 Web 控制台或命令行管理个人智能体。默认仅在本机访问，可选用 HTTPS 为自己的其他设备授权。它在后台运行 OpenCoT Rust 内核，支持本地多会话、Telegram 主人私聊和可独立安装的消息渠道。你可以定时检查工作区、在手机上跟踪任务、审批新建文件，让智能体只在结果变化时主动通知你。Windows x64 可选安装系统服务，开机自动启动，注销后继续运行。无需 Electron 或 OpenCoT 桌面端。

[下载 v0.9.12](https://github.com/opencots/opencot-agent/releases/tag/v0.9.12) · [电脑操作](#电脑操作v0912) · [本机执行任务](#本机执行任务) · [插件与渠道](#插件与渠道) · [OpenCoT ID 与模型管理](#opencot-id-与模型管理) · [桌面端三种模式](#桌面端三种模式) · [Web 管理控制台](#web-管理控制台) · [远程访问与操作审计](#远程访问与操作审计) · [自动升级](#自动升级) · [备份与恢复](#备份与恢复) · [健康监控](#健康监控) · [Windows 常驻服务](#windows-常驻服务) · [Telegram 接入](#telegram-私聊与主人绑定) · [定时任务](#定时任务与主动推送) · [长期记忆](#长期记忆) · [从源码构建](#从源码构建) · [内核源码与署名](kernel/README.md)

## 电脑操作（v0.9.12）

本版新增后台队列、分步模型选择、工作区材料审核、目标跟进、角色协作、技能试用与版本比较。电脑操作默认关闭，需在本机安装并启用。

### 第一次使用

1. 在已登录、已解锁的 Windows x64 桌面启动 Agent。在**本机** Web 控制台打开「插件与渠道 → 渠道和工具」，安装并启用「电脑操作」。这里仅安装适配器。
2. 切到「电脑操作」，单独确认下载 [NVIDIA NOCA v0.0.1 Windows 控制器](https://github.com/NVIDIA/NOCA/releases/tag/v0.0.1)。宿主核对固定 SHA-256，启动时只运行电脑控制器，使用本机 HTTPS、临时证书和访问令牌。Windows 需允许运行本地 PowerShell 脚本。屏保、锁屏或桌面权限不足时启动会失败。返回用户桌面后请重新启动控制器。
3. 在记事本打开一份无敏感内容的测试清单。在本机聊天输入「电脑任务：检查清单，补上验收日期」，或直接在面板选择窗口。优先预览控件。缺少必要控件时，可选择截图。视觉候选依据模型名称推荐，实际图片能力取决于提供方。
4. 核对目标、预览内容、接收模型和调用上限，每行一项要求，最多 8 项。确认后才向模型分享。截图可能带有隐私信息，控件过滤也无法识别所有敏感内容。请勿选择密码、支付、管理终端等窗口。
5. 每个动作单独批准。截图模式下，批准鼠标键盘操作后请在 3 秒内切回目标窗口。窗口、焦点或内容变化可能使动作失效。默认需再次确认新观察，勾选自动分享后仅限同一窗口且标题不变。工具回执仍需逐次确认。
6. 对照实际状态和每项证据后手动验收。需要纠正时，在动作审批或验收页要求重新规划。随时点击「立即接管」或在本机聊天输入「立即接管」。接管会阻止后续派发，无法撤销已发出的输入或模型请求。

控件模式使用窗口公开的操作。截图模式支持点击、拖动、滚动、输入和有限快捷键。普通 Windows 实例可单独审批「改写剪贴板并输入相同文本」。[NOCA v0.0.1 的动作限制](https://github.com/NVIDIA/NOCA/blob/v0.0.1/controllers/docs/computer.md)包括拒绝组合粘贴操作，因此宿主先写入获批文本，再复核焦点和画面，通过控制器输入同一文本。中途接管或输入失败时，剪贴板可能已被改写。普通实例可手动打开记事本、画图、计算器或标准路径的 Excel，也可切换窗口。每次任务只授权一个窗口，遇到新窗口或弹窗请先接管。普通实例还可按任务允许申请工作区文本读取、新建文件、公开网页阅读、搜索和已配置的预设命令。请核对操作参数及其可能对其他应用造成的影响。

### 运行边界和恢复

- 独立用户实例可直接启动控制器。桌面端使用本机服务时，可通过同一服务的本机 Web 控制台操作。远程控制台和渠道无法发起电脑任务。
- Windows 系统服务无法直接操作交互桌面。请在已登录的用户终端中用同一实例的 `--home` 运行 `opencot-agent computer bridge --confirm`，首次会在当前用户目录下载并校验控制器。保持该终端打开，按 Ctrl+C 断开。桥接时仅允许已授权窗口操作，请手动打开和切换应用。注销后桌面任务需要重新连接和确认。
- 每个任务可设 2 至 24 次模型调用，默认 8 次，包含重规划和验收。单次设置最多 1600 个输出 token。实际费用由模型提供方计算。任务固定接收模型，失效时暂停。审批两分钟后失效。服务重启后需重新预览并确认恢复，派发途中中断会标记「结果不明」，请先人工核对，避免重复执行。恢复时需再次勾选工作区和工具权限。已确认分享的最近三条工具回执可在本次任务中继续用于规划，接管后清除。
- 过程回放展示事件时间线、动作类型和证据摘要。原始截图不写入任务记录或普通对话。任务目标、窗口标题、模型计划、反馈及验收结论会保存到本机，可能包含页面内容。请按敏感数据保管备份。
- 停用前先断开控制器。可单独移除已校验的下载包，然后在「渠道和工具」停用或卸载插件。卸载适配器会保留任务记录。

### 本机命令行

以下示例用于普通实例。将占位内容替换成上一步得到的值。安装、启动和每次授权都需要人在场。

```powershell
opencot-agent plugin install computer
opencot-agent plugin enable computer
opencot-agent computer install --confirm
opencot-agent computer launch --confirm
opencot-agent computer windows
'{"root":"WINDOW_ID","lane":"semantic"}' | opencot-agent computer preview
'{"ticket":"PREVIEW_ID","goal":"Check the list","providerId":"PROVIDER_ID","model":"MODEL_ID","limit":8}' | opencot-agent computer start --confirm
opencot-agent computer show RUN_ID
```

每次用 `show` 核对当前任务和 `pending.review`，从标准输入传入 `{"ticket":"PENDING_TICKET"}`。按实际状态分别执行 `computer approve RUN_ID --confirm`、`computer share RUN_ID --confirm` 或 `computer accept RUN_ID --confirm`。票据仅限当次操作。使用 `computer stop` 接管，`computer disconnect --confirm` 断开，`computer remove --confirm` 移除托管下载包。自管控制器使用 `computer connect --confirm`，从标准输入读取包含 `ca`、`port` 和 `token` 的 JSON，仅连接 127.0.0.1。

## Windows x64 快速开始

### 双击安装

1. 下载 [OpenCoT-Agent-Setup-0.9.12-x64.exe](https://github.com/opencots/opencot-agent/releases/download/v0.9.12/OpenCoT-Agent-Setup-0.9.12-x64.exe)。需要 Windows x64 和 .NET Framework 4.8。安装程序自带 Node.js 和 Rust 内核，无需另装 npm、Rust 或 Electron。
2. 用当前用户运行安装向导。可选择当前用户独享的本机空文件夹，默认装到 `%LOCALAPPDATA%\Programs\OpenCoT Agent`。安装器不修改系统 PATH。建议从本页关联的 GitHub Release 下载并核对 `SHA256SUMS`，此版本安装程序未添加 Authenticode 签名。
3. 保持完成页的「启动 OpenCoT Agent 并打开控制台」选中，或双击桌面和开始菜单里的 **OpenCoT Agent**。首次在「账号与模型」登录 OpenCoT ID，或在「实例配置」填写本地模型，然后点「启动实例」。后续双击时，已有配置的实例会自动启动。全程无需打开终端或输入管理地址。
4. 托盘图标可双击，右键菜单提供「打开管理控制台」、启停与重启、运行状态、Windows 服务管理、检查更新和退出。需要在停止状态下修改模型时，先从托盘停止实例，再用右键菜单打开控制台。

| 安装选项 | 行为 |
| --- | --- |
| 桌面快捷方式 | 默认开启。开始菜单始终保留入口。 |
| 登录后自动启动 | 默认关闭。登录当前 Windows 用户时启动托盘，自动启动已配置的普通实例，不弹出网页。 |
| 注册 Windows 系统服务 | 默认关闭。完成页启动后引导注册。先保存模型，确认管理员授权并按需输入服务凭据。服务开机自启，注销后仍然运行。可稍后在托盘菜单注册或移除。 |

使用平台账号时请在服务启动后到「账号与模型」为服务身份单独登录。注册服务需当前 Windows 用户可提升到管理员。使用普通实例时，快捷方式自动启动适合 Windows 加密存储、免密模型和已授权账号。环境变量模式需要启动程序能读取对应变量。

**本机控制台**仅监听随机回环端口。每次打开都会生成新的一次性链接。新的登录成功后，前一标签页的管理会话失效。关闭网页或退出托盘不停止后台智能体。退出托盘会同时关闭本次托盘提供的 Web 端口。

**更新与卸载**　托盘检查 GitHub 正式版，可打开发布页下载新版 EXE。在原目录覆盖安装。如有多个数据目录共用同一安装，请先停止其他实例并退出对应的托盘和命令行控制台。若仍有程序文件占用，安装器会在替换或卸载文件前中止，保留原安装和快捷方式。更新时会退出托盘，停止由本安装启动的普通实例。完成后重新打开即可。Windows 服务有独立运行副本，更新服务宿主或卸载程序前，请用托盘移除 Windows 服务，更新后按需重新注册。在 Windows「已安装的应用」中可卸载 OpenCoT Agent。默认数据目录 `%USERPROFILE%\.opencot-agent` 保留，含登录状态、会话、任务和备份。转交电脑前请先退出账号并妥善处理数据。

**已有 npm 用户**　EXE 与命令行默认读取同一实例目录，支持 `OPENCOT_AGENT_HOME`。请先停止旧实例。安装向导不会修改全局 npm 命令。可在安装目录的 `app` 子目录运行 `.\opencot-agent.cmd`。如需自定义数据目录，确保快捷方式启动时也能读取该环境变量。

### 使用 npm 安装

安装 **64 位 Node.js 22.16 或更高版本**，确认 `node -v` 和 `npm -v` 可用。在 PowerShell 中执行以下命令。安装包包含已编译的 Rust 内核，无需安装 Rust。

```powershell
npm install -g https://github.com/opencots/opencot-agent/releases/download/v0.9.12/opencot-agent-0.9.12-win32-x64.tgz
opencot-agent --version
```

如需先校验文件，从发布页下载 `.tgz` 和 `SHA256SUMS`，用 `Get-FileHash .\opencot-agent-0.9.12-win32-x64.tgz -Algorithm SHA256` 核对后，在下载目录执行 `npm install -g .\opencot-agent-0.9.12-win32-x64.tgz`。

**升级到 v0.9.12** 时，普通实例先运行 `opencot-agent stop`。若旧版本已注册 Windows 服务，请在原用户的管理员终端先运行 `opencot-agent service uninstall`，再执行上面的 npm 安装命令，最后[重新安装服务](#安装和检查)。这会重建服务运行副本和凭据，原有配置、会话、任务和记忆保留，无需重新初始化。使用自定义数据目录时每一步都指定相同的 `--home`。

## OpenCoT ID 与模型管理

在运行智能体的 Windows 电脑上双击快捷方式或执行 `opencot-agent web`，从左侧进入「账号与模型」。P7 桌面端的本机服务模式也使用同一页面。首次在空数据目录完成登录时，只要账号有可用模型，Agent 会自动设置主模型 `cloud`，优先使用 `gpt-6-luna`，否则使用列表首项。已有实例保留原来的主模型、工作区和自定义名称。账号登录、授权设备、模型配置和钱包查询仅在本机提供，远程 HTTPS 控制台的管理角色也不能操作这些接口。

| 来源 | 配置方式 | 用量和余额 |
| --- | --- | --- |
| 账户模型 | 登录 OpenCoT ID 后自动获取，可直接在对话中切换 | 使用该账号的账户余额 |
| 独立 Token | 填入 `oct_` 开头的独立模型凭据，点击「读取 Token 可用模型」 | 每个 Token 单独计费 |
| 自有服务商 BYOK | 输入兼容 OpenAI Chat Completions 的根地址、模型 ID 及服务商密钥，也可使用本机免密模型 | 在对应服务商查看 |

### 对话中切换模型

在本机「智能对话」中选择会话，直接发送下面的指令，或者使用「会话模型」下拉框。命令行的同名会话共用选择，已绑定的 Telegram 主人私聊有自己的独立选择。远程 HTTPS 控制台不能切换模型。

| 直接说 | 效果 |
| --- | --- |
| 你有什么模型？ | 立即查询账号可用模型和本机配置，标出当前选择。也可以说「查看模型」「你能用哪些模型」 |
| 当前模型 | 查看当前选择 |
| 给我切换一个模型 | 按配置顺序选择下一个，优先同一站点和账号 |
| 切换到 sol | 按配置名选择，也可以说「切到 gpt-6.2-sol」或「切到 Sol」 |
| 切换到 BYOK | 选择已配置的 BYOK。有多个匹配时请指定配置名 |
| 恢复默认模型 | 重新跟随实例主模型和已有的备用策略 |

每条指令请单独发送。也支持 `/model`、`/model current`、`/model next`、`/model use 配置名` 和 `/model reset`。模型管理指令由本机处理，不提交给模型推理。切换会从当前会话的下一条消息生效，保留上下文，无需重启，也不会修改其他会话、实例主模型或定时任务。选择保存在数据目录的 `chat-models.sqlite`，随备份保存。重启后沿用，若原配置已失效则需重新选择。

查询和切换时会向 `dev.opencot.ai` 重新获取当前账号的模型。打开的本机对话页约每分钟刷新一次下拉框。账号新增的模型会直接出现，不占用本机配置名额，无需重复添加或重启。相同账号和模型已有本机配置时沿用原名。`models list` 管理本机保存的配置，`account status` 查看账号模型，`chat "你有什么模型"` 查看当前会话的可用列表。网络异常时会提示无法读取账号列表，本机模型仍可使用。

除自动发现的账户模型外，还可以使用独立 Token、已保存密钥的 BYOK 或免密模型。账号必须匹配，并有目标模型的使用权。环境变量中的主密钥不会转给其他配置。Windows 服务只能使用自身可访问的凭据。跨站点或账号时，后续请求可能向另一方发送本会话历史、相关记忆和工具结果。核对服务商后，在当前会话两分钟内回复「确认切换」或「取消切换」。手动选定模型时不会自动改走备用模型。

```powershell
opencot-agent chat --session work "查看模型"
opencot-agent chat --session work "切换到 sol"
opencot-agent chat --session work "继续刚才的讨论"
opencot-agent chat --session work "恢复默认模型"
```

### 登录与设备

```powershell
opencot-agent account login
opencot-agent account status
opencot-agent balance --account
opencot-agent start
opencot-agent chat "你有什么模型？"
```

在本机 Web 控制台点击「登录 OpenCoT ID」，前往 `dev.opencot.ai`，核对申请权限的应用为 **OpenCoT Agent**。继续后由 `id.opencot.ai` 完成统一身份验证。五分钟内确认或取消授权，原标签页会自动回到「账号与模型」。请保留该标签页和控制台进程。复制到另一个浏览器不会转移控制台管理权限。

CLI 用户请在同一台电脑的浏览器打开临时链接，完成后回到终端查看结果。`--json` 模式先输出一行登录地址和流程编号，再输出一行登录结果。链接只用于本人本次登录，请勿转发或写入共享日志。桌面窗口若拦截了外部链接，可在对话框中复制地址。如需额外保存别名，在停止实例后执行 `opencot-agent models add work --kind account --model MODEL_ID`，将 `MODEL_ID` 换成账号可用的模型 ID。

新登录需要开发站部署 `/agent/authorize` 并启用独立客户端 `opencot-agent`。若页面返回 404 或提示客户端未启用，请保留原登录，待站点就绪后再试。旧会话可继续用原客户端刷新和注销，无需清空数据。独立 Token 和 BYOK 无需经过该登录页。

主站启用相同授权页后，可在启动控制台或 CLI 的 PowerShell 里设置 `$env:OPENCOT_AGENT_LOGIN_SITE='https://opencot.ai'`。未设置时默认走开发站。只接受这两个站点，切换入口不改变身份签发方、账号或模型服务地址。

- 账号登录使用 `id.opencot.ai` 的授权码和 PKCE、本机回环回调及 Windows 当前身份加密存储。内核校验身份后获取平台模型，授权过期时尝试刷新一次。撤销设备或会话后需要重新登录。每个账户模型配置固定关联一个账号，换账号不会把原配置的请求转交给新账号。
- `opencot-agent account bind` 需要本人在本机系统窗口确认。`account status` 可查看设备编号，`account revoke DEVICE_ID` 撤销目标设备，`account logout` 清除本机登录并尝试注销云端会话。若出现 `pending: true`，请在账号中心核对远端会话。绑定与撤销不会改变 Telegram 主人或控制台设备角色。
- 账号会话保存在实例内独立的 `runtime.agent-id.sqlite` 中。Windows 系统服务使用 `runtime.agent-service.sqlite`。业务快照不包含这两个登录库。还原配置不会恢复旧的登录状态，迁移到新机器需要重新授权。

### 独立 Token 和 BYOK

以下 Windows PowerShell 7 示例隐藏键盘输入。分别运行所需命令，替换模型名和第三方服务地址。添加或切换模型前先停止普通实例。若已注册 Windows 服务，按升级说明先卸载服务。切换主模型或备用模型前需解除已有 Telegram 绑定。

```powershell
Read-Host "OpenCoT Token" -MaskInput | opencot-agent models add studio --kind token --model MODEL_ID --key-stdin
Read-Host "Provider key" -MaskInput | opencot-agent models add work --kind byok --base-url https://api.example.com/v1 --model MODEL_ID --key-stdin
opencot-agent models add local --kind byok --base-url http://127.0.0.1:11434/v1 --model qwen2.5:7b --auth none
opencot-agent models list
opencot-agent models use studio
opencot-agent start
opencot-agent balance studio
```

- 可保留 24 组配置。名称仅含英文字母、数字、下划线及短横线，最长 40 位，`off` 为保留字。`models remove NAME` 移除未使用的配置及其专用密钥。已经生成的历史备份仍可能包含受保护的模型密钥，请妥善保管。
- `--key-stdin` 在 Windows 上使用加密存储。使用 `--auth env` 时，启动前为当前模型设置 `OPENCOT_AGENT_API_KEY`。切换服务商时请同步替换环境变量。独立 Token 固定使用 `https://dev.opencot.ai/v1`，不能将它填给第三方服务。BYOK 直接连接自行配置的服务商。请勿使用账号登录凭据、控制台设备凭据或管理员凭据作为模型 Key。
- `balance` 默认读取主模型，也可指定配置名称。`balance --account` 查询当前登录账号。结果包括可用模型、美元余额、累计消费、到期信息、每次调用的输入、缓存和输出 Token 数及费用，按平台实际响应展示。可在命令中加 `--before NEXT` 读取下一页，`NEXT` 来自上页的 `usage.next`。暂时取不到的数据留空。充值和发放额度仍由平台处理。

### 可选备用模型

仅当主模型使用平台账号或独立 Token 时，可以显式选择使用 Windows 加密存储或免密的 BYOK 作为备用。请先确认该服务商可信。切换时，消息、上下文、相关记忆和任务数据会发给备用服务商。可在停止实例后执行以下命令。

```powershell
opencot-agent models fallback local --confirm
opencot-agent models fallback off
```

上面两行分别开启和关闭备用。开启后，每轮调用前检查平台钱包和模型列表。平台无法访问、可用余额为零或模型已下线时，改用备用模型。已发出的请求即使失败也不会自动重放。`status` 的 `lastSelection` 显示最近一次选择。切换主模型会清除备用配置。变更模型或备用配置可能使旧任务变为 `blocked`，请核对后重新建立计划。

### Windows 服务使用账号模型

先在交互用户下登录并选好账号模型，再安装 Windows 服务。服务启动后，在同一台机器上执行 `opencot-agent account login --service`，使用与主模型关联的账号授权。`account status --service`、`balance --account --service` 和 `account logout --service` 分别查询、查看账单及退出服务身份。服务使用自己的凭据，登录前平台模型不可用，明确配置的备用模型仍可工作。

安装或刷新服务时，独立 Token 和 BYOK 主模型需通过 `OPENCOT_AGENT_API_KEY` 提供本次凭据。若备用模型使用加密存储，还需单独提供 `OPENCOT_AGENT_FALLBACK_API_KEY`。服务将凭据保护在专用运行目录中。命令执行后请清除终端中的临时变量。

## 桌面端三种模式

OpenCoT 桌面端接入 P7 后，在「设置 → 外观 → 运行模式」或使用 `Ctrl+Alt+M` 切换。请先保存正在编辑的内容，保存模式将重启桌面端。桌面端首次启动默认使用独立模式。

| 模式 | 使用的内核与数据 | 关闭桌面窗口 |
| --- | --- | --- |
| 独立模式 | 原有桌面内核、项目、扩展和桌面会话 | 沿用桌面的后台设置 |
| 本机服务模式 | 本机 `opencot-agent` 实例的会话、任务、记忆和配置 | 关闭临时控制台，服务继续运行 |
| 远程服务模式 | 指定 HTTPS 主机上的智能体，按设备角色授权 | 断开桌面连接，远程服务继续运行 |

两种服务模式使用智能体控制台界面。桌面端跳过自身内核、扩展、托盘和消息通道的启动。需要桌面编辑器或扩展时切回独立模式。切换不会迁移、合并或删除历史记录。独立模式可以和服务同时运行，请分开数据目录，避免重复配置同一 Bot 或重复定时任务。

### 接入 OpenCoT 桌面源码

安装包带有 [桌面连接模块和接入脚本](desktop/)，已有桌面二进制需要更新到包含这些模块的版本。在有完整 OpenCoT 桌面源码和开发依赖的机器上，可在桌面仓库根目录运行以下 PowerShell 命令。已集成的桌面源码可直接构建。独立服务和浏览器控制台无需 Electron。

```powershell
$adapter = Join-Path (npm root -g) 'opencot-agent/desktop/install.mjs'
node $adapter . --check
node $adapter .
pnpm --dir apps/desktop typecheck
pnpm --dir apps/desktop build
```

脚本先检查版本对应的主进程入口、预加载脚本和外观设置，再写入两个新模块和三处接入点。`--check` 仅预览，重复执行会跳过相同内容。若桌面版本不同或已修改过连接模块，请先核对差异。

### 连接本机服务

1. 在本机安装完整的 v0.9.12 包。已有实例可运行 `opencot-agent start`。首次使用也可在桌面上直接连接空目录，按下方「Web 管理控制台」步骤配置并启动实例。
2. 选择「本机服务模式」，填写与 CLI 的 `--home` 一致的绝对路径。默认使用 `OPENCOT_AGENT_HOME` 或 `~/.opencot-agent`。这里填写智能体数据目录，工作区路径另在实例配置中指定。
3. 桌面端从 PATH 查找 Node.js 和全局安装的 CLI。自定义 npm 前缀可在启动桌面前设置 `OPENCOT_AGENT_CLI` 为受信任的 `opencot-agent/src/cli.mjs` 绝对路径。桌面端启动仅监听回环地址的临时控制台，以一次性链接登录，通过现有本机管道连接后台。窗口关闭或桌面进程退出后，管道断开，临时控制台随之退出。

### 连接远程服务

在服务所在机器按[远程访问与操作审计](#远程访问与操作审计)准备证书并授权设备。以下命令中的 IP 和证书文件请换成实际值。

```powershell
opencot-agent web grant --name laptop --role owner --days 30
opencot-agent web --remote --listen 192.168.1.10 --port 8443 --cert chain.pem --key key.pem --allow-workspace
```

- 在桌面端选择「远程服务模式」，仅填受信任的 HTTPS 根地址，例如 `https://192.168.1.10:8443`。设备凭据在登录页输入。远程控制台进程需要保持运行。使用域名时配置对应的 `--hostname` 和证书。
- **只有主动加上 `--allow-workspace` 时，该监听端口的所有 `owner` 设备才能访问服务的命名会话和长期记忆、发送模型请求并使用已有的只读工作区工具。** 这可能涉及私有文件和模型费用，请先核对现有授权。省略开关保留原有远程管理范围。`viewer` 和 `operator` 始终无法使用这些功能。
- 连接窗口不加载桌面预加载脚本，使用隔离的临时浏览器会话。配置文件 `agent-connection.json` 仅保存当前模式及其目录或地址。重开远程窗口需重新登录。连接失败时，通过「运行模式」菜单重新连接或切换，桌面不会自行改用独立内核。
- 同一服务的桌面、本机 Web 与 CLI 共用 `main` 或指定名称的会话。界面列出最近 100 个内核会话中的个人会话，更早的可按名称打开。每次读取最多 100 条、约 2 MiB 的用户及助手文本。点击刷新同步其他设备的消息。任务、Telegram 私聊及 `probe-` 探测会话不进入列表。长期记忆支持查看和新增，Telegram 私聊记忆单独保存。审计记录操作类型和结果，不记录提示词、回复或笔记正文。

## Web 管理控制台

在本机终端执行以下命令。可从空目录开始，也可直接打开现有实例。**从 v0.8.0 或更早版本升级时要安装上面的完整包**，后台自动升级仅更新运行时与内核，不会添加全局命令或替换控制台。

```powershell
opencot-agent web
```

1. 在 10 分钟内用同一台机器的浏览器打开终端打印的完整链接。首次登录后链接失效，地址栏会清除凭据。
2. 新实例会进入「实例配置」。填写兼容 OpenAI 的服务地址、模型名称和认证方式。工作区可留空，也可填已有目录的绝对路径。保存后点「启动实例」。安装包不含模型权重，启动成功仅表示后台和内核就绪。
3. 在「任务管理」点「新建任务」，选择「固定提醒」和「立即执行一次」。点击任务名称查看结果，全程无需请求模型。未开启推送时，提醒只记在本机执行记录中。
4. 管理完成后，在终端按 Ctrl+C 关闭控制台。关闭控制台不会停止智能体。要停止后台，请在页面中点「停止实例」或运行 `opencot-agent stop`。

| 页面 | 能做什么 |
| --- | --- |
| 账号与模型 | 在本机登录 OpenCoT ID，管理独立 Token、BYOK、主备模型及余额 |
| 运行概览 | 查看实例状态、运行时版本、内核与进程、工作区和最近 5 个任务。启动或停止普通后台和已注册的 Windows 服务 |
| 智能对话 | 新建或续接命名会话，查看最近的消息，通过 Ctrl+Enter 发送，在本机[按会话切换模型](#对话中切换模型) |
| 长期记忆 | 查看最近 100 条工作区记忆，手动保存新笔记 |
| 任务管理 | 搜索和筛选模型任务、文件监测及固定提醒。选择单次、每天、固定间隔或 Cron。设置时区、错过策略、免打扰、推送上限。手动执行、暂停、恢复、取消或查看最近 30 次执行记录 |
| 健康监控 | 查看内核延迟、后台进程内存、磁盘余量、调度、消息积压与告警。可见页面约每 5 秒更新，趋势图整合当前页面采样和后台约每 30 秒保存的记录，最多显示近 2 小时 |
| 备份与升级 | 运行中可创建和校验本机快照、切换每日备份、检查新版本，或启停自动升级。备份不包含工作区文件 |
| 实例配置 | 查看模型、工作区、服务注册和 Telegram 绑定状态。运行中可设置本地长期记忆的每日整理时间和时区 |

**配置和任务边界**

- 模型和工作区仅在实例已停、没有绑定 Telegram 且未注册 Windows 服务时可改。变更模型、认证方式或工作区会阻止旧配置下的计划继续执行。不同信任范围的模型或工作区应使用独立的 `--home`。
- 选择 Windows 加密存储时，密钥仅在保存时提交给本机内核，不会从配置页读回。环境变量模式建议先保存，再在设置了 `OPENCOT_AGENT_API_KEY` 的终端执行 `opencot-agent start`。更换模型服务后，旧控制台不会向新服务转交原有环境密钥。
- 本机创建的启用或暂停计划可在详情页编辑。编辑会保留编号、暂停状态和历史，重新计算下次执行时间，重置变化监测基准，取消尚未进入投递队列的旧通知。正在执行、排队、已结束或 Telegram 创建的计划不支持编辑。指定时间按浏览器本地时间输入，重复计划按所选时区执行。
- Windows 服务启停需要管理员权限。服务安装、主人绑定、数据恢复、手动升级和回退请用命令行。消息仍按原有主人身份和审批规则处理。

**本机访问**　`web` 默认仅监听 `127.0.0.1` 的随机端口，可用 `--port 8787` 指定端口，用 `--home DIR` 选择实例。后台不会自动打开 Web 端口。链接只可兑换一次，会话凭据保存在当前标签页的 `sessionStorage` 中，最长 8 小时。退出或到期后，停止本次 `web` 命令并重新运行即可获取新链接。链接与 `--json` 输出均含管理凭据，请勿转发、记入共享日志或将端口映射到公网。控制台不需要外部脚本、字体或 CDN。

## 远程访问与操作审计

远程访问默认关闭。单一主人可以给自己的手机、笔记本等设备分别授权。每个数据目录独立管理凭据，Web 权限与 Telegram 主人绑定和文件审批相互独立。建议通过受信任的局域网或 VPN 连接。程序不会开启防火墙、映射路由器端口、创建公网隧道或安装根证书。

### 1. 在主机上授权设备

先完成本机初始化。运行 `opencot-agent web`，在「访问与审计」中点击「授权设备」，填写设备名称、权限和有效期。也可以在主机终端运行以下命令。自定义数据目录时，各步都要指定相同的 `--home DIR`。

```powershell
opencot-agent web grant --name "随身笔记本" --role operator --days 30
opencot-agent web devices
```

签发结果中的 `credential` 只显示一次。它是可重复登录的随机凭据，持有者可以使用对应权限，不与硬件绑定。请通过私密渠道转到设备并使用密码管理器保管。勿放入网址、脚本、工单或共享日志。遗失时撤销旧凭据并重新签发。有效期为 1 至 90 天，默认 30 天，最多 64 台有效设备。省略 `--role` 时只授予只读权限。

| 设备权限 | 可以执行的操作 |
| --- | --- |
| `viewer` 只读 | 查看健康趋势、运行版本、调度和投递计数，以及任务编号、计划和状态。隐藏任务名称、提示词、执行结果、模型配置和本机路径 |
| `operator` 任务操作 | 拥有只读能力，还可立即执行、暂停和恢复现有任务。执行任务可能调用收费模型或发送通知 |
| `owner` 管理 | 可查看完整任务、结果和配置，创建、编辑及取消计划，启停实例，设置记忆维护时间，管理备份、自动升级和查看审计记录 |

所有远程权限由服务端逐次检查。即使使用 `owner`，设备授权管理、修改模型连接和工作区仍需本机操作。主人绑定、服务安装、备份恢复和手动版本切换保留在命令行。只向本人信任的设备授予管理权限，优先以普通用户运行控制台。控制 Windows 服务时需要相应系统权限。

### 2. 显式启动 HTTPS 监听

准备浏览器信任的 PEM 证书链和对应的无口令 PEM 私钥。证书须在有效期内，且其 SAN 包含访问用的 DNS 名称或 IP。私钥放在模型工作区之外、仅运行账户可读的目录中。使用专用主机名，不和不受信任的其他 Web 服务共用。下面示例假设主机有 `192.168.1.10` 这个地址，设备能将 `agent.example.com` 解析到该地址。请按实际情况替换地址、域名和证书路径。

```powershell
opencot-agent web --remote --listen 192.168.1.10 --hostname agent.example.com --port 8443 --cert "C:\agent-tls\chain.pem" --key "C:\agent-tls\key.pem"
```

- `--listen` 必须是具体的本机 IP，不支持 `0.0.0.0` 或 `::` 通配监听。省略 `--hostname` 时直接用监听 IP 访问，需要对应 IP 证书。端口默认 8443。远程模式要求 TLS 1.2 或以上，不能退回明文 HTTP。
- 在设备浏览器打开终端输出的地址，例如 `https://agent.example.com:8443/`，核对地址与证书后输入设备凭据。遇到证书警告请先修正信任链、主机名或系统时间。需要放行网络时，仅向指定设备或私有网段开放该端口。
- 登录后使用 `Secure`、`HttpOnly`、`SameSite=Strict` 的主机 Cookie。会话最长 8 小时，且不超过设备有效期。连续失败会按来源 IP 限流。浏览器退出只结束当前会话。控制台进程结束后所有该进程的远程会话失效。
- 保持终端运行，按 Ctrl+C 关闭远程监听，后台智能体继续运行。证书更新、更换模型或工作区、变更 Telegram 绑定后请重启远程控制台。进程发现配置身份变化时会停止接受原有授权请求。已有设备授权随数据目录保留，变更信任范围前应先撤销旧设备。

### 3. 撤销设备与核查操作

在本机「访问与审计」里点击设备旁的「撤销」。或者先列出设备，再用输出中的 `id` 执行撤销。已打开的会话从下一次请求起失效，已开始的任务不会被撤回。

```powershell
opencot-agent web devices
opencot-agent web revoke 0123456789abcdef
opencot-agent web audit --limit 50
opencot-agent web audit --limit 50 --before 101 --json
```

审计按序号倒序返回。`--before` 指定上一页最小序号，`--limit` 可选 1 至 200。页面支持翻页和按结果筛选。记录覆盖本机及远程 Web 控制台的登录、退出、拒绝、失败、敏感读取、修改操作和 `web` 授权管理子命令。常规成功轮询、其他 CLI 命令和 Telegram 消息不计入这份日志。记录包含时间、来源 IP、设备编号、角色、操作、对象编号和结果，不记录请求正文、凭据、Cookie、任务内容和密钥。写操作先记录再执行，若中途进程终止，未确认结果显示「待确认」，请核对实例实际状态。

授权摘要、撤销状态和最近 10,000 条审计记录保存在数据目录的 `web-access.sqlite`，与业务快照分离。还原旧快照不会恢复已撤销的设备。迁移到新的数据目录时请重新授权。请保护该文件和主机账户，有本机写权限的人员可以修改 SQLite 数据，需长期独立留档时请定期导出。

## 命令行使用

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

## Windows 常驻服务

普通 `start` 适合在当前登录会话使用。需要登录前自动运行、注销后继续接收消息或宿主崩溃后自动恢复时，安装 Windows 服务。每个数据目录对应一个服务，沿用该目录的会话、记忆、任务和消息队列。安装 npm 包本身不会修改 Windows 服务配置。

### 安装和检查

先用上面的步骤初始化并试用。确认没有进行中的对话后，使用**原 Windows 用户**以管理员身份打开 PowerShell。如果原来用过 `--home` 或 `OPENCOT_AGENT_HOME`，在新终端中指定同一目录。以下示例适用于无需密钥的本地模型，且未绑定 Telegram。

```powershell
opencot-agent stop
opencot-agent service install
opencot-agent service status
opencot-agent doctor
```

`service install` 注册为自动启动并立即启动。`service status --json` 的 `state` 是 Windows 服务状态，`agent.state` 是智能体状态。确认前者为 `running`，后者为 `ready`，并检查 `autoStart` 是否为 `true`。`doctor --probe` 可进一步验证模型。

**服务账户需要单独的凭据。** 如果用过 `--auth env` 或 `--key-stdin`，在安装时重新提供模型密钥。绑定 Telegram 后还需提供 Bot Token。下面的 PowerShell 7 示例适合两者都需要的情况，未使用的输入行可删去。

```powershell
opencot-agent stop
try {
  $env:OPENCOT_AGENT_API_KEY = Read-Host "Model API key" -MaskInput
  $env:OPENCOT_AGENT_TELEGRAM_TOKEN = Read-Host "Telegram Bot Token" -MaskInput
  opencot-agent service install
} finally {
  Remove-Item Env:OPENCOT_AGENT_API_KEY, Env:OPENCOT_AGENT_TELEGRAM_TOKEN -ErrorAction SilentlyContinue
}
```

服务由 Windows 服务控制管理器以专用虚拟账户 `NT SERVICE\OpenCoTAgent-…` 运行，无需提供 Windows 密码。安装器给该账户授予数据目录的修改权限，卸载时移除该授权。使用私有本地目录，避免共享目录、映射盘和依赖用户登录后解锁的文件。外部工作区需要单独给 `service status` 中的 `account` 授予所需权限。安装器不会自动放宽外部工作区权限。若使用本地模型，模型服务器也需要能在注销后运行。

安装时把当前 Node.js、应用代码和内核复制到 `%ProgramFiles%\OpenCoTAgent-…`。服务凭据通过标准输入传递，以机器范围 DPAPI 加密后保存在该受限目录。机器范围加密依赖目录权限，切勿分享 `credentials.bin` 或放宽权限。原用户凭据保持不变。服务不继承终端为此次会话设置的代理、环境变量或驱动器映射。

### 服务管理与排障

| 命令 | 效果 |
| --- | --- |
| `opencot-agent service status` | 查看注册状态、启动类型、账户、智能体与最近事件 |
| `opencot-agent service start` / `stop` / `restart` | 启动、停止、重启。已注册时普通 `start` 和 `stop` 也经 Windows 管理 |
| `opencot-agent service disable` / `enable` | 切换为手动或开机自动启动，保持当前运行状态 |
| `opencot-agent service logs` | 查看最近 50 条服务事件，UTC 时间。`service.log` 达到约 128 KiB 时轮换，保留上一份 |
| `opencot-agent service refresh` | 停止后重新读取所需环境变量，更新服务凭据，再运行 `service start` |
| `opencot-agent service uninstall` | 停止服务，移除注册、运行副本和服务凭据。保留用户数据和事件日志 |

- 变更服务需要管理员权限。正常停止时先请求关闭，最多等待工作进程 15 秒。请等重要任务结束后再操作。服务模式不支持同时 `start --foreground`。
- 内核退出会由后台进程重启，连续失败时等待时间从 0.5 秒增加到最多 30 秒。每 10 秒检查内核，连续三次探测失败时重启内核。工作进程退出或 60 秒无心跳会触发宿主退出。Windows 在宿主异常退出后依次等待 5、15、60 秒重试，之后每次等待 60 秒，连续一小时无故障后重置计数。已开始的对话不会自动重放。
- 手动停止时，服务会在 65 秒内忽略已排队的恢复启动。用 `service start` 可立即恢复，重启系统也会解除此保护。需要长期停用时执行 `service disable` 和 `service stop`。
- 如果状态显示 `stopped` 或 `recovering`，查看 `service logs` 和 Windows 事件查看器的“系统”日志。安装后启动失败可能仍保留注册，修复后用 `service start`。出现 `profile-changed` 时，先停止服务，按上例准备新凭据，把 `service install` 换成 `service refresh`，然后 `service start`。更换模型、工作区、Telegram 绑定或密钥时也用此流程。
- 手动更新 CLI、服务宿主、Node.js 或自编译内核前，先运行 `service uninstall`，更新后重新 `service install`。卸载服务会清除该服务的升级缓存和自动升级设置。日常更新运行版直接使用 `update` 命令。

可用 `Get-Process -Id (opencot-agent status --json | ConvertFrom-Json).pid | Select-Object Id, SessionId` 验证后台进程位于 Session 0。实机验收时，可先创建一个定时提醒，再在方便时注销并检查绑定手机是否收到消息。重启后可用同样方式检查首次登录前的投递，并在登录后查看任务历史。电脑关机或睡眠期间不会执行任务。

## 自动升级

Windows x64 从 v0.5.0 起可以按实例更新后台智能体和 Rust 内核。自动升级默认关闭。在运行中的普通实例或 Windows 服务上执行以下命令。

```powershell
opencot-agent update check
opencot-agent update enable
opencot-agent update status
```

| 命令 | 用途 |
| --- | --- |
| `update check` | 只查询官方仓库的最新稳定版 |
| `update enable` / `update disable` | 打开或关闭自动检查与安装 |
| `update apply` | 立即检查并安装更新，繁忙时请稍后重试 |
| `update status` | 查看启动器、运行版、上次检查、失败原因和升级记录 |
| `update rollback` | 回退到保留的上一运行版，保留当前数据并关闭自动升级 |

开启后在空闲时检查，此后约每 24 小时一次。网络或校验失败约一小时后再试。只接受 [opencots/opencot-agent 正式 Release](https://github.com/opencots/opencot-agent/releases)。从 GitHub HTTPS 接口获取附件摘要，核对 `SHA256SUMS` 和安装包，再提取运行文件。验证信任官方 GitHub 仓库，未使用独立发布签名。

有对话、任务、待审批操作或收发积压时暂缓切换。旧内核关闭后先做备份，新版通过本地启动检查才接受请求。启动失败会自动恢复切换前的版本与数据，阻止反复安装同一个失败版本。若进程在试启动时中断，下次启动会先恢复。

`--version` 显示已安装的 CLI 版本，`update status` 的 `current` 显示实际运行版。自动升级保留全局 CLI、Windows 服务宿主和 Node.js。若新版本需要更高版本的启动器，请手动更新安装包。普通后台缓存位于 `%LOCALAPPDATA%\OpenCoTAgent` 下，Windows 服务使用自己的受保护安装目录。两种模式分别保存升级设置与运行包。

## 备份与恢复

```powershell
opencot-agent backup create
opencot-agent backup list
opencot-agent backup enable
opencot-agent backup status
```

`backup create` 可停机执行，也可在空闲时在线执行，写入会短暂停顿。`backup enable` 开启每日备份，首次空闲检查即执行，此后每隔约 24 小时一次。`backup disable` 停用。每日快照保留最近 7 份。手动和升级快照不自动删除，请留意磁盘空间。即使未开启每日备份，每次版本切换前仍会备份。

快照默认保存在数据目录的 `backups/编号`。清单记录配置、内核与会话数据库、长期记忆、任务和 Telegram 队列中实际存在的文件及 SHA-256。SQLite 快照包含已提交的 WAL 数据。工作区项目文件、Windows 服务凭据、环境变量、运行包、健康记录和维护开关不随快照恢复。备份可能含有聊天记录和用户加密凭据，请存放在私有位置，另存一份到其他磁盘，且只恢复可信来源的备份。

停机后可给 `backup create`、`list`、`verify` 和 `restore` 指定相同的 `--dir D:\agent-backups`。备份目录应在模型工作区之外。恢复限定在原数据目录路径，用户加密的密钥仍需原 Windows 用户。以下示例使用默认备份目录。

```powershell
opencot-agent backup list
$id = Read-Host "Backup ID"
opencot-agent backup verify $id
if ($LASTEXITCODE -ne 0) { throw "Backup verification failed" }
opencot-agent stop
opencot-agent backup restore $id --confirm
if ($LASTEXITCODE -ne 0) { throw "Restore failed" }
opencot-agent start
opencot-agent health
opencot-agent task list
```

- 恢复要求独占数据目录，验证文件和数据库后才替换。原文件保存在 `before-编号`。替换中断后启动会被阻止，确认实例已停后运行 `opencot-agent backup recover --confirm` 撤销未完成的替换。
- 手动恢复会暂停活动任务、标记中断的执行、取消旧的未投递消息和待审批操作。用 `task resume ID` 逐项恢复。备份中的 Telegram 主人若已解绑或更换，恢复会被拒绝。恢复已绑定的实例会更新收件起始时间，避免重放历史请求。
- 恢复后按原认证方式准备密钥。若 Windows 服务绑定了 Telegram 或模型配置发生变化，启动前按[服务凭据说明](#安装和检查)准备环境变量，再运行 `opencot-agent service refresh`。

## 健康监控

```powershell
opencot-agent health --json
opencot-agent health history
opencot-agent health watch
```

运行期间约每 30 秒采样，数据目录的 `health.json` 保留最近 288 条记录。`watch` 持续输出，按 Ctrl+C 退出。输出包含内核心跳耗时、重启次数、后台进程内存、磁盘余量、活跃任务、Telegram 积压和异常原因，不记录消息正文或 Token。检查只访问本机，不调用付费模型。

| `health` 返回状态 | 退出码 | 处理建议 |
| --- | --- | --- |
| `healthy` | 0 | 本地检查通过。需要验证模型时用 `doctor --probe` |
| `degraded` | 1 | 根据 `reasons` 检查磁盘、调度、记忆维护、消息投递、备份和更新状态 |
| `down` | 2 | 实例未运行、正在恢复或内核无响应。检查 `status` 和 `service logs` |

心跳超过 2 秒、数据盘余量低于 256 MiB、任务逾期超过 2 分钟或存在需要人工核对的消息，都会触发降级提示。可从外部终端运行 `health watch` 持续发现停机状态。

## 本机执行任务

v0.9.9 在普通后台实例的本机「智能对话」里增加了「本次执行任务」。选中它，发送一个具体目标，例如“请在工作区创建 demo.js，导出一个求和函数，再检查语法”。每次发送后自动取消选中。建议先在测试工作区使用支持工具调用的模型。

1. 模型可列出计划、读取工作区、选择已就绪的文本处理、搜索和浏览器插件。模型能否按目标分步执行取决于工具调用能力。手工安装并启用插件后，下一轮即可使用。
2. 创建文件、替换一处原文、运行 Node 语法检查、运行预设命令和发起插件联网请求均需逐次批准。请逐项核对目标、目录、原文、新内容或请求参数。JSON 格式检查及本机文本处理无需额外点击。原有手工插件命令仍可直接使用。
3. 新建文件只允许在工作区既有目录内进行。替换时原文须在 UTF-8 文件内精确出现一次。审批后会再次检查文件内容及身份，写后回读并展示 SHA-256。Node 语法检查只将文件送入标准输入。语法通过不能证明程序逻辑正确。
4. 扩展操作每次审批有效 55 秒，其他审批有效 90 秒。到期或拒绝后，本轮不会继续执行其他新增操作。可用「停止执行」取消任务。已经完成的操作不会被撤销。执行状态和回执写入本机任务数据库，重启后未完成的执行标为中断，审批不复用。单轮等待模型和操作共约 5 分钟，最多处理 24 个不重复的执行工具调用。
5. 仅本机普通实例支持此模式。远程 HTTPS、Windows 服务身份、定时任务、聊天渠道和普通对话都不授予执行权限。单独启用了远程工作区访问的主人设备仍可看见共享会话的文字内容。操作结果会作为上下文发送给当前模型，避免处理敏感资料。

```powershell
opencot-agent chat --session demo --execute "请创建 demo.js 并检查语法"
# 在另一个本机终端核对参数，或在本机控制台打开 demo 会话
opencot-agent work status --session demo
opencot-agent work approve 审批编号 --session demo
opencot-agent work deny 审批编号 --session demo
opencot-agent work cancel 任务编号 --session demo
```

### 可选的项目命令

默认没有项目命令。需要时在 Agent 数据目录创建 `work-commands.json`，放在工作区以外。将示例路径替换为实际绝对路径。工作区路径须与实例显示的路径完全一致。每轮开始时重新读取，最多配置 16 个命令。

```json
{
  "workspace": "D:\\Projects\\example",
  "commands": [
    {"name":"node-version","executable":"C:\\Program Files\\nodejs\\node.exe","args":["--version"]}
  ]
}
```

模型只能选名称，不能填入额外参数。审核页显示实际程序和固定参数，批准后再次核对配置。程序从工作区启动，最长等待约 15 秒，返回退出码及最多 8 KiB 输出。不使用 shell 展开，环境变量仅保留少量系统目录和区域设置。命令使用当前用户权限，可能运行项目里的代码、访问其他目录或留下子进程。只批准可信程序及工作区，勿在参数中存放密钥。便携备份不包含这份命令配置。

### 技能、协作与记忆整理

在本机普通实例打开「插件与渠道 → 技能与协作」。升级后，已有的浏览器、微信、飞书插件需要在渠道页分别更新到 1.1.0 才能使用新增接口。

- 安装「周报整理」或「需求评审」前可以查看全部步骤。安装、回退、更新、从备份恢复后均需手动启用。同步 GitHub 目录可发现新技能，运行时只解释 JSON 步骤。可执行适配器继续使用宿主内置的 ID 和权限清单。
- 也可以选中「本次执行任务」，对支持工具调用的模型说“帮我安装周报整理”，或“把这套复核步骤保存成技能，先用这段示例试跑”。安装申请会展示具体包或步骤，保存前用示例调用模型试跑。技能最多 5 步，每步各调用一次模型。试跑成功只表示步骤能够执行，请自行核对答案。
- 点击「拆分任务」，每行填一个“角色 | 目标”。2 至 4 个无工具的临时会话独立分析，额外调用一次模型汇总。执行模式中可让主会话分派任务并汇总。支持查看最近 24 份角色记录。输入、结果与会话会保存在本机数据库，模型调用可能收费。
- 「整理本机对话」默认关闭。开启后，普通本机对话的节选暂存最多 60 轮，过滤部分疑似凭据。至少 4 轮时，空闲期间每小时最多取 8 轮交由默认模型提取候选。也可立即整理。过滤可能遗漏敏感信息。审核时可检查引用的主人原文，批准同主题纠正后旧记忆标为已更新。关闭时清空待处理节选，保留已有记忆和会话记录。

```powershell
opencot-agent studio list
opencot-agent studio install weekly-report
opencot-agent studio enable weekly-report
opencot-agent studio run weekly-report "周一完成发布，周三复盘"
'{"tasks":[{"role":"产品","goal":"评估新增导出需求"},{"role":"测试","goal":"列出导出功能验收项"}]}' | opencot-agent studio team
```

### 自主目标与模型调度（开发版）

在本机普通实例打开「插件与渠道 → 技能与协作 → 新建目标」，填写目标和材料。例如“根据下面的进度记录，为客户写一份 300 字以内的简报，注明风险和下一步”。也可以在本机智能对话里直接输入以下指令，无需勾选执行模式。

```text
/goal 写一份周报。本周完成导入功能，旧版数据迁移尚未验证，下周安排联调。
/goal list
/goal show 运行编号
```

- **规划模型**生成 1 至 3 个文本步骤和 1 至 5 条验收标准。系统按顺序传递已有结果，最后一步生成完整成品。另开无工具会话逐条复核，未通过时最多修订一次并再次检查。仍不符合时会显示「需人工复核」。模型判断可能出错，重要结果请人工确认。可在详情下载纯文本。
- **默认只处理你提交的文本和确认的文件片段。** 引用记忆、选择工具均按目标单独开启。模型无法自行浏览工作区、读取整个会话或登录态，也不能自动写文件、执行命令或向渠道发消息。需要连续操作多个工具时，可用本机「本次执行任务」并逐次核对。原始目标、计划、成品、调用记录和复核意见保存在本机，随任务数据备份。
- 在本机对话中使用 `/goal` 或「自主完成：目标」会沿用当前会话模型。Web 表单可按次选择常规步骤模型，以及用于规划、复杂步骤、复核和修订的模型。规划模型标注步骤难度。命令行未指定时使用默认模型。这些选择不会修改其他会话的设置。
- **备用模型默认关闭。** 系统只使用本次选择的模型。选用备用时，主选项不可用、调用失败或结构化响应无法解析，可在本步骤尝试一次备用。所选模型及备用可能收到全部材料。首次上限 3 至 10 次，默认 7 次。调用前记录一次尝试，包括失败、备用和可能已计费的中断。次数按 Agent 发起的模型运行统计，无法限制底层网络重试、Token 或金额。中断后手动继续，只重试未保存的部分。每次可额外准许 0 至 5 次，单个目标合计最多 15 次。
- 复核通过后，点击**「提炼为技能」**，核对规划阶段提取的通用步骤和复核经验，去掉具体项目和个人信息，另填一个测试样例。试跑使用默认模型，每一步单独计费。通过后保存为停用技能。手动启用后可在下次新建目标时选作规划参考，系统只向规划模型提供技能步骤。技能版本或内容发生变化会暂停后续执行。草稿由模型生成，敏感信息过滤可能遗漏，请务必检查。

命令行可用 `studio models` 查看可用配置名，再按需填写 `main`、`expert`、`fallback`。若需参考技能，填写已启用的 `reference` 技能 ID。可省略这些选项。

```powershell
opencot-agent studio models
opencot-agent studio goal "把以下进度整理成日报。上午完成联调，下午完成评审。"
'{"input":"比较两种交付计划，A 周一联调，B 周三联调。两种都需周五验收。","limit":6}' | opencot-agent studio goal
opencot-agent studio show 运行编号
opencot-agent studio resume 运行编号 2
opencot-agent studio draft 运行编号
```

### 使用工作区资料并保存成果（开发版）

本机普通实例中，打开「插件与渠道 → 技能与协作 → 新建目标 → 添加工作区文件」。浏览目录或填写相对路径，按需指定起止行（从 1 开始，含首尾，留空表示全文）。点击「加入材料」，再点「预览并核对材料」。核对目标、所选模型和原文后，点击「确认材料并提交」。

- 可选 1 至 4 份 UTF-8 文本片段，支持 `.md`、`.txt`、`.csv`、`.json`。每个源文件最大 512 KiB，片段合计最多 12000 字。系统会拦截链接、部分敏感路径和疑似凭据，仍需自行检查隐私信息。
- 预览凭据一次有效，5 分钟后过期。提交时会比对源文件全文的 SHA-256，文件有变动需重新预览。提交后，任务及其备份会保留相对路径、选中原文和文件摘要。中断后继续使用提交时的片段。
- 规划、执行、复核和修订时，所选模型可能收到文件名、行号和选中原文。系统不会在材料中附带父目录路径。复核通过后，可在详情点击「保存到工作区」，手动确认后在已有目录中新建 `.md` 或 `.txt` 文件。写入后会回读校验，同名文件不会被覆盖。也可直接下载文本。

命令行示例（将下方占位符替换为预览返回的 `ticket` 和提交返回的运行编号）：

```powershell
opencot-agent studio files notes
'{"input":"起草周报，列出风险","files":[{"path":"notes/week.md","first":2,"last":8}]}' | opencot-agent studio preview
opencot-agent studio submit 预览凭据
opencot-agent studio show 运行编号
opencot-agent studio write 运行编号 notes/report.md --confirm
```

### 待办、长期记忆和按需使用工具（开发版）

以下入口限本机普通实例。打开本机 Web 控制台，点击右上角铃铛即可进入「插件与渠道 → 技能与协作」。没有提醒时铃铛自动隐藏。

**记录和处理待办**

- 在本机对话输入 `记个待办：整理这周的项目进度` 或 `/todo 整理这周的项目进度`，可以直接记录，输入 `/todo list` 查看当前提醒里的待办。这些指令不调用模型。开启「整理本机对话」后，从主人原话中提取的候选待办也会出现在这里。
- 点击「转为目标」可编辑后提交，提交后只显示任务提醒，取消目标时原待办重新出现。标记已处理只收起该次提醒，保留记忆和任务原文。
- 本机控制台每次同步时检查审批、工具回执、未完成的复核、中断、最近一次失败的本机定时任务、待办和完成的后台任务，按优先级最多显示 40 条。可延后 1 小时提醒，状态变化或再次失败时重新提示。关闭页面后，下次打开仍可查看。提醒默认仅在本机显示。对单个目标可以另行开启主人私聊提醒。

**按目标引用已有经验**

在「新建目标」勾选「引用相关的已审核记忆」。系统在本机根据目标关键词和偏好，从该工作区最近 250 条已审核的本机记忆中推荐最多 4 条。待办、其他渠道的记忆和未审核候选不会自动加入。提交前可以查看入选内容，不合适时可返回修改或取消勾选。所选模型可能在各步骤收到这些原文。

目标复核通过且有复核经验时，可点击「保存复核经验」，编辑并去除敏感信息后存为候选。到「记忆审核」确认后，才可在新目标中推荐。原记忆被删除、更新或撤回时，提交或后续调用会停止。已发出的请求无法撤回，历史任务和备份也可能仍保留此前确认的片段。

**持续推进与动态分工**

在「新建目标」中按需选择下面的选项，提交前核对预览。两项均默认关闭，普通 `/goal` 不开启它们。

- 「持续推进」允许实例重启后继续已排队、或之前每次模型调用均已完成且结果已保存的目标。这可能消耗剩余的调用次数。已中断、结果未确认或从备份恢复的目标不会自动重试。等待批准的操作仍需单独确认。
- 「动态分工」允许规划模型根据任务复杂度安排 2 至 3 个角色，也可以省略分工。每个角色在独立的无工具会话中工作，可见本次目标、确认过的材料、记忆和回执，看不到其他角色的发言。常规与复杂任务分别使用本次指定的模型。角色完成后再汇总分歧并复核，详情中可展开各自的完整回答。汇总和复核阶段每个角色取前 3000 字。
- 规划、继续判断、角色分析、撰写、复核、修订和备用尝试共用目标的调用上限。开启分工至少需要 5 次预算，建议预留 7 至 10 次。某个角色失败时，其他已保存的回答可以复用。继续时只补跑缺失步骤，避免整组重做。

**按需选择工具**

勾选「让模型按需选择工具」后，提交前先核对候选工具和模型。默认最多使用 1 次。与「持续推进」一起开启时，最多使用 3 次。每次收到已确认的回执后，模型可根据证据决定是否还需其他操作。系统为既定分工、执行步骤和首次复核预留次数，余额不足时直接进入执行阶段。同一工具和参数组合不会重复执行。

| 工具 | 使用范围 | 需要确认的内容 |
|---|---|---|
| 片段统计和 JSON 校验 | 对本次已确认的文本统计行数、字符和字节，对 JSON 片段检查语法 | 随材料确认，在本机自动完成 |
| 浏览器和搜索 | 已启用且运行中的官方插件，读取公开 HTTPS 页面或搜索关键词 | 核对网址或关键词后批准，收到结果再决定是否分享 |
| 预设命令 | 仅限本机 `work-commands.json` 中已配置的名称 | 核对可执行文件、参数和工作区，执行后再决定是否分享 |

预设命令以本机账户运行，可能修改数据。批准前请核对所有参数。工具回执保存在本机并随任务备份，只有在「确认回执并继续」后才会交给所选模型。拒绝会取消后续步骤，已执行的操作无法撤销。等待审批时其他目标可继续，重复确认不会再次执行。若运行工具期间发生中断，请人工检查结果。恢复备份会作废原来等待确认的操作和回执。

**推送到主人私聊**

展开「主人私聊提醒」，按需选择已绑定的 Telegram 或已启用、完成过主人私聊的渠道插件。每个目标可选 1 至 6 个渠道。只发送目标短编号和状态，涵盖审批、回执待确认、结果不明、中断、需人工复核和完成。推送不带标题、材料、模型回复或审批凭据。请回到本机控制台查看详情和处理审批。

- 静默时段采用提交时的本机时区，例如 `22:00-08:00`。静默结束后只发送仍有效的最新状态，超过 24 小时的状态不会补发。提醒在本机标记已处理后，不再推送这次状态。
- 每个渠道独立排队。发送前会再次检查目标状态和私聊绑定。重新绑定、切换私聊或恢复备份后，原推送授权无法用于新的接收方。点击「停止本目标推送」可以取消尚未发送的通知，已开始发送的消息可能仍会送达。
- 命令行可用 `studio models` 查看 `destinations` 返回的可选渠道编号。预览时按需填写 `channels` 和 `quiet`，例如 `"channels":["telegram"],"quiet":"22:00-08:00"`。未填写 `channels` 时只在本机提醒。使用 `studio show 运行编号` 查看各渠道投递状态，`studio mute 运行编号` 停止该目标后续推送。

命令行也可用 `studio inbox` 查看提醒，`studio snooze ID SOURCE REVISION` 延后，`studio dismiss ID SOURCE REVISION` 标记已处理。以下示例的编号和凭据请替换成每步实际返回的值。命令行中的 `--confirm` 表示已核对并同意本次操作。

```powershell
'{"input":"根据项目进度整理周报","files":[{"path":"notes/week.md"}],"recall":true,"tools":true,"continuous":true,"teamwork":true,"limit":9}' | opencot-agent studio preview
opencot-agent studio submit 预览凭据
opencot-agent studio show 运行编号
# 仅在状态为 approval 且已核对 tool.review 后使用 tool.ticket
opencot-agent studio approve 运行编号 工具凭据 --confirm
opencot-agent studio show 运行编号
# 仅在状态为 receipt 且已核对 tool.receipt 后使用新返回的 tool.ticket
opencot-agent studio share 运行编号 回执凭据 --confirm
```

### 长期跟进、故障诊断与技能对照（开发版）

在本机普通实例的「插件与渠道 → 技能与协作」中，打开已通过模型复核的自主目标，点击「设置长期跟进」。先核对首轮材料和模型，再填写每轮要做的事，例如“每轮补充一个验收场景，保留已有清单”。可填写提前停止条件，例如“已覆盖三种登录方式”。

- 每隔 1 至 168 小时跟进一次，最多 12 轮。每轮含规划和复核，模型调用上限为 3 至 7 次，默认 5 次，不能追加。每个配置最多同时保留 12 个开启或暂停的计划。确认前可查看总调用上限，自动调用可能产生费用。
- 首轮从开启时计时，后续从上一轮完成时计时。同一计划不会并发执行，错过多轮只安排一次。暂停或结束只影响后续轮次，已排队的任务需单独取消。恢复跟进后重新计时，结束后不能恢复。恢复备份会暂停开启中的计划。
- 每轮沿用原目标选定的主模型和专家模型，无备用模型。传给模型的材料限于跟进指令、上轮成果和可选的停止条件。成果本身可能含有私人内容，请先检查。跟进不会重新读取原始输入、工作区文件或记忆，也不会调用工具或发送渠道通知。
- 达到轮数、成果未变、取消本轮或修订后仍未通过复核时，计划停止。若模型判断已满足提前停止条件，须给出成品中的原文片段。可在详情中核对依据，判断仍需人工复核。若本轮中断，后续轮次会等待处理。打开「查看最新成果」查看诊断和剩余预算，决定继续本轮或结束计划。

**在本机聊天中管理**

在普通聊天中单独发送下列短句。查询、诊断和识别管理指令在本地完成。编号可填唯一的前 8 位或完整编号。修改状态需要在两分钟内于同一会话回复界面给出的 `确认操作 XXXXXXXX`，一次有效。继续任务或恢复跟进后可能产生模型费用。

| 用途 | 示例 |
|---|---|
| 查看列表 | `我有哪些目标？`、`我有哪些任务？`、`查看跟进计划`、`查看待办` |
| 查看进展和失败原因 | `查看目标 1234abcd`、`诊断目标 1234abcd`、`诊断任务 1234abcd` |
| 管理本轮，使用运行编号 | `继续目标 1234abcd`、`取消目标 1234abcd` |
| 管理计划，使用原目标编号 | `暂停跟进 1234abcd`、`恢复跟进 1234abcd`、`结束跟进 1234abcd` |

**用复核经验改进本地技能**

当已通过复核的目标引用了仍然启用、内容未变的本地技能，并有可用的复核经验时，点击「改进原技能」。可修改将追加到最后一步的经验，再提供一份与原材料、原样例不同的新样例，最多 500 字。原版与候选版共用前置步骤的输出，最后一步分别运行一次。完整试跑使用默认模型，调用次数为原技能步骤数加一。对照结果可供人工判断，试跑不会修改技能。确认「采用候选版」后补丁版本号加一，新版本默认停用，可手动启用或回退到原版。

**命令行**

请用完整编号替换示例中的占位文字。执行 `hold`、`unhold` 或 `end` 前，从 `tracks` 读取最新的 `root` 和 `revision`。采用前先查看两版输出和最后一步的差异，再使用该次结果中的 `comparison.ticket`。

```powershell
'{"direction":"每轮补充一个验收场景，保留原清单","hours":24,"rounds":3,"limit":5,"until":"已覆盖三种登录方式"}' | opencot-agent studio follow 运行编号 --confirm
opencot-agent studio tracks
opencot-agent studio hold 原目标编号 当前修订号 --confirm
opencot-agent studio diagnose 运行编号
opencot-agent studio improve 运行编号
'{"lesson":"逐项核对交付日期","input":"新样例材料"}' | opencot-agent studio compare 运行编号 --confirm
opencot-agent studio show 对照试跑编号
opencot-agent studio adopt 对照试跑编号 一次性凭据 --confirm
```

### 技能与协作的后台任务（开发版）

本机普通实例中，打开「插件与渠道 → 技能与协作」，提交技能运行、试跑或角色分工后即可离开页面。后台依次处理任务，最多排队 16 项。每个协作任务内的 2 至 4 个角色可同时工作，全部有结果后再调用一次默认模型汇总。后台任务和执行模式相互独立，后台角色不能调用工作区工具。

- 页面显示最近 40 项后台任务及进度。可在「查看进度」中核对输入和分步结果。「取消任务」会停止后续步骤并尝试中止正在进行的请求，已发出的请求仍可能产生费用。取消后保留已有结果，不可继续。
- 模型失败、实例重启或恢复备份时，正在运行的任务通常标为已中断。已开启「持续推进」的自主目标按上文规则处理。点击「继续未完成部分」仅补跑缺少结果的步骤，包括单独重试汇总。中断前已发出但尚未保存结果的请求可能再次计费。技能必须保持同一版本和内容且处于启用状态。试跑成功的技能仍需手动启用。
- 任务输入、步骤和输出保存在本机任务数据库，随数据备份一起保存。避免输入机密。查看列表只展示后台任务摘要，详情需要单独打开。命令行原有 `studio run`、`studio team` 和 `studio save` 保持同步执行。

```powershell
# 周报整理技能须先安装并启用
opencot-agent studio enqueue run weekly-report "完成导入优化，计划下周发布"
'{"tasks":[{"role":"产品","goal":"列出导出流程"},{"role":"测试","goal":"列出导出边界条件"}]}' | opencot-agent studio enqueue team
opencot-agent studio list
opencot-agent studio show 运行编号
opencot-agent studio resume 运行编号
opencot-agent studio cancel 运行编号
```

### 本机扩展操作

本机执行模式会显示完整的扩展参数。逐条核对来源、目标、文件、数据去向和平台权限，避免将密钥发给网站或模型。对外操作可能已生效，即使返回超时也应先核实再重试。

| 操作 | 可用范围 |
| --- | --- |
| 浏览器交互 | 新建临时 Chrome 或 Edge 配置，支持同源公开 HTTPS 页面、脚本、等待、点击、填写普通字段、读取和截图。默认 GET，POST 需明确列在申请中。可按指定同源地址上传单个文件或下载到本机。跨站资源、密码框、已有登录态和任意脚本注入不开放。复杂站点可能无法使用。 |
| 飞书办公预览 | 需对应企业应用权限和资源授权。读取文档正文、创建文档、追加段落，列出多维表格前 20 条或新增记录，创建日程。可向已绑定的主人私聊发送卡片、图片或文件。 |
| 媒体识别预览 | 指定飞书队列中的主人私聊附件编号，可申请识别图片文字或语音。语音需启用浏览器插件，在本机解码到 16 kHz 单声道 PCM，最长 60 秒。识别请求发往飞书，识别结果返回会话模型。 |
| 主动发送 | 仅发往启用的渠道插件最近的主人私聊。文本加入持久化队列，队列中的已送达状态才表示收到平台回执。文件和卡片单独提交。 |
| 转交审批 | 在本机待审批面板选择主人私聊，或运行 `opencot-agent work forward 审批编号 feishu --session demo`。操作参数会发到该平台。过长的请求只能本机核对。只能用同一绑定和会话回复指定的一次性指令，不能批量授权。 |

上传和外发文件须位于工作区内，最大 5 MiB。审批前后核对 SHA-256。浏览器单次响应最多 3,000,000 字节，截图和下载存放在数据目录的 `attachments`，下载按 .bin 保存。已绑定的微信仍可使用手动配置。扫码仅支持微信本人绑定流程，受平台可用性和验证码要求限制。请勿分享二维码、验证码或绑定凭据。

## 插件与渠道

本机 Web 控制台提供「插件与渠道」页面。启动智能体后，可以询问“你有哪些插件？”或输入 `/plugins`。本机主人可在控制台安装、配置、启停、检查进程、复核队列、同步目录、升级、回退和卸载。远程 HTTPS 设备不提供这些管理接口。Telegram 继续使用原绑定和审批流程。

### 本机演练

在本机 PowerShell 中执行以下命令。回环使用实际内核，发送普通对话会调用已选模型。查询插件清单本身不调用模型。

```powershell
opencot-agent plugin list
opencot-agent plugin install loopback
'{"owner":"demo-user"}' | opencot-agent plugin configure loopback
opencot-agent plugin enable loopback
opencot-agent plugin probe loopback
opencot-agent plugin inject loopback "你有哪些插件？"
opencot-agent plugin queue loopback
```

### 消息平台

| 渠道 ID | 前置条件 | 私聊主人标识 |
| --- | --- | --- |
| feishu | 飞书自建应用，启用机器人、消息收发权限与长连接，订阅 im.message.receive_v1。配置 appId 和 appSecret | 本应用的 Open ID |
| wechat | 本人微信扫码后核对用户 ID 再绑定，也可手动配置已有 iLink Bot Token | iLink User ID |
| wecom | 企业微信智能机器人长连接，配置 botId 和 secret | 企业用户 ID |
| dingtalk | 钉钉企业应用机器人 Stream 模式，配置 clientId 和 clientSecret | Staff ID，缺失时使用 senderId |

这四个适配器为预览功能，发布前使用了模拟平台事件，没有使用真实账号进行端到端验证。用独立测试机器人逐一检查。请勿同时在桌面独立模式、其他机器人服务和本服务启用同一个 Bot。凭据填入本机配置表单，或使用标准输入传入 JSON，勿写入命令参数或工单。

- 各渠道只允许绑定本人的消息。飞书、企微和钉钉可指定群 ID 白名单，默认关闭群聊。话题 ID 可用时独立路由。群内其他人无法代表主人操作。私聊共享偏好不会发到群里。新渠道不能直接发起本机执行。可以接收本机逐次转交的审批，Telegram 原有审批流程保持独立。
- 主人消息、模型回复与回执写入本机 `channels.sqlite`。相同实例、绑定、会话、话题和消息号去重。停用后保留队列，重新配置会更换绑定并隔离先前的任务、队列和会话。未确认的投递需先核对聊天记录，再选择重发。插件的“检测”检查本机进程就绪状态，实际通达性以私聊测试为准。
- 支持文件或图片提示。飞书可在收发队列中手动保存单个文件或图片，最大 8 MiB，保存到数据目录的 `attachments` 下，使用随机 .bin 文件名。不会自动执行文件或将附件正文交给模型。其他新渠道目前仅显示附件提示。
- 完成一次主人私聊后可以选择其作为定时推送目标，例如 `opencot-agent task add --message "检查日报" --every 24h --notify always --channel feishu`。仅投递到当前绑定最近的主人私聊。微信和钉钉受平台回复凭据有效期限制。未指定渠道的主动通知仍沿用 Telegram。
- 目录来自 [opencots/opencot-plugins](https://github.com/opencots/opencot-plugins)，内置可离线安装的版本。用 `plugin refresh` 同步官方目录后再用 `plugin update feishu` 安装受支持的新版本。宿主检查 ID、协议、权限和 SHA-256。校验值随同一官方仓库发布。已启用插件更新后启动失败会回退。可用 `plugin rollback feishu` 手动回退。停用和卸载保留配置、历史和包缓存。
- 渠道密钥与敏感回复路由在本机加密。Windows 使用运行账户的 DPAPI 保护数据密钥，其他系统依赖私有权限文件。渠道数据库、密钥、附件和外部插件缓存不纳入便携备份。跨机器或切换 Windows 运行账户前需单独规划迁移。请保护数据目录，聊天正文以明文保存在本地。独立进程并非操作系统沙箱，只启用可信的官方代码。

### 工具插件

分别安装并启用 search、browser、tools 后，可以在本机对话中使用 `/search 关键词`、`/browser https://example.org main`、`/tools count 一段文字`，也可从插件面板或 `plugin tool ID 文本` 调用。搜索将关键词提交给 Wikipedia 和 GitHub。浏览器阅读请求公开 HTTPS 页面，使用独立无头 Chromium 提取静态 DOM、标题和链接，可传 CSS 选择器。需要本机安装 Chrome 或 Edge，不访问现有浏览器登录态，此阅读命令不执行站点脚本。交互式浏览请使用本机执行模式。文本工具支持 count、json 和 sha256。

### 分步计划、记忆审核和会话

在「插件与渠道」中进入对应标签页，或用以下命令。

```powershell
opencot-agent plan add "列出工作区中的文档" "根据上一步给出阅读顺序"
opencot-agent plan list
opencot-agent fact list
opencot-agent thread status --session main
opencot-agent thread policy 60000 80 --session main
```

- 分步计划最多 30 步。每步调用模型，把完成结果保存为检查点，向下一步提供最近的输出片段。进程重启后继续检查已有运行，结果不明或已中断时等待本机确认。`plan show ID` 查看结果，`plan resume ID` 重试未完成步骤，`plan cancel ID` 取消。重试可能再次产生模型费用。
- 从主人明确表达的偏好中按规则提取候选，自动排除部分敏感表达。待审核条目不会注入对话。`fact private ID` 仅用于当前来源，`fact shared ID` 允许在同一工作区本机和主人私聊间共享，`fact forget ID` 删除偏好。群聊不提取、不注入。不要把密钥当作偏好。删除偏好不会抹去既有会话。
- 本地命名会话支持 `/compact` 压缩和 `/rotate` 轮换。对应命令为 `thread compact` 和 `thread rotate`。策略按新累计的对话字符数和轮数独立设置，分别设 0 关闭，默认均关闭。两者同时满足时先轮换。原会话保留在内核，当前名称继续指向继任会话。摘要可能调用模型。会话级模型选择保持不变。
- 分步计划、偏好与会话指向纳入任务数据库备份，恢复后未完成计划等待确认，共享偏好重新审核。

## Telegram 私聊与主人绑定

一个数据目录只能绑定一位主人和一个 Telegram Bot。首次设置需要你控制的专用机器人、Bot Token，以及你本人经过核实的 Telegram 数字用户 ID。请使用独立的机器人，关闭已有 webhook 或其他轮询客户端。本程序不会替你修改它们。参考 [Telegram Bot API](https://core.telegram.org/bots/api#getupdates)。

**仅在可信本机绑定。** 在 PowerShell 7 中执行下面的命令，把示例数字换成自己的用户 ID。`Read-Host` 隐藏输入的 Bot Token。绑定时自动取 Token 冒号前的机器人 ID，也可显式传 `--bot 数字ID`。服务会通过 `getMe` 核对机器人身份。使用远程模型时，启动前还要按上节准备模型密钥。

```powershell
opencot-agent stop
$env:OPENCOT_AGENT_TELEGRAM_TOKEN = Read-Host "Telegram Bot Token" -MaskInput
opencot-agent telegram bind --owner 123456789 --approval-ttl 300
try { opencot-agent start } finally { Remove-Item Env:OPENCOT_AGENT_TELEGRAM_TOKEN }
opencot-agent telegram queue
```

每次启动已绑定的服务都要提供 `OPENCOT_AGENT_TELEGRAM_TOKEN`，无需重新绑定。它不写入配置文件或队列，也不传给 Rust 子进程。`status`、`doctor` 和 `telegram queue` 显示渠道状态。`verified` 表示已核对机器人 ID，`lastPoll` 为最近成功轮询时间（Unix 毫秒），`errors` 显示当前错误。首次长轮询最多需要约 25 秒才返回，内核就绪与渠道已连接分别显示。

在 Telegram 里给机器人发送私聊文本即可。内核只接受绑定后该主人本人发出的私聊，忽略陌生人、机器人、群组、转发和编辑更新。自称主人、昵称和提示词都不能修改绑定。客户端只接入普通文本私聊。Telegram 私聊与本地 `chat` 使用各自的会话，共享所选工作区和模型服务。

### 远程审批

尝试发送“请在工作区新建 hello.txt，写入 hello”。模型可以读取和搜索工作区。当它请求 `create_file` 时，内核暂停操作，机器人发回完整 JSON 参数、UTC 截止时间与本次审批命令。请核对文件路径和内容后发送其中一条，编号须使用机器人给出的实际值。

| 私聊指令 | 作用 |
| --- | --- |
| `/pending` | 重新查看当前审批 |
| `/approve 具体编号` | 只允许当前操作执行一次 |
| `/deny 具体编号` | 拒绝并结束该轮任务 |

审批有效期默认 300 秒，绑定时可设 5 至 300 秒。超时、编号不符或跨会话的指令不能授权操作。过长而无法完整展示的请求会被取消。只允许工作区内的新文件，使用相对路径，不能覆盖旧文件或写入隐藏目录。未开放远程命令执行、删除或任意编辑。普通本地聊天仍然只读。

### 队列、断线和换绑

`telegram.sqlite` 在本地保存私聊文本、任务进度、审批记录、回复和投递回执。请保护数据目录及其备份。消息会通过 Telegram 和你配置的模型服务处理，请避免发送敏感信息。

- 入站消息与轮询游标在同一笔事务里保存。相同绑定内按平台消息去重，普通对话依次执行，审批指令可在等待时处理。错过平台保留期的消息无法靠本地队列恢复。
- 每轮按自己的运行 ID 提取最终回答。已完成的回复断线后单独补发，长消息分段投递。未开始的任务重启后继续排队，已经中断的运行会报告中断，需重新发起。未完成的审批不会自动批准。
- `opencot-agent telegram queue` 中 `incoming` 是未完成收件数，`waiting` 是待审批数，`outgoing` 是正在投递或等待重试的分段数。无法建立连接和限流会自动退避。平台拒绝投递时标记 `failed`，回执丢失时标记 `uncertain`。先核对聊天记录，在本机运行 `opencot-agent telegram retry 12`，把 `12` 换成 `review` 中的投递 ID。手动重发可能产生重复消息，不会重新调用模型。
- 解绑时先执行 `opencot-agent stop`，再执行 `opencot-agent telegram unbind`。换绑会启用全新的渠道会话和队列，旧记录保留在本地，旧回复和审批不会转交给新绑定。更换使用者请另选空的 `--home` 和工作区。

## 定时任务与主动推送

启动服务后即可创建任务。以下示例使用 PowerShell，带 `--notify` 的示例需要先绑定 Telegram。只想在本地查看结果时，去掉 `--notify` 及其值。

```powershell
# 每天北京时间 09:00 检查项目，结果变化时通知当前主人
opencot-agent task add --name 每日检查 --cron "0 9 * * *" --tz Asia/Shanghai --notify changes --missed once "检查工作区的测试报告，按文件名列出失败项。没有失败就只回复全部通过。"

# 每 15 分钟检查一次文件，只有文件发生变化才调用模型
opencot-agent task add --watch reports/status.txt --every 15m --notify changes --quiet 22:00-07:00 --limit 5 "读取 reports/status.txt，列出当前失败的测试。"

# 固定提醒，无需调用模型。把日期替换成未来时间
opencot-agent task add --at 2030-01-02T09:00:00+08:00 --message "确认上线清单" --notify always

# 立即提交一次后台任务，保存编号并查看进度
$job = opencot-agent task add --json "列出项目入口文件" | ConvertFrom-Json
opencot-agent task show $job.id
opencot-agent task history $job.id
```

| 选项 | 行为 |
| --- | --- |
| `--cron "0 9 * * *" --tz Asia/Shanghai` | 依次为分钟、小时、日期、月份、星期。每栏支持 `*`、数字、`*/N` 和逗号列表。时区默认取创建时系统时区。夏令时跳过不存在的分钟，重复分钟只执行第一次 |
| `--every 30m` | 按固定间隔执行，支持 `s m h d`，范围 5 秒至 366 天。一天按 24 小时计算 |
| `--at ISO时间` | 只执行一次，要求未来时间且包含 `Z` 或时区偏移。三个时间选项只能选一个，全部省略表示立即执行一次 |
| `--missed once` 或 `skip` | 默认把离线期间错过的多轮合为一次。`skip` 记录跳过并前进到下一轮。迟到不足一分钟仍正常执行，短间隔以一个间隔为界 |
| `--watch 相对文件路径` | 检查工作区内不超过 8 MiB 的普通文件，首次建立基线，后续按内容指纹去重。未变化时不调用模型。省略提示词时仅报告文件状态、大小和摘要 |
| `--message 文本` | 固定提醒，不调用模型，不能同时提供提示词或 `--watch` |
| `--notify off / always / changes` | CLI 默认为 `off`。`always` 推送每次有效结果，`changes` 只推送首次结果和之后变化的结果。按状态及去除首尾空白后的完整回答比较，模型改写措辞也可能触发通知 |
| `--quiet 22:00-07:00 --limit 5` | 依据任务时区延迟通知。每天每任务默认最多入队 20 条通知，可设 1–1000。静默或达到额度时，尚未入队的通知只保留最新一条。普通聊天和审批不受此限制 |

### 跟踪任务

`opencot-agent task list` 列出任务，复制返回的 `id`，在以下命令中替换 `ID`。

| 命令 | 作用 |
| --- | --- |
| `opencot-agent task show ID` | 查看计划、工作区、下次本地时间、最近一次执行结果和投递状态 |
| `opencot-agent task history ID` | 查看最近 30 次触发。`dispatch` 是投递跟踪编号，`runId` 对应模型运行，时间戳为 Unix 毫秒 |
| `opencot-agent task run ID` | 立即追加一次执行，不改变原定的下次触发时间 |
| `opencot-agent task pause ID` / `resume ID` | 暂停周期任务并暂缓通知，恢复后从当前时间重新排期 |
| `opencot-agent task cancel ID` | 停止后续触发，请求取消进行中的运行，撤销尚未发送的通知。保留历史，已投递内容无法撤回 |

服务独立于聊天客户端运行。计划、执行记录和通知进度保存在数据目录的 `tasks.sqlite`。调度器会等待模型配置恢复，按任务编号和计划时间去重。同一任务不会并发，最多同时运行三个后台任务。每次模型任务使用独立会话，工具只允许读取和搜索工作区。需要审批、额外输入或运行超过五分钟时结束该轮。重启后，已中断的运行会标明中断，未开始的排队任务继续处理。

推送只会发到建任务时绑定的私聊。换绑、工作区或模型配置发生变化时，不匹配的任务会显示 `blocked`，请核对后在新配置下重建。`last.state` 表示执行结果，`last.delivery` 单独表示通知进度。`unchanged` 表示没有变化，`pending` 表示等待通知窗口，`sent` 表示平台已确认。`uncertain` 或 `failed` 可用 `telegram queue` 核对。补发只使用已保存的结果。

### 从手机管理

在绑定的 Telegram 私聊直接发送下列指令。私聊只能管理本次绑定中由私聊创建的任务，不能查看本地私有任务。

```text
/daily 09:00 Asia/Shanghai 检查测试报告，按固定格式列出失败项
/remind 2030-01-02T09:00:00+08:00 确认上线清单
/track 查看 README 并总结本周要核对的事项
/tasks
/task 任务编号
```

`/daily` 在结果变化时通知。`/track` 立即启动一次后台任务。`/remind` 创建固定提醒。`/pause`、`/resume`、`/run`、`/cancel` 后接任务编号即可操作。`/help` 显示用法。

## 长期记忆

显式保存值得跨会话使用的事实。普通聊天不会自动写成长期记忆。每次聊天和模型任务会检索相关笔记，最多将 5 条、合计 4000 个字符的参考内容送给所配置的模型。记忆不能授予权限。本地工作区与 Telegram 绑定使用不同的记忆空间，换绑后旧私聊记忆不会转交。

```powershell
opencot-agent memory add "周报以星期一为一周的开始"
opencot-agent memory search "周报"
opencot-agent memory list
opencot-agent memory schedule 03:00 --tz Asia/Shanghai
opencot-agent memory preview
opencot-agent memory maintain
opencot-agent memory history
```

- 在私聊中用 `/remember 内容` 保存、`/recall 关键词` 查询。在本机给 `memory` 命令加 `--telegram` 可以管理当前绑定的私聊记忆。
- 每个记忆空间默认按首次创建时的系统时区每天 03:00 维护。离线错过时补做一次。`preview` 预览，`maintain` 立即维护，`history` 查看本地时间、最近报告和错误。
- 维护由 Rust 内核执行，不调用聊天模型。归档规范化后完全重复的条目，以及符合内核 30 天过期条件的非手动条目。手动笔记不会单纯因时间久而过期。近似内容不自动合并，归档不自动清空。
- `memory archives` 查看归档，`memory restore 归档编号` 恢复。`memory forget 记忆编号` 将指定条目移出有效记忆，已保存的聊天记录和任务结果仍保留。请勿存入密钥，注意保护数据目录及备份。

## 日常使用

| 命令 | 用途 |
| --- | --- |
| `opencot-agent web --port 8787` | 在指定的本机端口开启控制台并输出一次性链接 |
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

### 运行范围

- CLI 和 Web 控制台通过 Windows 命名管道或 Unix 套接字连接后台进程。后台通过标准输入输出调用内核。Web 页面由单独运行的 `web` 命令提供。
- 普通对话只提供只读文件工具。需要改动文件时请在本机普通实例启用「本次执行任务」。Telegram 私聊额外允许经主人逐次审批的新建文件。需要交互补充输入的轮次会取消。请在受信任的本机账户下运行，工具过滤不能替代操作系统隔离。
- Windows x64 支持系统服务和普通后台模式。其他系统使用普通后台模式。附加渠道见上文「插件与渠道」。
- 预编译包和端到端测试覆盖 Windows x64。其他平台需自行构建，尚未验证。部分 Node.js 版本会对内置 SQLite 打印实验性功能提示。

## 从源码构建

需要 Git、Node.js、稳定版 Rust/Cargo 及本机 C/C++ 构建工具。Windows x64 需 MSVC C++ Build Tools、Windows SDK 及 .NET Framework 4.8（使用 Framework64 自带的 `csc.exe` 编译服务宿主）。首次构建需要下载 Cargo 锁定的依赖。JavaScript 部分仅用 Node.js 内置模块。

```sh
git clone https://github.com/opencots/opencot-agent.git
cd opencot-agent
npm run build
npm test
npm pack
npm install -g ./opencot-agent-0.9.12.tgz
```

测试使用临时数据目录、独立内核、本地模拟模型服务和模拟 Telegram Bot API，无需真实密钥。`npm test` 不注册 Windows 服务。HTTPS 测试使用 OpenSSL 在临时目录生成测试证书。缺少 OpenSSL 时对应测试会跳过，也可用 `OPENCOT_TEST_OPENSSL` 指定可执行文件。另可在管理员 PowerShell 中显式运行以下集成测试。它会在独立目录中创建、启动、故意终止并卸载临时测试服务，不会重启计算机或注销账户。

```powershell
$env:OPENCOT_TEST_SCM = '1'
try { node --test test/windows.integration.mjs } finally { Remove-Item Env:OPENCOT_TEST_SCM }
```

可选的浏览器测试需要在环境变量 `OPENCOT_TEST_PLAYWRIGHT` 中指定 `playwright-core` 的绝对路径，`OPENCOT_TEST_CHROME` 指向 Chrome 可执行文件，再运行 `node --test test/web.browser.mjs`。该测试会在临时目录创建实例，通过浏览器验证完整操作流程。另可将 `OPENCOT_TEST_ELECTRON`、`OPENCOT_TEST_DESKTOP`、`OPENCOT_HOST_CORE_BIN` 分别指向 Electron 可执行文件、接入后的桌面主进程入口和桌面内核，然后执行 `node --test test/desktop.electron.mjs`。

卸载 npm 包前，服务模式先运行 `opencot-agent service uninstall`，普通模式先运行 `opencot-agent stop`，然后执行 `npm uninstall -g opencot-agent`。卸载程序会保留数据目录。

### 生成 Windows EXE

在 Windows x64 完成 `npm run build` 后，准备带简体中文语言文件的 Unicode NSIS 3（本版使用 3.04）、系统自带的 tar.exe 和 [Node.js 22.24.0 Windows x64 官方 ZIP](https://nodejs.org/dist/v22.24.0/node-v22.24.0-win-x64.zip)。构建脚本核对 ZIP 的 SHA-256，抽取 node.exe 及许可证并编译托盘程序。NSIS 和 Node.js 的许可文本分别包含在应用目录的 `LICENSE-NSIS.txt` 和 `LICENSE-NODE.txt`。

```powershell
$env:OPENCOT_NSIS = 'C:\Program Files (x86)\NSIS'
$env:OPENCOT_NODE_ZIP = 'C:\Build\node-v22.24.0-win-x64.zip'
npm run build:installer
```

可在没有同名安装和快捷方式的专用测试用户下，用 PowerShell 7 运行以下测试。测试短暂创建真实快捷方式和卸载项，验证覆盖安装和移除后保留测试数据。请指定一个全新目录。

```powershell
.\test\installer.windows.ps1 -Installer .\dist\v0.9.12\OpenCoT-Agent-Setup-0.9.12-x64.exe -NewTestDirectory "$env:TEMP\opencot-setup-test" -AllowTemporaryShortcuts
```

## 许可

桌面连接模块、Web 控制台、命令行、后台管理程序和构建脚本采用 [MIT](LICENSE)。随包的 OpenCoT Rust 内核保留 [LGPL-3.0-or-later](kernel/LICENSE)、[GPL v3 全文](kernel/LICENSE-GPL-3.0)、[原项目署名](kernel/NOTICE)及 [pi 上游署名](kernel/native/opencot-llm-rs/NOTICE)。每次发布都附带对应的源码归档和锁文件。重新构建和替换内核的方法见[内核说明](kernel/README.md)。
