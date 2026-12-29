# 在 Linux NAS 或 VPS 上运行 TaroBird

[English](docker.md)

容器提供常驻主机和网页版。手机用 TaroBird App 配对，电脑用浏览器连接。直接使用官方镜像，支持 Linux x86-64 和 ARM64，需要 Docker Engine 和 Compose v2。

## 启动

在 Linux 服务器上执行以下命令。

```sh
mkdir tarobird && cd tarobird
curl -fsSLO https://raw.githubusercontent.com/cloveric/tarobird/main/compose.yaml
docker compose pull
docker compose up -d --wait
docker compose exec tarobird tarobird status
```

首次启动自动生成主机身份、选择空闲端口并登记管理 CLI。可在首次启动前设置环境变量 `TAROBIRD_HOST_NAME`，默认名称为 TaroBird。以后修改这个变量不会覆盖已有主机名称。

推荐在自己管理的 Linux 主机上运行。Compose 使用[宿主机网络](https://docs.docker.com/engine/network/drivers/host/)，让配对能使用真实网卡地址。无需配置端口映射。容器里的 Bot 也能访问宿主机上的回环服务，请只运行可信的引擎和任务。不要挂载 Docker 套接字或个人主目录。桌面窗口、系统托盘和宿主机屏幕控制不在此部署范围内。

## 选择镜像版本

镜像发布在 `ghcr.io/cloveric/tarobird`，从 1.16.1 开始提供，包含 `linux/amd64` 和 `linux/arm64`，Docker 会自动选对架构。

| 标签 | 内容 |
| --- | --- |
| `latest` | 最新正式版，Compose 默认使用 |
| `1.16.1` | 固定为这个版本 |

想固定版本时，在 `compose.yaml` 旁边的 `.env` 文件里写明版本号，该目录下的 `docker compose` 命令都会使用它。

```sh
echo TAROBIRD_VERSION=1.16.1 >> .env
```

## 安装引擎

容器不会自动继承 NAS 上的 AI 引擎、登录状态或文件。按需在容器内安装并登录一种引擎，例如 Codex。

```sh
docker compose exec tarobird npm install -g @openai/codex
docker compose exec tarobird codex login --device-auth
docker compose exec tarobird tarobird engines status
```

引擎需要支持当前 Linux 架构。npm 全局安装位置为 `/home/node/.local`。检测到程序后仍需完成该引擎的授权。配对成功后可在手机或网页版新建 Bot。只需读取某个项目时，可给该服务单独添加只读目录挂载，再在对话中选择容器内的路径。

## 连接手机

- **同一局域网**。运行下面第一条命令，扫终端里的二维码或将完整连接信息粘贴到手机 App。核对主机和设备，第二条命令里的 `CODE` 换成手机显示的 8 位配对码。
- **多网卡 NAS**。在第一条命令末尾加 `--address LAN_IP`，将 `LAN_IP` 换成手机可达的 NAS 局域网地址。允许可信局域网访问配对信息中的 HTTPS 端口。首次启用线路可能重启内部服务，容器会继续运行。
- **仅有公网地址的 VPS**。可先在服务器和手机加入同一个 Tailscale 网络，再将 `--lan` 换成 `--tailscale`。其他线路见[手机配对与远程连接](host-cli.md#手机配对与远程连接)。

```sh
docker compose exec tarobird tarobird pair --lan
docker compose exec tarobird tarobird devices approve CODE
```

## 连接浏览器

```sh
docker compose exec tarobird tarobird pair --browser
```

默认链接只供主机本地访问。从另一台电脑访问时，在电脑上建立 SSH 本地转发，把下面两处 `PORT` 都替换为链接中的同一端口，并换成自己的 SSH 账号和地址。

```sh
ssh -N -L 127.0.0.1:PORT:127.0.0.1:PORT user@nas.example
```

保持 SSH 连接，原样打开邀请链接，点击「配对此设备」，再在服务器上用上面的批准命令确认。邀请仅供本人使用，不要公开链接、二维码或配对码。其他访问方式见[网页版指南](client/web-client.zh-CN.md)。请勿将本地 HTTP 端口开放到公网。

## 验证模型回复和数据保留

容器健康检查只检查主机。要确认引擎也能工作，请在已配对的浏览器或手机里新建 Bot，选择账号可用的模型。新建对话，让它做一道简单的加法题，检查 Bot 的回复中是否有正确答案。如果服务商提示模型不可用，请检查登录状态，换一个可用模型再试。

例如，可以在运行中的容器里安装 OpenCode，列出内置服务商提供的模型。模型是否可用、是否收费由服务商决定。

```sh
docker compose exec tarobird npm install -g opencode-ai
docker compose exec tarobird opencode models opencode
```

在测试环境中，等所有任务结束，在原目录沿用相同的 Compose 项目名，执行 `docker compose up -d --force-recreate --wait`。用之前配对的浏览器重新打开主机地址，无需重新生成邀请。确认原来的 Bot 和回复还在。更换 Compose 项目名会创建独立的数据卷。

## 更新、备份与排错

- 默认项目名为 `tarobird`，数据卷为 `tarobird_home`。整个 `/home/node` 会保留，包括主机身份、配对、会话、Bot 工作区和引擎登录信息。使用同一项目名和本地数据卷，避免同时启动第二份主机。容器以 UID 1000 运行。
- 更新前确认任务已结束。执行 `docker compose stop`，备份整个[数据卷](https://docs.docker.com/engine/storage/volumes/)，妥善保管其中的凭据。`.env` 里固定了版本的，先改成新版本号。然后在同一目录执行以下命令。若下载失败，可用 `docker compose start` 启动原容器。**不要执行 `docker compose down -v`，该命令会删除数据卷。**

```sh
docker compose pull
docker compose up -d --wait
```

- 退回旧版本时，先执行 `docker compose stop`，恢复更新前的备份，把 `.env` 里的 `TAROBIRD_VERSION` 改成旧版本号，再执行上面两行命令。新版本用过的数据不要直接交给旧版本启动。
- 以前用源码构建的，先在原目录执行一次 `git pull --ff-only`，再执行上面两行命令。数据卷不变。

- 启停与更新都交给 Compose。停机时主机会等当前任务收尾，超过 6 分钟 Docker 仍可能强制停止容器。长任务结束后再更新。
- 先用 `docker compose ps` 和 `docker compose logs --tail 50 tarobird` 检查启动，再用 `docker compose exec tarobird tarobird logs` 查看主机日志。若出现 `unhealthy`，检查端口冲突和资源占用，确认任务状态后再决定是否 `docker compose restart`。健康检查超时不会主动中断任务。
- 已有主机缺少配置、数据库或身份文件时会拒绝启动。请恢复完整备份。需要重建 CLI 授权时，在容器内执行 `tarobird enroll`。

## 改用源码构建

需要 BuildKit。`TAROBIRD_IMAGE` 用来把自己构建的镜像和官方镜像分开。

```sh
git clone https://github.com/cloveric/tarobird.git
cd tarobird
echo TAROBIRD_IMAGE=tarobird:local >> .env
docker compose up -d --build --wait
```
