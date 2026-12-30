# 托管应用、版本核验与服务切换

## 打开或升级 COT

在桌面选择已登记工作区的项目会话，再打开本地 `.cot`。预检和实际安装都在目标实例执行。预检只解析文本和现有绑定，不注册专家、调用模型或执行归档里的脚本。

- 首次安装会建立专属会话。再次打开相同版本、相同内容的文件会接续原会话。回收站中的会话须先恢复，永久删除后可用原专家快照重建。
- 同版本内容改变会被拒绝。另一个版本需要在冲突窗口明确选择“保留旧版并另装”。每个项目和应用最多并存 32 版。再次打开较早版本即可回到对应会话。旧会话及其分支始终使用原摘要、专家身份和技能，新版本使用独立身份及初始策略。
- 托管应用仅允许 `agent.hosted` 和 `session.remote`。未签名包会明确标注。第一次使用签名包时，请另行核对发布者公钥指纹。实例在该项目下固定首次安装的签名状态及公钥，换钥、加签或去签都会被阻止。签名证明文本未被更改，无法证明作者真实身份或脚本安全。
- 原协议的桌面收到版本冲突会中止。新版桌面连接不支持版本预检的旧服务会提示升级，仍可读取历史。新版桌面在 `cot-preview` 和 `cot-install` 传 `cotProtocol: 2`，在后者回传 `cotRevision`，另装还须 `coexist: true`。安装前复核项目、版本和摘要。
- 桌面脚本应用使用本机扩展安装方式。每次安装声明设备能力的包都要单独确认。文件摘要按应用和版本固定，即使安装被中断也只允许同一归档重试。旧版脚本没有完整能力列表时会显示未声明。归档确认不提供运行时授权。脚本应用仍使用桌面原有版本替换规则。

可选的 `contributes.opencot.crew` 使用包内专家 ID。角色数、角色名称和负责人必须匹配包内专家。模板本身没有文件路径、密钥、通道、工具许可或执行器配置。项目看板仍需单独选择对应的项目专家并确认。只有专属会话成功创建后，精确匹配实例、owner、工作区、登记标识和指纹的项目才能读取模板。

```json
{
  "name": "复核组",
  "lead": "agent.reviewer",
  "members": ["agent.reviewer", "agent.checker"],
  "budget": 4,
  "minutes": 20,
  "objective": "复核本次变更和已有测试证据"
}
```

## 离线检查与签名

两个仓库以 `opencot` 和 `opencot-agent` 为相邻目录。使用 Node 22.18 或更新版本，桌面仓库需已有开发依赖。以下脚本从 `opencot` 目录启动，仅使用本地文件。

```sh
node scripts/check-cot.mjs review-1.1.0.cot --against review-1.0.0.cot
node scripts/check-cot.mjs review-1.1.0.cot --signer "$PUBLISHER_KEY_SHA256"
node scripts/check-cot.mjs desktop.cot --sha256 "$ARCHIVE_SHA256"
```

输出列出发布者、位置、能力、依赖、签名范围、版本差异和摘要。旧格式没有完整能力清单时 `capabilities` 为 `null`。托管文本检查复用 Agent 编译器。桌面归档检查目录和清单，不运行或审计脚本，不解析私有依赖地址，不安装依赖。

发布者可用 Ed25519 签名。用 `src/cot-runtime.mjs` 导出的 `hostedBytes({publisher,name,version,opencot,files})` 取得待签名内容。这里的 `opencot` 为 `contributes.opencot`，`files` 以归档内相对 `extension/` 的路径为键，值为完整 UTF-8 文本。清单顶层添加 `opencotSignature`，其中 `key` 为公钥 SPKI DER 的标准 Base64，`signature` 为 `crypto.sign(null, hostedBytes(bundle), privateKey)` 的标准 Base64。公钥指纹为 DER 的 SHA-256 十六进制。私钥留在发布环境中，不装入归档。文本签名不覆盖归档内的说明、脚本或其他未传给 Agent 的条目。

独立服务的插件卡显示常驻原因、上次唤醒原因、冷启动毫秒数、未完成请求。仅摘要、工作进程和类型都匹配内置登记且没有订阅的工具可按需唤醒。渠道、交互控制器及未审核工具保持常驻策略。读取诊断不会探测或唤醒进程。

## 兼容性清单与隔离渠道

### 用真实构建复核

在只有开发依赖的独立工作目录里构建。以下命令从桌面仓库运行，使用并列的 `opencot-agent` 源码。每个新输出路径都应为空且尚不存在。Agent 构建脚本复制源码，在新目录中调用 Cargo、Go 和本平台的编译器。它不会安装 Windows 系统服务、运行安装器、修改全局 npm 前缀或读取发布私钥。

