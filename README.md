<div align="center">
  <img src="apps/desktop/icons/128x128.png" width="80" height="80" alt="AgentLink">
  <h1>AgentLink</h1>
  <p>让你或你的 AI 助手，在对方授权后操作另一台电脑上的项目。</p>
  <p><a href="https://dev.wiblog.cn/">官网</a> · <a href="https://github.com/weimin96/agent-link/releases">发行下载</a> · <a href="./LICENSE">MIT</a></p>
</div>

## 能做什么

- **文件**：浏览对方授权的工作目录，双向传输文件；传输中断后可从已确认的进度续传。
- **终端**：在对方允许的会话里执行命令、查看输出。目标端可以暂停操作或断开连接。
- **网络转发**：连接后申请访问指定服务，支持 TCP 转发、认证 SOCKS5 和浏览器代理。认证 SOCKS5 可申请私有 IPv4 网段（如 `192.168.1.0/24:443`），仅限对方确认的网段及指定 TCP 端口。
- **浏览器与桌面**：通过可选插件操作受管浏览器或对方选定的窗口。
- **AI 接入**：桌面版随附 CLI、MCP 服务和 Skill，可在终端或 MCP 客户端里使用同一条协助会话。

## 开始使用

1. 在电脑上安装桌面版（macOS Apple Silicon 或 Windows x64），Linux 使用命令行版（x64 或 ARM64，无桌面环境）。
2. 在发起端填写对方的 **9 位设备 ID** 和协助码。请通过可信渠道交换协助码，不要把它发给模型。
3. 对方确认设备、工作目录和本次权限后，即可传输文件或使用已授权的工具。结束后，任一方都可以断开连接。

### 命令安装

macOS Apple Silicon / Linux x64 或 ARM64：

```sh
curl -fsSL https://dev.wiblog.cn/install.sh | bash
```

Windows x64（PowerShell）：

```powershell
irm https://dev.wiblog.cn/install.ps1 | iex
```

所有安装与更新制品均来自 [GitHub Releases](https://github.com/weimin96/agent-link/releases)，直连失败时安装脚本尝试备用镜像，并强制检查官网发布的 SHA-256。Linux 包包含 `agentlink`、`agentlink-mcp` 和 Skill，不需要桌面环境。Linux 更新同样运行安装命令；使用 `agentlink --help` 查看可用操作。

### 连接 AI 客户端

安装后在新终端运行 `agentlink --version`。macOS 请先将应用放入「应用程序」并打开一次；Windows 安装器只修改当前用户的 PATH。已有 npm 命令不会被覆盖。找不到命令时，可在 **AI 接入 → 内置 CLI 工具 → 完整路径** 复制备用命令。

在桌面版 **AI 接入 → MCP 接入** 选择客户端，复制生成的配置。桌面安装包仅附带 `agentlink` 和 `agentlink-mcp`；配置会使用它们的本机完整路径，无需另行下载。

采用 JSON 配置的客户端，结构如下（将路径替换为应用显示的实际路径）：

```json
{
  "mcpServers": {
    "agentlink": {
      "command": "/absolute/path/to/agentlink-mcp"
    }
  }
}
```

需要 Skill 时，在同一页面点 **安装 Skill**，或先阅读[随包提供的使用说明](apps/desktop/resources/skills/agentlink/SKILL.md)。连接与权限仍由设备使用者确认。

## 从源码运行

需要 Rust（版本见 [rust-toolchain.toml](rust-toolchain.toml)）、Node.js 24 和 `frontend/package.json` 指定的 pnpm 版本。桌面开发还需安装 [Tauri 的系统依赖](https://v2.tauri.app/start/prerequisites/)。

```sh
git clone https://github.com/weimin96/agent-link.git
cd agent-link
pnpm --dir frontend install --frozen-lockfile
```

本地开发时，先在一个终端启动前端，再在另一个终端启动桌面窗口：

```sh
pnpm --dir frontend dev
```

```sh
cargo run --locked -p agentlink-desktop
```

只开发 CLI 或 MCP 不需要启动前端：

```sh
cargo run --locked -p agentlink-cli --bin agentlink -- --help
cargo build --locked -p agentlink-cli --bin agentlink-mcp
```

### 检查与测试

```sh
pnpm --dir frontend lint
pnpm --dir frontend test
pnpm --dir frontend build

cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
python3 scripts/check-application-boundary.py
cargo test --workspace --locked
```

## 许可证

AgentLink 客户端代码采用 [MIT 许可证](LICENSE)。依赖与可选插件沿用各自的许可证，见[第三方声明](THIRD-PARTY-NOTICES)。
