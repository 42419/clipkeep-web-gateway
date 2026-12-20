# clipkeep-gateway

ClipKeep 网页版网关。把 DTK 的解析能力、Flutter web 的静态页面和浏览器下载，收敛到**一个静态链接的二进制**里。

## 它做什么

| 端点 | 行为 |
|---|---|
| `POST /api/session` | 用 `SITE_TOKEN` 换一张签名 cookie（`{token}`） |
| `GET /api/session` | 查看当前是否已登录 |
| `DELETE /api/session` | 清 cookie |
| `POST /api/parse` | 透传 DTK `/api/v1/parse`，注入 `X-API-Key`，`wait=20` 超时自动补轮询；最终结果已清洗并按画质/码率排序 |
| `GET /api/tasks/{id}` | 透传任务查询；拿到最终内容时同样清洗、排序 |
| `POST /api/shortcut/parse` | 给快捷指令的同款解析入口：用独立的 `X-ClipKeep-Token` 鉴权，不要求浏览器 cookie；不返回 `raw` |
| `GET /api/shortcut/tasks/{id}` | 给快捷指令的任务查询入口：同一独立 token 鉴权；不返回 `raw` |
| `GET /dl?u=<直链>&n=<文件名>` | 默认服务端流式中转（透传 Range）；`p=0` 时改为 302 跳 CDN |
| `GET /img?u=<图片直链>` | 同源图片中转，网页端显示封面、头像用；内联返回，上限 8 MB，不跟随重定向 |
| `POST /api/bundle` | 把一批直链下载到临时目录压成 zip，返回 `{token, saved, skipped}` |
| `GET /api/bundle/{token}?n=<包名>` | 取走打好的 zip；取过即删 |
| `GET /healthz` | 存活检查 |
| `GET /*` | Flutter web 静态产物，找不到回 `index.html` |

**不做**：用户体系、数据库、转码、落盘、任务队列。

透传 DTK 的 `{success, data}` envelope 是刻意的：Flutter 侧现成的 `dtk_mapper` 不用改一行。

解析拿到最终内容后，`/api/parse` 与 `/api/tasks/{id}` 都会统一加工：剔除水印流，再把 `data.media.streams` 按观看画质从高到低排列；同一画质内码率从高到低，完全相同则保持上游原顺序。画质档位与界面标签一致：短边 ≥ 2160 为 `4K`，≥ 1440 为 `2K`，其余按短边 `{短边}P`；缺失分辨率或码率的异常流仍保留，但排在同档已知值之后。

快捷指令走 `/api/shortcut/*`，复用同一套校验、限流、解析、排序，但不要求先输网页口令换 cookie；它用独立环境变量 `SHORTCUT_TOKEN`，请求时放在 `X-ClipKeep-Token` 头里。`SHORTCUT_TOKEN` 留空时这两条路由整体返回 404；填了则至少 16 个字符。快捷指令响应不包含平台原始 `raw` 数据，避免把数百 KB 的无用内容传给手机。

## 部署（不需要装 Rust）

Release 直接给可执行文件，按机器架构选：

| 文件 | 适用 |
|---|---|
| `clipkeep-gateway-x86_64-linux` | 常见 x86_64 服务器（阿里云 ECS 默认） |
| `clipkeep-gateway-aarch64-linux` | ARM64（部分轻量应用服务器、Ampere） |

两者都是 **musl 静态链接**，不依赖系统 glibc 和任何运行时，`ldd` 会提示不是动态可执行文件。

### 1. 下载二进制

```bash
arch=$(uname -m)          # x86_64 或 aarch64
sudo mkdir -p /opt/clipkeep-gateway/static
cd /opt/clipkeep-gateway

sudo curl -L -o clipkeep-gateway \
  https://github.com/42419/clipkeep-web-gateway/releases/download/v0.1.1/clipkeep-gateway-${arch}-linux
# 国内慢就换 CNB 源：
# https://cnb.cool/yunfeiii/clipkeep-web-gateway/-/releases/download/v0.1.1/clipkeep-gateway-${arch}-linux

sudo chmod +x clipkeep-gateway
```

### 2. 写 `.env`

下面这份是完整配置，只有 `DTK_BASE`、`DTK_API_KEY`、`SITE_TOKEN` 三个值需要改：

