# Remote.rs 服务端部署指南（`remoters-server`）

`remoters-server` 是 Remote.rs 的自托管账号、设备目录、远程控制中心（Web Control Tower / PWA）、安全 WebRTC 信令代理以及可选内嵌 `iroh-relay` 中继服务端。

服务端支持 **SQLite（WAL 模式）** 与 **PostgreSQL**，零外部运行时依赖，可通过 Docker Compose、Linux `systemd` 或 macOS `launchd` 快速部署到公网服务器或内网环境。

---

## 目录

1. [架构与端口说明](#架构与端口说明)
2. [CLI 参数与环境变量对照表](#cli-参数与环境变量对照表)
3. [公网部署方式一：Docker Compose（推荐）](#公网部署方式一docker-compose推荐)
4. [国内低延迟自建 TURN：Docker Compose + coturn（HMAC 临时凭证）](#国内低延迟自建-turndocker-compose--coturnhmac-临时凭证)
5. [公网部署方式二：Linux 裸机 + systemd 服务](#公网部署方式二linux-裸机--systemd-服务)
6. [本机 / 内网部署：macOS launchd](#本机--内网部署macos-launchd)
7. [HTTPS 反向代理配置（Caddy 与 Nginx）](#https-反向代理配置caddy-与-nginx)
8. [数据库选型、备份与迁移](#数据库选型备份与迁移)
9. [公网安全加固清单](#公网安全加固清单)
10. [验证与排障命令](#验证与排障命令)

---

## 架构与端口说明

### 端口与职责一览

| 端口 | 协议 | 监听方 | 用途与说明 |
| --- | --- | --- | --- |
| `8787` | TCP (HTTP/1.1 + WebSocket) | `remoters-server` | 账号与设备 API（`/api/v1/*`）、健康检查（`/health`）、主机控制通道 WebSocket（`/api/v1/host/control/ws`）、内嵌 Web 控制台 / PWA（`/`）、WebRTC 信令代理（`/api/v1/webrtc/offer`）。默认监听 `127.0.0.1:8787`（Docker 镜像默认 `0.0.0.0:8787`）。 |
| `47822` | TCP (HTTP/1.1 + WebSocket Upgrade) | `remoters-server`（可选内嵌 `iroh-relay`） | 跨网 NAT 穿透协助与中继回退（`/relay`、`/generate_204`、`/ping`）。默认关闭，需通过 `--relay-bind` 或 `REMOTERS_RELAY_BIND` 启用。 |
| `47821` | UDP | **被控端 / 主控端（非服务端）** | 桌面端直连 QUIC 传输默认端口（画面、键鼠、音频、剪贴板与文件传输）。局域网 / VPN 直连或 `iroh` P2P 打洞成功时流量直接走端到端路径，不经过服务端。 |
| `port + 1`（默认 `47822`） | TCP | **被控端（非服务端）** | 桌面端本地 WebRTC HTTP 信令与本地静态 PWA 默认端口（局域网浏览器直连用）。 |

> **端到端加密说明**：即使双端均处于严格防火墙或对称 NAT 后回退到 `iroh-relay`（`47822`），所有远程桌面媒体流、键鼠输入与剪贴板数据仍然全程由 `iroh` Ed25519 TLS 1.3 + Remote.rs 配对认证端到端加密，服务端与中继节点均无法解密会话内容。

### `iroh-relay` 对外地址推导优先级

服务端通过 `GET /api/v1/relay/info` 与 `POST /api/v1/devices/{id}/relay-ticket` 向客户端通告中继 URL，生效优先级如下：

1. **`--iroh-relay-url` / `REMOTERS_IROH_RELAY_URL`**（最高优先级）：直接下发指定 URL（如反代后的 `https://relay.example.com` 或外部独立中继地址）。
2. **内嵌中继 + `--public-host` / `REMOTERS_PUBLIC_HOST`**：
   - 若填写完整 URL（如 `https://relay.example.com`），直接使用；
   - 若仅填写域名或 IP（如 `relay.example.com` 或 `203.0.113.10`），自动拼装为 `http://<host>:<relay_port>`（IPv6 自动加方括号）。
3. **仅配置 `--relay-bind` 未配置前两项**：回退为 `http://<local_addr>`（如 `http://0.0.0.0:47822`）。**公网部署时切勿依赖此回退值**，务必显式配置 `REMOTERS_IROH_RELAY_URL`（配合 TLS 反代，推荐）或 `REMOTERS_PUBLIC_HOST`。

---

## CLI 参数与环境变量对照表

所有选项均支持环境变量和命令行参数，**CLI 参数优先级高于环境变量**。运行 `remoters-server --help` 可查看内置摘要。

| CLI 参数 | 对应环境变量 | 默认值 | 说明与可选值 |
| --- | --- | --- | --- |
| `--bind <addr>` | `REMOTERS_SERVER_BIND` | `127.0.0.1:8787`<br>（Docker 镜像：`0.0.0.0:8787`） | HTTP/WS API 与 Web 控制台监听地址（如 `0.0.0.0:8787`、`127.0.0.1:8787`）。 |
| `--db <path-or-url>`<br>（别名：`--database-url`、`--data`） | `REMOTERS_DATABASE_URL`<br>（回退：`DATABASE_URL`、`REMOTERS_SERVER_DATA`） | `./remoters-server.db`<br>（Docker 镜像：`/data/remoters-server.db`） | 支持 SQLite 文件路径、`sqlite:///path/to.db`、`:memory:`，或 PostgreSQL 连接串 `postgres://...` / `postgresql://...`。启动日志会自动脱敏密码。 |
| `--registration-mode <mode>` | `REMOTERS_REGISTRATION_MODE` | `open` | 新用户注册策略：`open`（开放注册）、`invite`（别名 `invite-only` / `invite_only`，需管理员签发邀请码）、`closed`（别名 `disabled`，禁止所有新注册）。 |
| `--relay-bind <addr\|disabled>` | `REMOTERS_RELAY_BIND` | 关闭（未设置） | 内嵌 `iroh-relay` 监听地址，如 `0.0.0.0:47822` 或 `127.0.0.1:47822`。填入 `none` / `disabled` / `off` 可显式关闭。 |
| `--iroh-relay-url <url\|disabled>` | `REMOTERS_IROH_RELAY_URL` | 未设置 | 对外通告的 `iroh-relay` 地址，必须以 `http://` 或 `https://` 开头（自动去除末尾 `/`）。推荐配合反代填 `https://relay.example.com`。填入 `none` / `disabled` / `off` 关闭。 |
| `--public-host <host-or-url>` | `REMOTERS_PUBLIC_HOST` | 未设置 | 内嵌 `iroh-relay` 的公网主机名、IP 或完整 `http(s)://` URL（仅在未设置 `--iroh-relay-url` 时生效）。 |
| `--relay-secret <secret>` | `REMOTERS_RELAY_SECRET` | 每次启动随机生成 32 字节 | 可选固定中继密钥字符串（内部经 SHA-256 派生为 32 字节密钥）。 |
| `--allow-anonymous-webrtc-proxy[=bool]` | `REMOTERS_ALLOW_ANONYMOUS_WEBRTC_PROXY` | `false` | 是否允许未登录请求调用 `POST /api/v1/webrtc/offer`（布尔值支持 `true`/`false`/`1`/`0`/`yes`/`no`/`on`/`off`）。**公网部署务必保持 `false`**。 |
| `--cf-turn-token-id <id>` | `REMOTERS_CF_TURN_TOKEN_ID` | 未设置 | Cloudflare Realtime TURN Token ID（每月 1 TB 免费流量）。与 `REMOTERS_CF_TURN_API_TOKEN` 同时配置后，`/api/v1/webrtc/ice-servers` 会自动签发并缓存短生命周期 TURN 凭证，实现公网跨 NAT/对称 NAT 的浏览器 WebRTC 直连与中继。 |
| `--cf-turn-api-token <token>` | `REMOTERS_CF_TURN_API_TOKEN` | 未设置 | Cloudflare Realtime TURN API Token，用于调用 `generate-ice-servers` 接口（若 Cloudflare API 不可达则自动降级为 STUN 或静态 TURN）。 |
| `--ice-stun-urls <urls\|disabled>` | `REMOTERS_ICE_STUN_URLS` | `stun:stun.cloudflare.com:3478` | 逗号分隔的公网 STUN 地址列表，下发给浏览器与主机用于打洞获取公网 `srflx` 候选地址；填入 `none` / `disabled` / `off` 可禁用。自建 `coturn` 时推荐填 `stun:turn.example.com:3478`。 |
| `--ice-turn-url <urls>` | `REMOTERS_ICE_TURN_URL` | 未设置 | 逗号分隔的 TURN 地址列表（如 `turn:turn.example.com:3478?transport=udp,turns:turn.example.com:5349?transport=tcp`）。与 `REMOTERS_ICE_TURN_SECRET` 同时配置时启用本地 `coturn` HMAC-SHA1 临时凭证（**最高优先级，优先于 Cloudflare TURN**）；未配置密钥时作为静态 TURN 兜底。 |
| `--ice-turn-secret <secret>` | `REMOTERS_ICE_TURN_SECRET` | 未设置 | 自建 `coturn` 的共享密钥（对应 `turnserver.conf` 中的 `use-auth-secret` + `static-auth-secret`）。与 `REMOTERS_ICE_TURN_URL` 同时设置后，`/api/v1/webrtc/ice-servers` 在本地 0ms 生成标准短生命周期 `HMAC-SHA1` TURN 凭证，零外部 API 依赖，特别适合国内云主机部署。 |
| `--ice-turn-ttl-secs <secs>` | `REMOTERS_ICE_TURN_TTL_SECS` | `86400` | 本地 `coturn` HMAC 临时凭证有效期（秒），服务端自动限制在 `60..=86400` 之间。 |
| `--ice-turn-username <user>` | `REMOTERS_ICE_TURN_USERNAME` | 未设置 | 静态 TURN 用户名（仅在未配置 `REMOTERS_ICE_TURN_SECRET` 与 Cloudflare TURN 时生效）。 |
| `--ice-turn-credential <pass>` | `REMOTERS_ICE_TURN_CREDENTIAL` | 未设置 | 静态 TURN 密码/凭证（仅在未配置 `REMOTERS_ICE_TURN_SECRET` 与 Cloudflare TURN 时生效）。 |

> **WebRTC ICE / TURN 凭证下发优先级**（`GET /api/v1/webrtc/ice-servers`）：
> 1. **本地 `coturn` HMAC-SHA1 临时凭证**（`REMOTERS_ICE_TURN_URL` + `REMOTERS_ICE_TURN_SECRET`）：0ms 本地签发，不依赖外部网络，推荐国内与私有化部署。
> 2. **Cloudflare Realtime TURN**（`REMOTERS_CF_TURN_TOKEN_ID` + `REMOTERS_CF_TURN_API_TOKEN`）：自动缓存并签发短生命周期 TURN 凭证，API 不可达时自动降级。
> 3. **静态 TURN 兜底**（`REMOTERS_ICE_TURN_URL` + `REMOTERS_ICE_TURN_USERNAME` / `REMOTERS_ICE_TURN_CREDENTIAL`）。

---

## 公网部署方式一：Docker Compose（推荐）

每次发布 `v*` Git Tag 时，GitHub Actions 会自动构建并推送多架构（`linux/amd64` + `linux/arm64`）预构建镜像至 GitHub Container Registry（GHCR）：

- `ghcr.io/yongtong19/remoters-server:latest`（最新正式版）
- `ghcr.io/yongtong19/remoters-server:<tag>`（例如 `v0.2.0`，适合生产环境锁定版本）
- `ghcr.io/yongtong19/remoters-server:<major>.<minor>`（例如 `0.2`，自动跟踪同次版本补丁）

**VPS 上无需安装 Rust 工具链，也无需本地编译，直接拉取 GHCR 镜像即可启动。**

### 0. 快速方式：仅用 GHCR 预构建镜像（无需克隆代码仓库）

只需在服务器上准备目录与 `docker-compose.yml`（从仓库直接下载即可）：

```sh
mkdir -p ~/remoters-server/data && cd ~/remoters-server
chmod 777 data
# 如偏好最小权限，也可按容器内 remoters 用户 UID/GID 授权（默认 999:999）

curl -fsSLO https://raw.githubusercontent.com/yongtong19/remoters/main/docker-compose.yml
docker compose pull
docker compose up -d
```

如需单命令直接启动测试（以 `open` 模式注册首位管理员后再改为 `invite`）：

```sh
docker run -d --name remoters-server --restart unless-stopped \
  -p 127.0.0.1:8787:8787 \
  -p 127.0.0.1:47822:47822 \
  -v "$PWD/data:/data" \
  -e REMOTERS_REGISTRATION_MODE=invite \
  -e REMOTERS_RELAY_BIND=0.0.0.0:47822 \
  -e REMOTERS_IROH_RELAY_URL=https://relay.example.com \
  ghcr.io/yongtong19/remoters-server:latest
```

### 1. 准备目录与配置

若你希望通过仓库管理配置或自行构建镜像：

```sh
git clone https://github.com/yongtong19/remoters.git
cd remoters

# 创建持久化数据目录，确保容器内非 root 用户 `remoters` 可写入 SQLite 数据库
mkdir -p data
chmod 777 data
# 如偏好最小权限，也可在首次拉取镜像后按容器内 `remoters` 的 UID/GID 授权：
# sudo chown -R 999:999 data
```

`docker-compose.yml` 默认拉取 `ghcr.io/yongtong19/remoters-server:latest`（可通过环境变量 `REMOTERS_SERVER_IMAGE=ghcr.io/yongtong19/remoters-server:v0.2.0` 锁定版本）。如需从本地源码自行编译镜像，取消注释 `docker-compose.yml` 中的 `build:` 配置后执行 `docker compose up -d --build`。

检查并按需修改 `docker-compose.yml` 中的环境变量：

- **配合 HTTPS 反向代理（推荐）**：
  - 将 `ports` 改为仅绑定本机回环，防止绕过 TLS 直连：
    - `"127.0.0.1:8787:8787"`
    - `"127.0.0.1:47822:47822"`
  - 设置 `REMOTERS_IROH_RELAY_URL: "https://relay.example.com"`（替换为你的实际域名）。
- **无反代直接用公网 IP 测试**：
  - 保留 `ports` 为 `8787:8787` 与 `47822:47822`；
  - 注释 `REMOTERS_IROH_RELAY_URL`，取消注释并设置 `REMOTERS_PUBLIC_HOST: "203.0.113.10"`（将通告 `http://203.0.113.10:47822`）。

### 2. 首次启动并初始化首位管理员账号

> **重要机制**：`remoters-server` 会将数据库中**第一个注册的账号**自动设为 `admin`（后续账号为 `member`）。由于 `invite` 模式要求已有管理员生成的邀请码、`closed` 模式禁止所有注册，**空白数据库首次部署必须临时以 `open` 模式启动一次以创建首位管理员**。

```sh
# 1）临时以 open 模式拉取镜像并启动
REMOTERS_REGISTRATION_MODE=open docker compose run --rm -d --service-ports --name remoters-bootstrap \
  -e REMOTERS_REGISTRATION_MODE=open remoters-server
```

或者更直观的方式——临时将 `docker-compose.yml` 中的 `REMOTERS_REGISTRATION_MODE` 改为 `"open"`，然后执行：

```sh
docker compose pull
docker compose up -d
```

接着通过浏览器打开 `https://remote.example.com`（或本机 `http://127.0.0.1:8787`）注册第一个管理员账号，或直接使用 `curl` 注册：

```sh
curl -fsS -X POST http://127.0.0.1:8787/api/v1/auth/register \
  -H 'Content-Type: application/json' \
  -d '{
    "username": "admin",
    "password": "change-me-strong-password",
    "display_name": "Administrator",
    "device_label": "Bootstrap CLI"
  }'
```

确认返回的 JSON 中 `"role": "admin"` 后，**立即**将 `docker-compose.yml` 中的 `REMOTERS_REGISTRATION_MODE` 切回 `"invite"`（需要邀请他人注册）或 `"closed"`（仅本人使用），再重建容器使配置生效：

```sh
# 若使用了上面的 bootstrap 临时容器，先停止删除：
# docker rm -f remoters-bootstrap

docker compose up -d
```

### 3. 签发注册邀请码（`invite` 模式）

管理员可在 Web 控制台管理注册邀请码，也可通过 API 创建：

```sh
curl -fsS -X POST https://remote.example.com/api/v1/admin/invites \
  -H "Authorization: Bearer <ADMIN_TOKEN>" \
  -H 'Content-Type: application/json' \
  -d '{"max_uses": 5, "expires_in_secs": 604800}'
```

### 4. 日常运维与升级

```sh
# 查看实时日志
docker compose logs -f remoters-server

# 从 GHCR 拉取最新镜像并滚动升级（数据保留在 ./data，无需本地编译）
docker compose pull
docker compose up -d
```

> 如在 `docker-compose.yml` 中启用了本地 `build:`，升级命令为 `git pull && docker compose up -d --build`。

---

## 国内低延迟自建 TURN：Docker Compose + `coturn`（HMAC 临时凭证）

如果服务端部署在国内云主机（阿里云 / 腾讯云 / 华为云等），或希望彻底摆脱对外部 Cloudflare TURN API 的依赖，推荐使用仓库内置的 `deploy/docker-compose.coturn.yml` 与 `deploy/turnserver.conf.example` 一键并行部署 `remoters-server` + `coturn`。

该方案具备以下特点：
- **国内镜像加速**：默认使用 CNB 镜像源 `docker.cnb.cool/yongtong.me/remote.rs/remoters-server:latest`（如需切换 GHCR 可设置 `REMOTERS_SERVER_IMAGE=ghcr.io/yongtong19/remoters-server:latest`）。
- **0ms 本地动态鉴权**：`remoters-server` 使用标准 `coturn` REST API 算法（`username = "<unix_expiry>:<subject>"`，`credential = base64(HMAC-SHA1(secret, username))`）本地签发短生命周期凭证，无需调用任何外部接口。
- **全协议穿透**：支持多地址下发（`turn:<host>:3478?transport=udp`、`turn:<host>:3478?transport=tcp`、`turns:<host>:5349?transport=tcp`）与内置国内 STUN（`stun:<host>:3478`）。

### 1. 准备 `turnserver.conf` 与共享密钥

```sh
# 1）生成高强度共享密钥（remoters-server 与 coturn 两端必须一致）
TURN_SECRET="$(openssl rand -hex 32)"
echo "TURN_SHARED_SECRET=${TURN_SECRET}"

# 2）复制并编辑 coturn 配置
cp deploy/turnserver.conf.example deploy/turnserver.conf
```

编辑 `deploy/turnserver.conf` 重点修改以下项：
- `external-ip`：填写服务器公网 IP；若为云厂商 NAT 弹性公网 IP，建议按 `<公网IP>/<内网IP>` 填写（例如 `203.0.113.10/172.17.0.5`）。
- `realm` / `server-name`：填写 TURN 域名（如 `turn.example.com`）。
- `static-auth-secret`：填入上面生成的 `TURN_SECRET`。
- 若需启用 `turns://`（`5349/TCP`），将 TLS 证书目录挂载到 `/etc/coturn/certs:ro` 并取消注释 `cert=` 与 `pkey=`。

### 2. 启动 `remoters-server` + `coturn`

在仓库根目录（或 `deploy/` 目录）准备 `.env`：

```ini
TURN_PUBLIC_HOST=turn.example.com
TURN_SHARED_SECRET=<替换为与 turnserver.conf 一致的密钥>
REMOTERS_IROH_RELAY_URL=https://relay.example.com
REMOTERS_REGISTRATION_MODE=invite
REMOTERS_ICE_TURN_TTL_SECS=86400
```

然后启动服务：

```sh
mkdir -p deploy/data && chmod 777 deploy/data
docker compose -f deploy/docker-compose.coturn.yml --env-file .env up -d
```

### 3. 防火墙 / 安全组端口放行

除反代所需的 `80/TCP`、`443/TCP` 外，请为 `coturn` 放行：
- `3478/UDP`、`3478/TCP`（STUN + TURN）
- `5349/TCP`（TURNS over TLS，启用证书时）
- `49152-65535/UDP`（WebRTC 媒体中继端口段）

### 4. 验证动态 HMAC TURN 凭证下发

```sh
curl -fsS https://remote.example.com/api/v1/webrtc/ice-servers \
  -H "Authorization: Bearer <YOUR_TOKEN>"
```

预期返回包含国内 STUN 地址以及带有 `<unix_expiry>:<username>` 临时用户名与 Base64 HMAC 凭证的 `turn:` / `turns:` 列表。

---

## 公网部署方式二：Linux 裸机 + `systemd` 服务

适合希望直接运行原生二进制文件、无需 Docker 的 Ubuntu / Debian / Rocky Linux 服务器。

### 1. 获取二进制文件

**方式 A（推荐）：从 GitHub Releases 下载预构建二进制（无需安装 Rust）**

```sh
TAG=v0.2.0
curl -fsSLO "https://github.com/yongtong19/remoters/releases/download/${TAG}/remoters-server-${TAG}-linux-amd64.tar.gz"
curl -fsSLO "https://github.com/yongtong19/remoters/releases/download/${TAG}/remoters-server-${TAG}-linux-amd64.tar.gz.sha256"
sha256sum -c "remoters-server-${TAG}-linux-amd64.tar.gz.sha256"
tar -xzf "remoters-server-${TAG}-linux-amd64.tar.gz"
sudo install -m 0755 remoters-server /usr/local/bin/remoters-server
```

**方式 B：本地编译**

需要 Rust `1.100+` 与 Node.js（`web/dist/` 为构建产物，编译前需先构建内嵌前端资源）：

```sh
(cd web && npm ci && npm run build)
cargo build --release --locked -p remoters-server
sudo install -m 0755 target/release/remoters-server /usr/local/bin/remoters-server
```

### 2. 创建系统用户、数据目录与环境文件

```sh
sudo useradd --system --create-home --home-dir /var/lib/remoters --shell /usr/sbin/nologin remoters
sudo install -d -o remoters -g remoters -m 0750 /var/lib/remoters
sudo install -d -o root -g remoters -m 0750 /etc/remoters
```

创建 `/etc/remoters/server.env`（首次启动先设为 `open`，注册完首位管理员后改为 `invite` 或 `closed` 并重启服务）：

```ini
# /etc/remoters/server.env
REMOTERS_SERVER_BIND=127.0.0.1:8787
REMOTERS_DATABASE_URL=/var/lib/remoters/remoters-server.db
REMOTERS_REGISTRATION_MODE=invite
REMOTERS_RELAY_BIND=127.0.0.1:47822
REMOTERS_IROH_RELAY_URL=https://relay.example.com
REMOTERS_ALLOW_ANONYMOUS_WEBRTC_PROXY=false
```

限制配置文件权限（特别是使用包含密码的 PostgreSQL 连接串时）：

```sh
sudo chown root:remoters /etc/remoters/server.env
sudo chmod 0640 /etc/remoters/server.env
```

### 3. 创建 `systemd` 单元文件

创建 `/etc/systemd/system/remoters-server.service`：

```ini
[Unit]
Description=Remote.rs Account, Control Tower & Embedded iroh-relay Server
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=remoters
Group=remoters
WorkingDirectory=/var/lib/remoters
EnvironmentFile=/etc/remoters/server.env
ExecStart=/usr/local/bin/remoters-server
Restart=on-failure
RestartSec=3s
LimitNOFILE=65536

# 安全沙箱加固
NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
ReadWritePaths=/var/lib/remoters

[Install]
WantedBy=multi-user.target
```

### 4. 启动与管理

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now remoters-server
sudo systemctl status remoters-server
sudo journalctl -u remoters-server -f
```

修改 `/etc/remoters/server.env`（例如注册完首位管理员后将 `REMOTERS_REGISTRATION_MODE` 改为 `invite`）后重启生效：

```sh
sudo systemctl restart remoters-server
```

---

## 本机 / 内网部署：macOS `launchd`

若希望在 Mac mini 或内网 Mac 上常驻运行 `remoters-server`（例如局域网或家庭 VPN 内部使用）：

### 1. 安装二进制文件与数据目录

```sh
(cd web && npm ci && npm run build)
cargo build --release --locked -p remoters-server
mkdir -p "$HOME/.local/bin" "$HOME/Library/Application Support/remoters-server" "$HOME/Library/Logs/remoters-server"
cp target/release/remoters-server "$HOME/.local/bin/remoters-server"
```

### 2. 创建 LaunchAgent 配置

写入 `~/Library/LaunchAgents/com.remoters.server.plist`（将 `<USER>` 替换为本机用户名，将 `192.0.2.10` 替换为该 Mac 的内网/VPN IP 或域名）：

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN"
  "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>com.remoters.server</string>

  <key>ProgramArguments</key>
  <array>
    <string>/Users/&lt;USER&gt;/.local/bin/remoters-server</string>
  </array>

  <key>EnvironmentVariables</key>
  <dict>
    <key>REMOTERS_SERVER_BIND</key>
    <string>0.0.0.0:8787</string>
    <key>REMOTERS_DATABASE_URL</key>
    <string>/Users/&lt;USER&gt;/Library/Application Support/remoters-server/remoters-server.db</string>
    <key>REMOTERS_REGISTRATION_MODE</key>
    <string>invite</string>
    <key>REMOTERS_RELAY_BIND</key>
    <string>0.0.0.0:47822</string>
    <key>REMOTERS_PUBLIC_HOST</key>
    <string>192.0.2.10</string>
    <key>REMOTERS_ALLOW_ANONYMOUS_WEBRTC_PROXY</key>
    <string>false</string>
  </dict>

  <key>WorkingDirectory</key>
  <string>/Users/&lt;USER&gt;/Library/Application Support/remoters-server</string>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>StandardOutPath</key>
  <string>/Users/&lt;USER&gt;/Library/Logs/remoters-server/stdout.log</string>
  <key>StandardErrorPath</key>
  <string>/Users/&lt;USER&gt;/Library/Logs/remoters-server/stderr.log</string>
</dict>
</plist>
```

> 若需开机未登录即启动，可将 plist 放至 `/Library/LaunchDaemons/com.remoters.server.plist`（属主 `root:wheel`、权限 `0644`），并使用 `sudo launchctl bootstrap system ...` 管理。

### 3. 加载与重启

```sh
# 首次加载启动
launchctl bootstrap "gui/$(id -u)" "$HOME/Library/LaunchAgents/com.remoters.server.plist"

# 修改配置后重启
launchctl kickstart -k "gui/$(id -u)/com.remoters.server"

# 查看日志
tail -f "$HOME/Library/Logs/remoters-server/stdout.log" "$HOME/Library/Logs/remoters-server/stderr.log"

# 停止并卸载
launchctl bootout "gui/$(id -u)/com.remoters.server"
```

---

## HTTPS 反向代理配置（Caddy 与 Nginx）

公网部署强烈建议为控制面和中继面分配两个域名，并统一由反向代理终结 TLS：

- `remote.example.com` → `127.0.0.1:8787`（Web 控制台、REST API、主机控制 WebSocket `/api/v1/host/control/ws`）
- `relay.example.com` → `127.0.0.1:47822`（内嵌 `iroh-relay`：`/relay` WebSocket/HTTP Upgrade、`/generate_204`、`/ping`）

服务端对应环境变量：

```ini
REMOTERS_SERVER_BIND=127.0.0.1:8787
REMOTERS_RELAY_BIND=127.0.0.1:47822
REMOTERS_IROH_RELAY_URL=https://relay.example.com
```

> **为什么推荐单独域名 + `--iroh-relay-url https://relay.example.com`？**
> 1. 浏览器 Web 控制台（PWA）与密码/令牌传输必须走 HTTPS；
> 2. `iroh-relay` 使用标准 HTTPS 443 端口与 HTTP/WebSocket Upgrade（`/relay`），在企业/校园网防火墙环境下穿透率最高，且避免额外暴露 `47822` 明文端口。

### 方案 A：Caddy 2（自动申请与续期 TLS 证书）

编辑 `/etc/caddy/Caddyfile`：

```caddyfile
remote.example.com {
    reverse_proxy 127.0.0.1:8787 {
        flush_interval -1
        header_up Host {upstream_hostport}
    }
}

relay.example.com {
    reverse_proxy 127.0.0.1:47822 {
        flush_interval -1
    }
}
```

Caddy 2 原生支持 HTTP/1.1 WebSocket 与协议 Upgrade（同时覆盖 `/api/v1/host/control/ws` 和 `iroh-relay` 的 `/relay`、`/generate_204`、`/ping`），执行 `sudo systemctl reload caddy` 即可生效。

### 方案 B：Nginx（含完整 WebSocket 与 `iroh-relay` Upgrade 透传）

编辑 `/etc/nginx/conf.d/remoters.conf`：

```nginx
map $http_upgrade $connection_upgrade {
    default upgrade;
    ''      close;
}

# 1. 控制面：HTTP API + Web 控制台 + 主机控制 WebSocket
server {
    listen 80;
    listen [::]:80;
    server_name remote.example.com;
    return 301 https://$host$request_uri;
}

server {
    listen 443 ssl http2;
    listen [::]:443 ssl http2;
    server_name remote.example.com;

    ssl_certificate     /etc/letsencrypt/live/remote.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/remote.example.com/privkey.pem;
    ssl_protocols       TLSv1.2 TLSv1.3;

    client_max_body_size 2m;

    # 主机远程控制 WebSocket 长连接（服务端每 25s 心跳 Ping，75s 空闲超时）
    location = /api/v1/host/control/ws {
        proxy_pass http://127.0.0.1:8787;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
        proxy_buffering off;
    }

    # REST API 与内嵌 Web 控制台 / PWA
    location / {
        proxy_pass http://127.0.0.1:8787;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_read_timeout 60s;
    }
}

# 2. 中继面：内嵌 iroh-relay（/relay Upgrade + /generate_204 + /ping）
server {
    listen 80;
    listen [::]:80;
    server_name relay.example.com;
    return 301 https://$host$request_uri;
}

server {
    listen 443 ssl http2;
    listen [::]:443 ssl http2;
    server_name relay.example.com;

    ssl_certificate     /etc/letsencrypt/live/relay.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/relay.example.com/privkey.pem;
    ssl_protocols       TLSv1.2 TLSv1.3;

    # iroh-relay 延迟与连通性探针（返回 204 No Content）
    location = /generate_204 {
        proxy_pass http://127.0.0.1:47822;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_buffering off;
        access_log off;
    }

    # iroh-relay WebSocket / HTTP Upgrade 数据转发通道（/relay 及兼容路径）
    location / {
        proxy_pass http://127.0.0.1:47822;
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
        proxy_buffering off;
    }
}
```

校验并重载 Nginx：

```sh
sudo nginx -t && sudo systemctl reload nginx
```

---

## 数据库选型、备份与迁移

### SQLite vs PostgreSQL 对比

| 维度 | SQLite（默认） | PostgreSQL |
| --- | --- | --- |
| 适用场景 | 个人、家庭、小型团队（几十台以内设备） | 中大型团队、高并发写入、集中运维或托管数据库（RDS 等） |
| 连接池与模式 | 自动启用 **WAL 模式**、`foreign_keys=ON`、`busy_timeout=5s`，最大 8 连接 | 最大 16 连接，支持 `sslmode=require`（rustls-ring-webpki） |
| 运维复杂度 | 零依赖，单文件存储 | 需独立维护 PostgreSQL 实例 |
| 配置示例 | `/data/remoters-server.db` 或 `sqlite:///data/remoters-server.db` | `postgres://remoters:change-me-strong-password@db.internal:5432/remoters?sslmode=require` |

`remoters-server` 在每次启动时自动执行幂等建表与增量列迁移（`users`、`sessions`、`devices`、`registration_invites`、`device_shares`、`guest_invites`、`guest_tokens`、`audit_logs`），无需手动跑 SQL 迁移脚本。

### SQLite 在线热备份（WAL 安全方式）

由于 SQLite 处于 WAL 模式，**切勿在服务运行时直接 `cp remoters-server.db`**（可能遗漏 `-wal` 中的未落盘事务导致副本损坏）。请使用 `sqlite3` 的 `.backup` 命令执行一致性热备份：

```sh
# 裸机部署示例
mkdir -p /var/backups/remoters
sqlite3 /var/lib/remoters/remoters-server.db \
  ".backup '/var/backups/remoters/remoters-$(date +%F-%H%M%S).db'"

# Docker 部署示例（宿主机安装 sqlite3 时直接操作持久化目录）
sqlite3 ./data/remoters-server.db \
  ".backup './backups/remoters-$(date +%F-%H%M%S).db'"
```

若宿主机未安装 `sqlite3`，请先短暂停服再同时拷贝 `.db`、`.db-wal`、`.db-shm` 三个文件：

```sh
docker compose stop remoters-server
tar -czf "remoters-data-$(date +%F).tar.gz" ./data
docker compose start remoters-server
```

### PostgreSQL 备份与恢复

```sh
# 逻辑备份（自定义压缩格式）
pg_dump -Fc -h db.internal -U remoters -d remoters -f "remoters-$(date +%F).dump"

# 恢复到空库
pg_restore -h db.internal -U remoters -d remoters --clean --if-exists "remoters-2026-01-01.dump"
```

### 从 SQLite 迁移到 PostgreSQL

1. **备份并停服**：按上文使用 `.backup` 导出当前 SQLite 快照后停止旧服务端。
2. **初始化目标 PostgreSQL 库结构**：创建空数据库 `remoters`，将 `REMOTERS_DATABASE_URL` 指向 PostgreSQL 并短暂启动 `remoters-server` 让其自动创建全部表与索引，随后停止服务。
3. **数据迁移**：
   - **轻量方案**（设备不多时推荐）：直接在新库重新注册首位管理员账号并让各被控端重新登录上报心跳即可（设备记录与配对状态自动重建）。
   - **保留历史账号/共享/审计方案**：使用 `pgloader` 或按外键顺序导出导入表数据（顺序：`users` → `sessions` → `devices` → `registration_invites` → `device_shares` → `guest_invites` → `guest_tokens` → `audit_logs`），注意将 SQLite 的布尔整型 `0`/`1` 转为 PostgreSQL `FALSE`/`TRUE`。
4. **验证切换**：启动指向 PostgreSQL 的 `remoters-server`，验证登录、设备列表、2FA 与审计日志无误后再归档旧 SQLite 文件。

---

## 公网安全加固清单

公网暴露前，请逐项核对以下清单：

- [ ] **收紧注册策略**：首位管理员账号注册完成后，立即将 `REMOTERS_REGISTRATION_MODE` 切换为 `invite` 或 `closed`，严禁公网长期保持 `open`。
- [ ] **启用 2FA（TOTP 二维码）**：管理员及所有高权限账号在 Web 控制台或桌面端启用 2FA（`/api/v1/auth/2fa/setup` 生成密钥与二维码 → 认证器扫码 → `/api/v1/auth/2fa/enable` 校验开启），并定期在会话列表中吊销不再使用的登录设备（`GET /api/v1/auth/sessions`、`DELETE /api/v1/auth/sessions/{id}`）。
- [ ] **强制全链路 TLS**：将控制面（`8787`）与内嵌 `iroh-relay`（`47822`）全部置于 Caddy / Nginx HTTPS 反向代理之后，服务端仅监听 `127.0.0.1`（或内网地址），禁止公网明文传输 Bearer Token 与密码。
- [ ] **严禁开启匿名 WebRTC 代理**：确认未配置 `--allow-anonymous-webrtc-proxy` 且 `REMOTERS_ALLOW_ANONYMOUS_WEBRTC_PROXY=false`（默认即为 `false`）。即使内置 SSRF 防护仅放行私有/VPN IPv4 与已授权设备端口，公网也绝不应关闭鉴权。
- [ ] **共享权限最小化与主机审批**：
  - 将设备共享给其他账号或发放访客链接时，优先选择 `view_only`（仅观看）、按需关闭文件传输权限并设置过期时间；
  - 对重要主机开启 **连接需主机审批**（`require_approval`），非所有者连接必须经本机弹窗同意（单次审批授权 120 秒内有效）；
  - 定期通过 Web 控制台或 `GET /api/v1/audit` 审计登录、远程指令、WoL、共享及连接记录。
- [ ] **最小防火墙端口**：
  - 使用反代时，公网防火墙仅放行 `80/TCP`（证书校验与 HTTPS 跳转）和 `443/TCP`（控制面 + `iroh-relay`）；
  - 关闭宿主机公网对 `8787/TCP`、`47822/TCP`、`5432/TCP`（PostgreSQL）的直接访问；
  - 如使用内网/VPN 直连，被控端仅在私网/VPN 接口放行 `47821/UDP`。
- [ ] **配置文件与数据目录权限**：包含数据库密码的环境文件（如 `/etc/remoters/server.env`）权限设为 `0640` / `0600`，避免非特权用户读取；定期异地保存数据库备份。

---

## 验证与排障命令

### 1. 健康检查（`/health`）

```sh
curl -fsS https://remote.example.com/health
```

正常输出示例：

```json
{
  "status": "ok",
  "version": "0.2.0",
  "registration_mode": "invite",
  "relay_enabled": true
}
```

确认：
- `registration_mode` 已为 `invite` 或 `closed`（非 `open`）；
- `relay_enabled` 为 `true`（启用了中继时）。

### 2. 中继发现接口（`/api/v1/relay/info`）

```sh
curl -fsS https://remote.example.com/api/v1/relay/info
```

正常输出示例：

```json
{
  "enabled": true,
  "mode": "iroh",
  "relay_addr": "https://relay.example.com",
  "iroh_relay_url": "https://relay.example.com"
}
```

> 若 `iroh_relay_url` 显示 `http://0.0.0.0:47822` 或 `http://127.0.0.1:47822`，说明尚未设置 `REMOTERS_IROH_RELAY_URL` 或 `REMOTERS_PUBLIC_HOST`，远端客户端将无法连接中继！

### 3. `iroh-relay` 连通性与 Upgrade 验证

```sh
# 1）延迟探针（期望返回 HTTP 204 No Content）
curl -i https://relay.example.com/generate_204

# 2）检查 /relay 是否可正常透传 Upgrade（不应被反代拦截为 404/502）
curl -i --http1.1 \
  -H "Connection: Upgrade" \
  -H "Upgrade: websocket" \
  -H "Sec-WebSocket-Version: 13" \
  -H "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==" \
  https://relay.example.com/relay
```

### 4. 主机控制通道 WebSocket 验证

```sh
# 未携带 Token 时应返回 401（说明路径已正确到达 remoters-server，而非被反代拦截为 404/502）
curl -i --http1.1 "https://remote.example.com/api/v1/host/control/ws?device_id=test-device"
```

### 5. 常见故障速查

| 现象 | 常见原因 | 解决方法 |
| --- | --- | --- |
| 首次部署注册第一个账号报 `403: A registration invite code is required.` | 直接以 `invite` 模式启动了空白数据库 | 临时改为 `REMOTERS_REGISTRATION_MODE=open` 启动，注册完首位 `admin` 后立刻切回 `invite` 并重启。 |
| 跨网客户端无法走中继连接 | `/api/v1/relay/info` 返回 `http://0.0.0.0:47822`，或反代未透传 `/relay` Upgrade | 配置 `REMOTERS_IROH_RELAY_URL=https://relay.example.com`；检查 Nginx 是否设置 `proxy_http_version 1.1`、`Upgrade`、`Connection` 与 `proxy_buffering off`。 |
| 主机在控制中心反复掉线/重连 | 反向代理 `proxy_read_timeout` 过短或未放行 WebSocket | 为 `/api/v1/host/control/ws` 配置 `proxy_read_timeout 3600s` 并关闭 `proxy_buffering`。 |
| Docker 启动报 `Could not open SQLite database at /data/remoters-server.db` | 宿主机 `./data` 属主为 `root`，容器内 `remoters` 用户无写权限 | 在宿主机执行 `mkdir -p data && chmod 777 data`（或 `chown` 给容器内 `remoters` 对应 UID），或改用 Docker Named Volume。 |
| 浏览器 WebRTC 代理返回 `401 Unauthorized` | 默认开启鉴权保护（`allow_anonymous_webrtc_proxy=false`） | 在 Web 控制台登录账号或使用有效访客链接，**不要**在公网开启匿名代理。 |
| 连接 PostgreSQL 报 TLS 证书错误 | 数据库使用自签名证书或未指定 `sslmode` | 为 PostgreSQL 配置受信任证书或在连接串中明确配置合适的 `sslmode` 参数。 |
