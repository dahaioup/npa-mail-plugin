# npa-mail —— NPA 邮箱插件

给 NPA 用的邮箱能力插件：IMAP 收信、SMTP 发信、多账号管理、浏览器 Web UI、系统通知提醒新邮件。
纯 Rust 实现（`lettre` + `async-imap` + `axum` + `rusqlite` + `rustls`），零 CGO、零系统 OpenSSL 依赖，
安装包（`tar.gz`）约 2.6 MB，解压后的可执行文件约 5 MB。

## 它是什么

一个标准的 NPA 插件（形态参照 `npa-image`）：插件 id 是 `npa-mail`，槽位名 `mail`，
HTTP / MCP 端口 `56756`。

- **stdio JSON-RPC**：NPA 用它握手、下发参数、探活（`plugin.initialize` / `plugin.health` / `plugin.settings.*`）。
- **本地 HTTP / MCP 端点**：默认 `127.0.0.1:56756`，NPA 把它代理到 `/plugins/mail/mcp`，Agent 通过它调工具。
- **Web UI**：同一个端口上挂了一套浏览器界面，直接在浏览器里管账号、看信、发信。

插件不启用 TLS：端点只监听回环，跨机访问一律走 NPA 自己的通道。

## 功能

- **收发邮件**：IMAP 拉信（收件箱 / 全部邮件 / 已发送 / 草稿 / 垃圾邮件等标准文件夹）、SMTP 发信（带附件）。
- **多账号管理**：同时配多个邮箱账号，逐个拉取、逐个发信。账号配置存 `~/.npa/mail/accounts.json`，
  密码用 AES-256-GCM 加密存 `~/.npa/mail/secrets.enc`（密钥文件 `~/.npa/mail/mail.key`，权限 0600），
  邮件缓存存 `~/.npa/mail/cache.sqlite3`；网页和接口都拿不到明文密码。
- **Web UI**：浏览器打开 `http://127.0.0.1:56756/` 就能看信列表、读信、搜信、写信、管账号，不用碰命令行。
- **系统通知**：新邮件到达时弹系统通知（Linux D-Bus / macOS / Windows toast），点通知直接跳到 Web UI 对应的那封邮件。

## 工具

core 代理插件 MCP 时会自动加插件 ID 前缀，实际调用的全名是 `npa-mail.<工具名>`；
注册表里登记的能力是 `mail.<工具名>`：

| 能力 | 作用 |
| --- | --- |
| `mail.list_accounts` | 列出已配置的邮箱账号 |
| `mail.folders` | 列出某个账号的邮件文件夹 |
| `mail.list_messages` | 列出某个文件夹里的邮件（分页） |
| `mail.get_message` | 取一封邮件的完整内容（含正文、附件信息） |
| `mail.search` | 按关键字 / 发件人 / 主题搜索邮件 |
| `mail.send` | 发一封邮件（支持抄送） |
| `mail.sync` | 拉取并同步某个账号的新邮件 |
| `mail.mark` | 把邮件标记为已读 / 未读 |

工具参数与返回值的 schema 见 `src/tools.rs`，或启动后调 `tools/list` 自取。

## 安装