```sh
node ../opencot-agent/scripts/release-build.mjs build ../rehearsal-native
pnpm --dir apps/desktop run build
pwsh -NoProfile -File packages/cot-camera-mic/build.ps1 -OutDir ../rehearsal-cot
node scripts/check-cot.mjs ../rehearsal-cot/opencot.camera-mic-0.2.0.cot
node scripts/release-platform.mjs apps/desktop ../rehearsal-native/artifacts packages/cot-camera-mic/dist/opencot.camera-mic-0.2.0.cot ../rehearsal-candidate
node scripts/release-platform.mjs ../rehearsal-candidate
```

桌面编译会写入当前检出的 `apps/desktop/out`。开发服务器还在使用这个目录时，请在独立源码副本中完成构建。已有专用 Agent 构建副本时，可用 `node ../opencot-agent/scripts/release-build.mjs pack BUILT_AGENT NEW_DIR` 只重打包。脚本核对内核、手机辅助程序的 PE、ELF 或 Mach-O 目标架构，重新解开 npm 归档并执行其中的 CLI，复核许可文件和关键模块。平台清单记录两个仓库的提交和是否有未提交修改。

这里的 `desktop-*.tar.gz` 包含 Electron 的主进程、预加载程序、渲染器与清单。它没有 Electron 外壳、平台安装资源和签名。演练产物不能替代正式桌面安装包。正式进入 `release-compat.mjs` 前仍需提供目标平台安装包和完整门禁证据。多个平台须分发同一份已核准的 COT 归档，重新压缩造成的文件摘要差异也会触发同版本拒绝。

用桌面仓库的 `node scripts/release-phase-4-7.mjs --candidate ../rehearsal-candidate --vscode PATH_TO_VSCODE_1.138.0_EXTENSIONS --relink SOURCE_TAR_GZ --attribution NEW_REPORT_HTML` 运行打包检查、SPDX、cargo-deny、cargo-about 和固定版本目录检查。命令运行本地脚本，请仅使用可信的源码、构建目录和工具链。可用 `--snapshot DIR` 指定与构建一致的独立源码根目录。报告目录需提前创建，HTML 输出不能指向正在分发的文件。命令把完整报告写入标准输出，退出码非零即阻断。成功后用下文的 `gate` 提取适合随包核验的字段，不要分发包含本机路径的完整报告。

已缓存 Go 模块时可额外执行 `node ../opencot-agent/scripts/release-build.mjs helpers NEW_DIR`，单线程离线交叉编译 Linux x64、Linux arm64 和 macOS arm64 的手机辅助程序。`inspect-helpers DIR` 可重新核对目标架构和摘要。交叉编译不包含目标系统上的运行实测。原生打包还会执行解包后的手机辅助程序离线自检。Windows 同时编译用户执行器，不启动它或修改登录设置。

Windows x64 上可用受信的旧安装包解出包含 `agent-runtime.json` 的目录，再取对应旧桌面可重链接源码中的 `apps/desktop`。先按原发布渠道已核准的摘要核对两个归档。下列命令会执行提供的程序和客户端源码，不能传入未审查的包。

```sh
node scripts/release-live.mjs OLD_AGENT ../rehearsal-native/agent OLD_DESKTOP_CHECKOUT NEW_REPORT.json
```

脚本复核旧运行时索引中的每个文件，在临时目录建立一个使用本机回环模型的独立配置。它启动实际的服务子进程与 Rust 内核，调用旧版和当前版桌面工作台客户端读取同一条历史，核对拒绝错误实例、停止接收新请求、独占写锁和兼容数据回退。最后一次试启动使用故意缺少原生内核的副本，验证失败后原实例可恢复，而且用户项目文件维持检查点以后的内容。进程启动与关闭信号由测试父进程提供，不会注册或停止任何 SCM 服务。用户注销、登录启动项和已安装系统服务的行为须在允许变更系统状态的专用环境复测。

桌面仓库的 `.github/workflows/release-rehearsal.yml` 接受完整 Agent 提交 ID，在 Windows x64、Linux x64、Linux arm64 和 macOS arm64 原生 runner 上各执行一轮。工作流没有发布写权限，只保留校验元数据。跨版本命令独立运行，必须另行提供受信历史归档。

### 正式发布前的隔离渠道

从桌面仓库执行以下命令。`gate` 仅保留版本、检查名称和结果，不发布门禁报告里的本地路径和日志。输入是仓库原有 `scripts/release-phase-4-7.mjs` 生成的 JSON 报告。按仓库规范先完成许可证检查、第三方归属报告和可重链接源码打包。桌面源码包需将桌面版本号显式传给 `scripts/make-lgpl-relink-bundle.sh`。独立 Agent 在自己的干净源码树中运行同名脚本。