```bash
sudo tee /opt/clipkeep-gateway/.env >/dev/null <<'EOF'
# 监听地址；放在 nginx 后面就改成 127.0.0.1:8080
BIND=0.0.0.0:8443
# DTK 地址，即 frps 在本机映射的端口
DTK_BASE=http://127.0.0.1:58000
# DTK 的 API Key
DTK_API_KEY=
# 前端访问口令，至少 8 位；用 openssl rand -base64 24 生成
SITE_TOKEN=
# 可选：快捷指令独立令牌，至少 16 位；留空关闭 /api/shortcut/*
SHORTCUT_TOKEN=
# Flutter web 产物目录
STATIC_DIR=./static
# 打包下载的临时目录，需要可写（systemd 下配合 ReadWritePaths）
BUNDLE_TMP=./tmp
# proxy = 服务端中转（能下载、文件名可控）；redirect = 302 直连 CDN（会被浏览器内联播放）
DELIVERY=proxy
# 每个 IP 每分钟允许的解析次数，0 = 不限
PARSE_RATE_PER_MIN=20
# 会话有效期，小时
SESSION_TTL_HOURS=720
# 放在 nginx 后面才设 1
TRUST_PROXY=0
# 只有 HTTPS 部署才设 1
COOKIE_SECURE=0
EOF

sudo chmod 600 /opt/clipkeep-gateway/.env
sudo nano /opt/clipkeep-gateway/.env     # 填 DTK_API_KEY 与 SITE_TOKEN
```

### 3. 装 systemd

```bash
sudo useradd -r -s /usr/sbin/nologin clipkeep
sudo chown -R clipkeep:clipkeep /opt/clipkeep-gateway
# .env 交回 root：systemd 以 root 读取后注入环境变量，服务进程自己看不到文件内容。
sudo chown root:root /opt/clipkeep-gateway/.env
sudo chmod 600 /opt/clipkeep-gateway/.env
sudo chmod 755 /opt/clipkeep-gateway /opt/clipkeep-gateway/static
# 打包下载的临时目录，服务进程要能写
sudo mkdir -p /opt/clipkeep-gateway/tmp
sudo chown clipkeep:clipkeep /opt/clipkeep-gateway/tmp
sudo chmod 755 /opt/clipkeep-gateway/tmp
sudo chmod 755 /opt/clipkeep-gateway/clipkeep-gateway

sudo tee /etc/systemd/system/clipkeep-gateway.service >/dev/null <<'EOF'
[Unit]
Description=ClipKeep web gateway
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=clipkeep
Group=clipkeep
WorkingDirectory=/opt/clipkeep-gateway
EnvironmentFile=/opt/clipkeep-gateway/.env
ExecStart=/opt/clipkeep-gateway/clipkeep-gateway
Restart=on-failure
RestartSec=3

NoNewPrivileges=true
PrivateTmp=true
ProtectSystem=strict
ProtectHome=true
# 二进制与静态目录只读；只有打包临时目录可写
ReadOnlyPaths=/opt/clipkeep-gateway
ReadWritePaths=/opt/clipkeep-gateway/tmp
ReadOnlyPaths=/opt/clipkeep-gateway

[Install]
WantedBy=multi-user.target
EOF

sudo systemctl daemon-reload
sudo systemctl enable --now clipkeep-gateway
sudo systemctl status clipkeep-gateway --no-pager
```

### 4. 验证

```bash
curl -s http://127.0.0.1:8443/healthz          # {"ok":true,"version":"0.1.5"}
journalctl -u clipkeep-gateway -n 12 --no-pager  # 首行应是 ClipKeep Gateway v0.1.5
```

启动摘要里「静态目录」要显示「存在」，否则 `/` 会返回 404。

外网访问需要安全组放行 8443。若按下面的 nginx 方案部署，放行的是 nginx 的端口，网关本身只听 loopback。

### 5. 升级二进制

```bash
sudo systemctl stop clipkeep-gateway
sudo curl -L -o /opt/clipkeep-gateway/clipkeep-gateway <新版本地址>
# curl 产物属主是 root，umask 严格时是 600，只 chmod +x 会变成 700，
# clipkeep 用户执行不了。必须先改属主。
sudo chown clipkeep:clipkeep /opt/clipkeep-gateway/clipkeep-gateway
sudo chmod 755 /opt/clipkeep-gateway/clipkeep-gateway
sudo systemctl start clipkeep-gateway
```

