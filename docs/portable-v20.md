# Linux、macOS 与 Docker 部署

从 [v0.9.30 发布页](https://github.com/opencots/opencot-agent/releases/tag/v0.9.30) 下载所需的文件。请先核对校验值，首次启动请使用独立的空目录。保留现有目录时请先备份，在同一台机器上一次只运行一个使用该目录的实例。

| 目标 | 文件 | 推荐环境 |
| --- | --- | --- |
| Linux x86-64 | `opencot-agent-0.9.30-linux-x64.tgz` | Ubuntu 24.04 或 Debian 13 |
| Linux ARM64 | `opencot-agent-0.9.30-linux-arm64.tgz` | Ubuntu 24.04 或 Debian 13，64 位系统 |
| macOS Apple Silicon | `opencot-agent-0.9.30-darwin-arm64.tgz` | macOS 15，原生 ARM64 Node |
| 部署模板 | `opencot-agent-0.9.30-deploy.zip` | Docker Compose 或 Linux systemd 用户服务 |

直接安装需要 Node.js 22.16 以上，建议 Node.js 22.24 或 24。Linux 包使用 glibc 和 libstdc++，不适用于 Alpine/musl。macOS 包未经 Apple 公证。若系统策略禁止运行，请在本机使用对应源码自行构建。Windows 安装包、Windows 常驻服务、DPAPI 账号登录和密钥存储与自动替换运行时仍仅供 Windows 使用。Linux 本地 X11 和 Apple Silicon Mac 已支持[受限的本机截图与交互](https://github.com/opencots/opencot-agent/blob/v0.9.30/docs/portable-desktop-v25.md)。在其他平台通过环境变量提供模型 Token。请勿复制 Windows 凭据库到其他机器。

## 直接安装

在专用下载目录内同时保存 `SHA256SUMS` 和匹配的包。以下示例使用受信任的本机模型服务。

```sh
target=$(node -p 'process.platform+"-"+process.arch')
pkg="opencot-agent-0.9.30-$target.tgz"
awk -v name="$pkg" '$2 == name {print $0}' SHA256SUMS | shasum -a 256 -c - &&
  npm install --prefix "$HOME/.local" -g "./$pkg"
export PATH="$HOME/.local/bin:$PATH"
opencot-agent init --model qwen2.5:7b --base-url http://127.0.0.1:11434/v1 --auth none
opencot-agent start
opencot-agent health
opencot-agent web
```

远程模型在首次初始化时将地址替换成提供商的 HTTPS 地址，设置正确的模型名并用 `--auth env`。启动前通过私密环境配置 `OPENCOT_AGENT_API_KEY`。将密钥保留在密钥管理器或工作区以外的私有文件里。控制台默认仅在本机回环地址打开。Unix 套接字路径长度有限，数据目录过长时可通过 `OPENCOT_AGENT_HOME` 选择短路径。

### Linux 用户服务

先按上节完成初始化，确认 Node 在服务的 PATH 中，并用 `opencot-agent stop` 停止前一实例。解压部署模板包到下载目录。使用环境密钥时请先以权限 0600 创建 `~/.config/opencot-agent/environment`，仅填写对应的环境变量。不要把密钥写到单元文件中。

```sh
install -Dm644 deploy/opencot-agent.service "$HOME/.config/systemd/user/opencot-agent.service"
systemctl --user daemon-reload
systemctl --user enable --now opencot-agent
systemctl --user status opencot-agent
```

用户服务通常随用户会话运行。若需注销后继续运行，请由主机管理员为对应账号配置 systemd linger。macOS 可以直接使用 CLI 的 start、status、stop 或用进程管理器运行 `opencot-agent start --foreground`。

## Docker Compose

准备一个独立目录，放入 `SHA256SUMS`、与容器处理器匹配的 Linux 包和部署模板 ZIP。解压后，`deploy/` 应和包在同一级。Compose 在本机校验并构建镜像，无需宿主机安装 Node 或 Rust。部署模板使用 Docker 官方的 Node 基础镜像。容器使用普通用户运行，不映射主机端口，数据保存在命名卷 `agent-data`。建议固定 Compose 项目名，避免更换下载目录时连接到新卷。

```sh
export OPENCOT_MODEL='替换为模型名称'
export OPENCOT_BASE_URL='https://example.com/v1'
export OPENCOT_KEY_PATH="$HOME/.config/opencot-agent/model-key"
docker compose -p opencot -f deploy/compose.yaml up -d --build
docker compose -p opencot -f deploy/compose.yaml exec agent opencot-agent health
docker compose -p opencot -f deploy/compose.yaml exec agent opencot-agent chat
```

密钥文件只包含一行 Token，放在构建目录外。使用 Docker 的文件挂载时需要让容器内 UID 1000 具有该文件的读取权限。密钥不会写入镜像。模型和地址仅在空卷首次初始化时使用。容器里的 127.0.0.1 指向容器自身。只需要本地 Web 时，推荐在宿主机上直接安装并运行 `opencot-agent web`。不要把未授权的本机控制台代理到公网。

升级前运行 `opencot-agent backup create` 与 `opencot-agent backup verify <备份编号>` 并在卷外保存备份。停止旧容器，保留命名卷，用同一项目名和新版文件重新构建。不要同时挂载给两个 Agent，不要执行会移除数据卷的清理操作。直接安装的用户先停止服务，再更新 npm 包并启动，无需重新初始化。

## 重建与验证

`scripts/build.mjs` 使用锁定的 Rust 依赖，直接在目标平台执行后可运行 `npm pack`。发布时使用 Portable kernel 工作流在各自架构上构建，产物记录 Git 的 kernel 目录树编号。只使用同一仓库主分支可信构建的产物。在 Windows 打包目录运行 `python scripts/package-portable.py <Windows-npm包> <CI产物目录> <输出目录>`，同时将相同提交的 Verify portable package 工作流生成的 desktop-darwin-arm64 下载到 CI 产物目录下的同名子目录。脚本会逐一核对目录树编号、平台、二进制文件头，保留完整内核源码与署名。Portable package 验证工作流另行检查来源，离线安装后运行隔离测试。