```sh
node --test scripts/release-compat.test.mjs scripts/release-matrix.test.mjs
node scripts/release-compat.mjs gate release-gate.json artifacts/desktop-gate.json
node scripts/release-compat.mjs build artifacts release-plan.json manifest.json
node scripts/release-compat.mjs init staging
node scripts/release-compat.mjs stage artifacts manifest.json staging
node scripts/release-compat.mjs verify staging manifest.json
```

`init` 只创建新的隔离目录，后续版本复用同一目录。所有输入产物须为 `artifacts` 下独立、非空的普通文件。清单使用构建系统提供的提交和版本声明，按实际文件字节计算摘要。输入计划字段如下。

| 字段 | 内容 |
| --- | --- |
| `release` | 渠道本次发布版本，三段数字 |
| `platforms` | 本次发布承诺的平台数组，可选 `win32-x64`、`darwin-arm64`、`linux-x64`、`linux-arm64`。已有渠道不能删减平台 |
| `components` | 以 `desktop`、`agent`、`kernel`、`mobile`、`cot` 为键的对象 |
| `evidence` | 下表各证据名到产物文件名的映射 |

每个组件使用同一结构。这里示例为单个平台的 Agent。多平台计划要为每个目标提供文件。COT 的 `files` 只有一个键 `portable`。最低版本关系按计划中的实际组件版本逐项检查。提交值由可信构建系统填入，不能把测试用占位值当作构建证明。

```json
{
  "version": "0.9.91",
  "commit": "0123456789abcdef0123456789abcdef01234567",
  "features": ["history", "cot-preflight-v2", "owner-attention-v1"],
  "minimum": {"desktop": "0.1.0", "kernel": "0.1.0"},
  "migration": "additive tables for hosted snapshots",
  "rollbackFloor": "0.9.91",
  "files": {"win32-x64": "opencot-agent-windows.zip"}
}
```

| 证据名 | 内容 |
| --- | --- |
| `desktop-license`、`desktop-gpl`、`desktop-notice`、`desktop-llm` | 桌面仓库 LICENSE、LICENSE-GPL-3.0、NOTICE、native/opencot-llm-rs/NOTICE 的副本 |
| `agent-license`、`agent-gpl`、`agent-notice`、`agent-llm` | 独立仓库 kernel 目录下的相应文件 |
| `agent-mit`、`agent-remote` | 独立仓库 LICENSE、runtime/opencot-remote-LICENSES.txt |
| `desktop-rust`、`agent-rust` | 各仓库 THIRD-PARTY-RUST.html |
| `desktop-source`、`agent-source` | 各自版本对应的可重链接源码 tar.gz |
| `desktop-gate` | 上面 gate 命令生成的脱敏结果 |

`stage` 持独占锁，复核本地产物、历史版本、平台覆盖和不可替换的组件摘要。所有内容就位后原子更新一个包含各平台的 `latest.json`，完成后重新读取全部对象。脚本不上传文件或改线上指针。若另行发布了同结构的只读 HTTPS 渠道，可用下列命令比对受信本地清单，禁止重定向，核对每个文件的长度和摘要，并在核验前后检查渠道索引。该检查不替代平台原生签名、实际安装冒烟、Rust 许可检查或构建来源审计。

```sh
node scripts/release-compat.mjs verify-public https://releases.example.invalid/isolated/ manifest.json
```

## 系统服务与回退

- `opencot-agent service preflight --json` 显示原实例编号、写入方、PID、已受理工作、切换阻塞原因、系统服务与用户执行器状态。不同计数可能覆盖同一任务，不宜相加。控制管道暂时不可达时仍需通过实例文件锁核对旧写入方。检查不会停止服务或启动执行器。
- Windows x64 的 `service restart` 在原实例复核 PID、启动时间、任务及维护状态并暂停接受新请求，然后请求服务控制管理器重启。失败信息保留原实例编号。若管理器未能停止原服务，原实例在 90 秒后恢复接收。用户退出登录只影响用户执行器，系统服务不依赖桌面窗口。
- `opencot-agent update status --json` 的 `rollback` 报告候选、数据兼容性和阻塞原因。真实回退仍会检查版本下限、签名和缓存内容。降级前再次核验未完成回执、项目记录、看板和托管快照。旧运行时不能读取时保持当前数据。试运行启动失败只恢复 Agent 自身受管数据，不回滚用户项目文件。