验证：

```bash
journalctl -u clipkeep-gateway -n 5 --no-pager   # 首行应是 ClipKeep Gateway vX.Y.Z
curl -s http://127.0.0.1:8080/healthz            # nginx 方案：网关在 8080
curl -s http://127.0.0.1:8443/healthz            # 直接对外方案
```

### 想直接拿仓库里的文件

```bash
git clone https://github.com/42419/clipkeep-web-gateway.git
# 里面有 .env.example、deploy/clipkeep-gateway.service、README
```

## 本地跑

```bash
set -a; . ./.env; set +a     # 程序只读环境变量，不解析 .env
cargo run --release
```

静态目录默认 `./static`，把 `flutter build web` 的产物放进去即可。

## 两种部署拓扑

| 方案 | 适用 | 代价 |
|---|---|---|
| A. 直接对外 | 内网、临时验证 | 无 TLS，访问口令明文过网 |
| B. nginx 反代 | 公网生产 | 多一层配置，但网关只听 loopback |

**B 方案必需的三个环境变量**：

```ini
BIND=127.0.0.1:8080
TRUST_PROXY=1
COOKIE_SECURE=1
```

nginx 最小配置：

```nginx
server {
    listen 8443 ssl;
    server_name <IP>;

    ssl_certificate     /etc/letsencrypt/live/<IP>/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/<IP>/privkey.pem;

    root /opt/clipkeep-gateway/static;
    index index.html;

    # 探针不在 /api/ 下，必须精确匹配，否则被 try_files 兜底成 index.html
    location = /healthz { proxy_pass http://127.0.0.1:8080; }

    location /api/ {
        proxy_pass http://127.0.0.1:8080;
        proxy_set_header Host              $host;
        proxy_set_header X-Real-IP         $remote_addr;
        proxy_set_header X-Forwarded-For   $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto https;
    }

    location /dl {
        proxy_pass http://127.0.0.1:8080;
        proxy_buffering         off;   # 不关会把整段视频缓冲到磁盘
        proxy_request_buffering off;
        proxy_read_timeout      300s;
        proxy_set_header X-Forwarded-For   $proxy_add_x_forwarded_for;
    }

    # 网页端封面、头像的同源中转。图片很小，保持默认缓冲即可。
    location /img {
        proxy_pass http://127.0.0.1:8080;
        proxy_set_header Host              $host;
        proxy_set_header X-Real-IP         $remote_addr;
        proxy_set_header X-Forwarded-For   $proxy_add_x_forwarded_for;
    }

    location / { try_files $uri $uri/ /index.html; }
}
```

`proxy_pass` 后面**不能带斜杠**：`http://127.0.0.1:8080/` 会把 `/api/parse` 改写成 `/parse`，直接 404。

**网关新增任何路由，都要同步在 nginx 里加一条 `location`。** 没加的路径会落到最后的
`location /`，被 `try_files` 兜底成 `index.html`，表现为「请求返回了首页」而不是 404。
典型症状：升级到 v0.1.11 后网页端封面、头像全是占位图，直接打开 `/img?u=...` 看到的是首页，
原因就是少了上面的 `location /img`。排查时先 `curl -s https://<IP>:8443/healthz`
确认版本，再直接访问目标路径，看返回的是网关的 JSON 还是 `index.html`。

监听的是 8443 而不是 443：手动输入 `https://<IP>/...` 不带端口会走 443，没有服务在听，
表现为 `ERR_TIMED_OUT`。测试链接要写成 `https://<IP>:8443/...`。

对方打到 TLS 端口上会出现 `400 Bad Request: The plain HTTP request was sent to HTTPS port`，加一条接管：

```nginx
error_page 497 =301 https://$host:$server_port$request_uri;
```