1. 从 [Releases](https://github.com/dahaioup/npa-mail-plugin/releases) 下载对应平台的包：

   | 平台 | 架构 | 文件 |
   | --- | --- | --- |
   | Linux | amd64 | `npa-plugin-mail_linux_amd64.tar.gz` |
   | Linux | arm64 | `npa-plugin-mail_linux_arm64.tar.gz` |
   | Windows | amd64 | `npa-plugin-mail_windows_amd64.tar.gz` |
   | macOS | amd64 | `npa-plugin-mail_darwin_amd64.tar.gz` |
   | macOS | arm64 | `npa-plugin-mail_darwin_arm64.tar.gz` |

2. 校验下载的包（每个包旁边都有单独的 `.sha256` 文件，Release 里还有一份汇总的 `SHA256SUMS`）：

   ```bash
   sha256sum -c npa-plugin-mail_linux_amd64.tar.gz.sha256
   ```

3. 解压到 NPA 的插件目录 `plugins/mail/`：

   ```bash
   mkdir -p <NPA_HOME>/plugins/mail
   tar -xzf npa-plugin-mail_linux_amd64.tar.gz -C <NPA_HOME>/plugins/mail
   ```

   解压后目录里是这样（可执行文件的名字不能改）：

   ```
   plugins/mail/
   ├── npa-mail-linux-amd64      # 可执行文件
   ├── LICENSE
   ├── LICENSE-APACHE
   └── README.md
   ```

NPA core 启动时会扫描 `plugins/` 下的各个插件目录，并按 `npa-mail-*` 前缀找可执行文件
（所以包里的可执行文件叫 `npa-mail-linux-amd64`、`npa-mail-windows-amd64.exe`，
而不是 `npa-plugin-mail_linux_amd64` 这种包名）。Windows 平台会自动补 `.exe`。

Linux 包是 **musl 静态链接**：目标机不用装 glibc、不用装任何 `.so`，一个 tar.gz 拷过去就能跑
（麒麟 V10 / UOS 20 这类国产系统同样直接跑）。

## 使用

1. 浏览器打开 `http://127.0.0.1:56756/`（由 NPA 启动插件时自动监听）。
2. 点「添加账号」，填：邮箱地址、IMAP 服务器、IMAP 端口、TLS 方式、用户名、密码。
   - IMAP 默认填 `993` + `implicit`（隐式 TLS）；`143` 一般是 `starttls`。
   - SMTP 默认填 `465` + `implicit`；`587` 一般是 `starttls`。
   - **密码栏填 IMAP/SMTP 的客户端授权码**（很多企业邮箱只认授权码，不认网页登录密码）。
   - 如果服务器证书上的域名和你填的连接域名不一致（例如证书是 `*.mail.example.net`、你填的是
     `imap.example.com`），在「IMAP 证书名 / SMTP 证书名」里填证书上的域名，否则 TLS 校验会失败。
3. 账号配好后点「同步」拉信；新邮件会弹系统通知，点通知直接跳到对应的那封邮件。
4. 写信在页面右侧的写信框里，填收件人/抄送/主题/正文，可带 HTML 正文。

命令行也能配账号、查连通性：

```bash
npa-mail probe          # 用已保存的账号测 IMAP/SMTP 连通性
```

## 开发

```bash
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release
cargo run -- serve     # 只起 Web UI + MCP 端点（127.0.0.1:56756）
cargo run -- selftest  # 离线自检：不连外网，跑本地逻辑
cargo run -- probe     # 连通性检查：账号的 IMAP/SMTP 能不能连上（不收发）
```

`selftest` 完全离线，不碰任何邮箱服务器，用来在 CI 里做冒烟验证。

## 系统通知与「点击跳转」

新邮件到达时弹系统通知，点通知直接打开插件页面里对应的那封邮件
（深链形如 `http://127.0.0.1:56756/?account=<id>&folder=<folder>&uid=<uid>`）。

### 优先用通用通知服务（推荐）

通知能力已经抽成了独立的通用插件 [npa-notify](https://github.com/dahaioup/npa-notify-plugin)
（槽位 `notify`，端口 56757，带 REST + MCP 接口，别的插件也能用）。
邮箱插件发通知时会先把通知 `POST` 给它：

```bash
curl -X POST http://127.0.0.1:56757/api/notify \
  -H 'Content-Type: application/json' \
  -d '{"title":"新邮件","body":"…","url":"http://127.0.0.1:56756/?uid=1","source":"邮箱"}'
```

通知服务不可达时（比如还没装通知插件），插件会退回自带的本地通知实现，
所以单独装邮箱插件也能收到提醒。

### 三端实现

| 平台 | 通道 | 点击跳转 | 说明 |
| --- | --- | --- | --- |
| Linux | D-Bus `org.freedesktop.Notifications`（notify-rust，纯 Rust 的 zbus，不依赖 libnotify） | 支持 | 通知带「打开」按钮 |
| Windows | WinRT toast（notify-rust） | 支持 | 通知带「打开」按钮；万一系统的激活事件没回到插件进程，通知正文里也会带链接兜底 |
| macOS | `UNUserNotificationCenter` | 支持 | 见下 |

macOS 需要额外说明：新通知接口要求发通知的进程**必须带 bundle id**，命令行进程发不出去；
而且 macOS 26 已经拒收老接口（`Legacy client ... You can't mix modern clients with legacy clients.`）。
所以插件的做法是：

1. 把通知写进队列目录 `~/.npa/mail/notify-queue/`；
2. 拉起 helper `.app`（`~/Applications/NPA Mail Notifier.app`，里面装的就是本插件这份二进制，
   以 `notifier` 子命令启动）——它带 bundle id，能正常显示通知；
3. helper 是真正的 Cocoa 应用（`NSApplicationActivationPolicy::Accessory` + `NSApp.run()`），
   主线程跑事件循环，才能接住系统的激活事件和通知点击回调
   （否则系统等不到 Apple Event 响应，会退回「选择打开方式 / 编辑脚本」的弹窗）；
4. helper 轮询队列，显示通知，等用户点「打开」后打开链接，处理完删掉队列文件。

helper 在第一次发通知时自动安装，也可以手动装：

```bash
npa-mail install-notifier
```

装好后系统会弹一次「是否允许通知」，**必须点「允许」**，否则通知不会显示
（系统设置 → 通知 → 「NPA 邮箱通知」里可以随时改）。
如果 helper 装不上，插件会退回 `osascript` 发通知：能送达，但没有点击回调。

> 装了通知插件的话，授权的是通知插件自己的 helper
> （`~/Applications/NPA Notify.app`，bundle id `com.npa.notify`），
> 邮箱插件的本地 helper 就用不上了。

## 目录结构

```
.
├── Cargo.toml                  # 包信息与依赖（二进制名 npa-mail）
├── Cargo.lock                  # 锁版本，提交进仓（二进制项目）
├── LICENSE                     # MIT 全文
├── LICENSE-APACHE              # Apache-2.0 全文
├── README.md
├── registry-entry.example.json # 插件注册表条目样例
├── assets/                     # 图标等静态资源
├── src/
│   ├── main.rs                 # 子命令入口：plugin / serve / selftest / probe / install-notifier
│   ├── app.rs                  # 全局状态、参数、事件广播
│   ├── config.rs               # 账号 / 服务器配置、路径
│   ├── crypto.rs               # 凭据 AES-256-GCM 加密
│   ├── imap.rs / smtp.rs       # IMAP 收信 / SMTP 发信
│   ├── mime.rs                 # MIME 解析、构造、HTML 净化
│   ├── store.rs                # 本地 SQLite 缓存
│   ├── service.rs              # 业务层（Web API 与 MCP 共用）
│   ├── sync.rs                 # 后台轮询同步
│   ├── tools.rs                # MCP 工具集
│   ├── mcp.rs                  # MCP 端点（Streamable HTTP）
│   ├── web.rs                  # Web UI + REST API + SSE
│   ├── notify/                 # 系统通知（Linux/Windows 与 macOS helper 两套）
│   ├── pluginrpc.rs            # NPA stdio 协议层
│   └── selftest.rs             # 离线自检
└── .github/workflows/build.yml # CI：5 平台构建 + 体积门禁 + 校验和 + Release
```

## 平台支持矩阵

| 目标 | Rust target | 工具链 | 说明 |
| --- | --- | --- | --- |
| Linux x86_64 | `x86_64-unknown-linux-musl` | cross（Docker） | musl 静态，零依赖 |
| Linux aarch64 | `aarch64-unknown-linux-musl` | cross（Docker） | musl 静态，零依赖 |
| Windows x86_64 | `x86_64-pc-windows-msvc` | 原生 cargo（windows-latest） | MSVC 工具链 |
| macOS x86_64 | `x86_64-apple-darwin` | 原生 cargo（macos-15-intel） | |
| macOS aarch64 | `aarch64-apple-darwin` | 原生 cargo（macos-15） | Apple Silicon |

CI（`.github/workflows/build.yml`）跑三个 job：`build`（矩阵出五个平台的包）、`check`
（`cargo fmt --check` / `cargo clippy --all-targets -- -D warnings` / `cargo test --release` /
`cargo run --release -- selftest`）、`release`（只有推 `v*` tag 时触发，把矩阵产物汇总成 GitHub Release）。

## 体积

当前实测（macOS x86_64，release profile）：

| 项目 | 体积 |
| --- | --- |
| release 二进制（未压缩） | 5,080,944 字节（4.84 MB） |
| `tar.gz` 安装包（含 LICENSE + README） | 约 2.6 MB（2,657,599 字节） |

CI 里带 **5 MiB** 体积门禁：解包后的 `tar.gz` 超过 `5 * 1024 * 1024` 字节就直接 fail，
并打印实际大小。release profile 已经开了 `opt-level = "z"` + LTO + `strip = true`，
再涨就得回头砍依赖。用户给的上限是 10 MB，还有约一倍余量。

## 账号与密码

- **不要把账号密码写进仓库**。别提交 `.env`、别把密码写死在 `src/` 里、别在测试里写真实邮箱。
- **文档与示例同样不许出现真实隐私信息**：真实账号、真实服务器域名、真实证书域名、内网 IP、
  节点 ID、真实邮件内容截图，一律用 `example.com` / `*.mail.example.net` 这类占位符代替。
  仓库里的例子应该是 `imap.example.com:993` + `*.mail.example.net`，不是任何一家真实邮箱。
- 账号配置存 `~/.npa/mail/accounts.json`（明文，只有服务器地址和用户名）。
- 密码单独存 `~/.npa/mail/secrets.enc`：用 AES-256-GCM 加密，密钥在 `~/.npa/mail/mail.key`（权限 0600）。
  这样配置文件被拷走也解不开密码；同机器其它用户读不到密钥文件。
- 提交前确认 `.gitignore` 生效：`target/`、`*.tar.gz`、`dist/`、`.DS_Store` 都在忽略列表里，
  `Cargo.lock` 是**要**提交的（锁依赖版本）。
- 提交前用 `git diff --cached` 再扫一眼有没有漏出去的密钥。
  已经提交过的隐私内容不能靠「再改一次」清掉——要么 `git filter-branch` 重写历史，要么
  删掉仓库重建（本项目踩过这个坑，见提交记录里的 README 净化提交）。

## 许可

MIT OR Apache-2.0（双许可，任选其一）：

- `LICENSE` —— MIT 许可证全文
- `LICENSE-APACHE` —— Apache License 2.0 全文

SPDX 标识：`MIT OR Apache-2.0`，与 `Cargo.toml` 的 `license` 字段一致。
