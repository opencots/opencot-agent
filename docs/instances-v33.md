# 一台电脑运行多个智能体

v0.9.33 可以让多个实例共享同一份程序。每个实例有自己的模型配置、账号登录、工作区、会话、记忆、渠道、定时任务、备份和桌宠设置。创建实例时不会复制默认实例的凭据或历史。

## Windows 快速开始

1. 运行完整安装程序，选择「新建命名智能体」，输入 `小秘书`，按需勾选桌宠、快捷方式和登录启动。已有安装也可以从托盘打开管理中心，选择「新建智能体」，无需重新安装。
2. 第一次打开该实例的 Web 控制台，登录账号或配置模型。待实例启动后，单击对应的[桌宠](pets-v33.md)聊天。可在管理中心单独打开其控制台或快捷聊天。
3. 再创建 `程序员`，指定另一套模型或账号。两个实例可以同时工作。在管理中心选择实例，独立启停、设置登录启动和管理桌宠。
4. 暂时不用时，停止该实例并归档。管理中心会关闭该实例的托盘、移除它的快捷方式和登录启动项，保留原数据。已注册 Windows 服务的实例需先单独移除该服务。恢复后请核对桌面和登录启动选项。

登录启动和 Windows 服务是两种不同方式。登录启动面向桌宠和托盘。注册 Windows 服务可让后台在注销后继续运行，桌宠及聊天窗口只显示在登录用户的桌面上。系统服务需要按实例授权和配置凭据。升级共享程序前请先保存各实例的工作并分别备份。仅更新后台内核无法添加安装向导、管理中心和新的桌宠窗口。

## 数据路径

默认根目录为用户目录下的 `.opencot-agent`。指定 `--home` 或环境变量 `OPENCOT_AGENT_HOME` 可选用另一套根目录。命名实例在根目录下建立 `instances/<名称>/`。旧版直接升级时默认实例沿用原目录、原工作区和原账号记录，不自动迁移或重新登录。

```text
.opencot-agent/
  config.json                  默认实例
  workspace/
  instances.json               名称与标识清单
  instances/
    小秘书/
      instance.json            标识与归档状态
      config.json              配置模型后生成
      pet.json                 桌宠设置
      workspace/
      backups/
    程序员/
      ...
```

- 名称支持 1 至 32 位常用汉字、英文字母、数字、下划线、短横线和内部空格。禁止以短横线开头，不能包含路径分隔符、点号、首尾空格和 Windows 设备保留名。英文大小写视为同名。默认实例保留名称 `默认`，不能归档。
- 一个根目录支持最多 128 个命名实例，包含归档实例。已有同名目录、文件或归档记录时创建会停止。请通过管理中心恢复原实例。避免手动移动、改名、链接目录或编辑清单，服务名、登录数据和工作区引用可能与路径相关。
- 每个实例默认使用独立工作区，不能将其它实例的私有数据目录设为工作区。自定义外部目录请分别指定，避免多个实例同时改写同一批文件。同一根目录下同一个 Telegram 机器人只能绑定一次，已归档实例的绑定仍然保留。需转移时请先恢复、停止并解绑。
- 新建的 Windows `instances` 目录会阻断上级服务权限继承。若该目录原已存在且权限不符合要求，程序不会接管或修改它。实例共享当前用户能读取的文件和系统资源。如需在不同人员或不可信程序之间隔离，请使用独立系统用户或虚拟机。
- 数据备份按实例创建，恢复时选择对应实例。请保管完整数据目录，普通备份不会复制所有登录凭据、渠道密钥和注册信息。仅复制 `instances.json` 无法迁移数据。

## 命令行

以下示例假设已安装 `opencot-agent` 命令。仅通过 Windows 安装程序安装时，也可在安装位置的 `app` 文件夹内使用 `.\opencot-agent.cmd`。示例中的本地模型需要你已有可用的兼容服务。

```powershell
opencot-agent instance list --json
opencot-agent instance create "小秘书" --confirm
opencot-agent instance resolve "小秘书" --json
opencot-agent --instance "小秘书" web
```

在本机 Web 控制台配置，或在另一个终端按需初始化并启动。

```powershell
opencot-agent --instance "小秘书" init --model qwen2.5:7b --base-url http://127.0.0.1:11434/v1
opencot-agent instance start "小秘书" --confirm
opencot-agent --instance "小秘书" status
opencot-agent --instance "小秘书" chat --session pet "你好"
opencot-agent --instance "小秘书" backup create
opencot-agent instance stop "小秘书" --confirm
opencot-agent instance archive "小秘书" --confirm
opencot-agent instance restore "小秘书" --confirm
```

一般命令省略 `--instance` 即选择默认实例。`instance` 管理命令直接接收名称，无需再指定 `--instance`。创建只建立数据目录，恢复只解除归档。命令行管理不修改桌面快捷方式和登录启动项，如有此需求请用 Windows 管理中心。