`/api/shortcut/parse` 与 `/api/shortcut/tasks/{id}` 位于已有的 `/api/` 前缀下，现有 nginx 的 `location /api/` 已经会转发到网关，不需要为快捷指令再加 `location`。网关继续只监听 `127.0.0.1:8080`，公网只暴露 nginx 的 HTTPS 端口；快捷指令用 `X-ClipKeep-Token: <SHORTCUT_TOKEN>` 请求头即可。不要把 `SHORTCUT_TOKEN` 放 URL 查询串，也不要直接暴露网关端口。

证书方面，Let's Encrypt 自 2026-01-15 起支持纯 IP 证书，不需要域名和备案，有效期 6 天：

```bash
certbot certonly --preferred-profile shortlived \
  --webroot -w /var/www/acme --ip-address <IP> \
  --deploy-hook "systemctl reload nginx"
```

`certbot renew` 也必须带 `--preferred-profile shortlived`，漏了会静默续期失败。

## 下载模式怎么选

| `DELIVERY` | 浏览器行为 | 带宽 | 文件名 |
|---|---|---|---|
| `proxy`（默认） | 直接落文件 | 过一遍服务器 | 可控 |
| `redirect` | `video/mp4` 被内联播放，**不触发下载** | 零 | 丢失 |

`redirect` 只在「想在网页里预览」时有用。浏览器对顶层导航到 `video/mp4` 的响应一律内联播放，
`Content-Disposition` 管不到跨域 302 之后的响应，`<a download>` 也只对同源生效。

单次请求可以用 `?p=0` 临时切成 redirect，`?p=1` 强制中转。

## 抖音链接为什么要用 play 接口

DTK 返回的每条流有三条 URL：两条 `douyinvod.com` 直链、一条 `www.douyin.com/aweme/v1/play?...`。

实测（2026-11-13）：

| 请求 | 结果 |
|---|---|
| `douyinvod` 直链，任意 Referer/UA | **403**（签名一次性/会过期） |
| `aweme/v1/play` 接口 | **302 → 新的 `douyinvod` 地址** |
| 跟随得到的新地址，含无 Referer | **206 + video/mp4** |

`play` 本质是换票接口，前端必须把它交给 `/dl`，而不是 `media.video.url`。gateway 不参与选链接。

## 安全边界

- `X-API-Key` 永不下发前端，只存在于网关进程内存
- `SHORTCUT_TOKEN` 是快捷指令专用凭证，与 `SITE_TOKEN`、`DTK_API_KEY` 相互独立；只在请求头传递，比较使用常数时间实现；留空时快捷指令路由关闭
- `/dl` 与 `/img` 只放行 `ALLOWED_HOSTS` 里的域名，防止变成开放代理
- `/img` 不跟随重定向：跟随的话 302 的目标不受白名单约束，上游跳到内网地址服务端就会照着去拉
- `/img` 只回图片：上游类型不是图片、文件头也认不出时直接报错，不放行 HTML 防盗链页；单张上限 8 MB
- `/dl`、`/img` 与 `/api/parse` 共用会话 cookie，链接本身不可分享（要分享得另做签名 URL）
- 解析接口按 IP 限流（`PARSE_RATE_PER_MIN`）
- 会话 cookie 是 HMAC 签名 + 过期时间，无需服务端状态

## 发版流程

1. 在 `CHANGELOG.md` 补 `## [vX.Y.Z] - YYYY-MM-DD` 段落（**缺了 CI 会在 notes 阶段失败**）
2. 同步 `Cargo.toml` 的 `version`
3. `git tag -a vX.Y.Z -m "..." && git push origin vX.Y.Z && git push cnb vX.Y.Z`

本地预览某个版本的说明：

```bash
bash scripts/extract_changelog.sh v0.1.1
```

## CI

两个平台各有一条流水线，产物完全一致：

| 平台 | 配置 | 产物 |
|---|---|---|
| GitHub（`origin`） | `.github/workflows/release.yml` | `clipkeep-gateway-{x86_64,aarch64}-linux` + `SHA256SUMS` |
| CNB（`cnb`） | `.cnb.yml` | 同上 |

- GitHub 用 `cross` 并行编两个 musl target，quality job 先跑 fmt / clippy / test
- CNB 用 `scripts/build-release.sh`：x86_64 走系统 `musl-tools`，aarch64 临时拉 musl.cc 交叉工具链
- 两边都只认 `v*` tag，Release 说明从 `CHANGELOG.md` 截取
