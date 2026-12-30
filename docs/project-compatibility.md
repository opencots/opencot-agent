# 项目线路、插件预检和客户端版本

## 看板

主人在费用页展开“岗位线路与独立复核”。本机检查只检查绑定、当前版本、授权、模型配置和适用的可执行文件摘要。实际试用需要在两分钟内确认同一岗位、团队与路由，每次计入本轮和当日调用上限。试用采用固定短句，禁止工具，不附项目材料，不重试，不切换备用模型。核验通过只代表此时可以调用该直连目标，有效期 15 分钟，进程重启或登记变化后需重做。

客户端读取 `workbench.catalog.contracts`，服务端支持的项目请求版本均为 1。新计划、联合回执和手机发布授权写请求须带 `options.contractVersion=1`。新桌面和 CLI 自动协商。旧客户端仍可读历史。协商失败不发送新写入，写入后回执版本不符时请查原回执，不能自动重试。字段投影样例见 [project-contracts.json](project-contracts.json)。样例省略实际请求必须提供的主人、实例、会话、项目、版本与确认信息。

- `route-preview` 传 uid，返回 routeCheck 中的 id、ticket、sample、warning。
- `route-probe` 原样传上述 id 和 ticket 及 uid。确认前请留意可能产生费用。
- `route-require` 传开发岗位 uid、未派发代码卡 id 和布尔值 require。启用后，开发与复核岗位必须不同，两边均须先完成直连核验。代理或来源不明时暂停，响应冲突时拒绝验收。
- `execution.calls` 只存结构化字段。route.model 为配置，usage.wireModel 为交给执行器的模型参数，reportedModel 是响应自报。source 按已登记直连目标核对，不证明服务商内部模型。登录态 CLI、回环转发和自定义网关没有独立来源证据。金额单位为百万分之一美元。执行器估算和本地价目表估算均不能充当账单。缺金额时保留未知，严格金额上界不明时暂停。旧记录不会用当前模型或单价回填。

## 作者离线检查

```sh
node scripts/lint-plugins.mjs ./catalog-root --agent 0.9.91
node scripts/lint-plugins.mjs ./next --against ./current --capabilities text,model
node --test test/plugin-compat.test.mjs test/plugin-market.test.mjs
```

作者目录根的 catalog.json 是条目数组，每项含 id、repository、ref、kind、version、digest、author。ref 采用 github:owner/repo/id@revision，repository 为小写 owner/repo。每个 id 目录内放 opencot.plugin.json 和 CHANGELOG.md。变更说明使用二级标题加三段版本号，下方需有正文。digest 是规范签名清单的 SHA-256，author 是公钥 DER 指纹。校验器离线检查目录、签名、版本、同版替换、变更记录、最低 Agent 版本、依赖闭包和宿主能力。不运行包脚本，不读任何签名私钥，不联网。市场仍允许原有 GitHub 目录布局，目录仅表示可发现，安装前须核对真实签名包与作者。

桌面 COT 使用相邻 opencot 仓库的 `node scripts/author-lint.mjs packages/cot-camera-mic --host 1.138.0`。它检查包名、版本、宿主、入口、变更和归档内每个文件是否与作者目录逐字节对应。旧式能力声明缺失会标记待核对。没有对扩展脚本进行安全审计，也不会授予设备权限。

## 隔离安装测试

```sh
node scripts/release-build.mjs build NEW_BUILD_DIRECTORY
node scripts/release-install.mjs NEW_BUILD_DIRECTORY/artifacts NEW_REPORT.json TRUSTED_LEGACY_CHECKOUT
```

只针对可信构建目录和经核对的旧 CLI 源码执行。npm 安装使用一次性前缀、空缓存和空配置，禁用安装脚本。启动前台守护进程、运行 doctor、验证第二个写入者被拒绝、由旧 CLI 查询新服务、暂时移走隔离副本的内核并确认失败，再恢复和重启，最后卸载、检查资料、重装、再次卸载。省略旧版目录时报告标记未测。测试不会向外部模型发送请求。

仅在用户明确触发的 GitHub 托管 Windows 临时机上，参数 --hosted-scm 额外注册唯一服务，检查切换、恢复标志拦截、重启和卸载。不得将测试改为已有服务名或个人资料目录。该操作不模拟交互注销和操作系统重启。Windows 之外只验证前台无 GUI 生命周期。安装包仅为 npm 形态，签名桌面安装器需另行实测。
