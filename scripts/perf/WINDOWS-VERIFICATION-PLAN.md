# AgentLink Windows 真机性能与可靠性验收接力计划

> 本文件是交给 Windows 电脑上的 AI 开发助手直接执行的任务。先恢复源码现场、核实真实证据，再按 P0 → P1 → P2 推进。不要重复已经在 macOS 完成的重构。

## 1. 目标、基线与当前状态

- 已完成的客户端性能源码基线：`a3a69d3e0869d1e333f24d05d0d8091ba0fd43c8`。本计划提交本身只追加文档；若 main 继续有业务变更，必须明确实际测试的完整 SHA。
- macOS ARM64 Release 已完成严格证据验收：P01、P02、P03、P05、P06 全部 PASS；App 62.404 MiB，更新归档 28.987 MiB，入口 JS 717.679 kB，首次状态 IPC 平均 366 ms；后台 60 秒状态 IPC 为 0，核心空闲 CPU 达标。
- 591 项前端测试、95 项桌面原生测试（8 项环境专项未执行）、真实本机双端目录及 4/8/16 宽窗传输、文件/网络/任务/终端组合负载回归已通过。其中跨端回环和组合负载属于本机合成验证，不是 Windows 或真实跨网性能基线。
- Windows 的本机 Release 实测、PowerShell 脚本实际运行、ConPTY 真机行为、旧安装升级清理和跨设备真实性能仍需完成。没有执行的数据必须标记 `NOT_EXECUTED`，不要将代码检查、Mac 交叉编译、网页模拟或既有旧版本数据写为真机通过。
- 新版交付只保留 canonical `agentlink.exe`、`agentlink-mcp.exe` 及桌面程序；退役 `devbridge.exe`、`devbridge-mcp.exe` 不再作为兼容入口交付。不要重新新增 shim、硬链接或重复工具。已有用户数据、身份、证书、历史发行制品不在删除范围内。

本轮不继续扩大 UI、权限或协议架构重构，不做 72 小时/8 小时浸泡，不为通过指标降低权限、完整性、取消或隔离标准。若发现真实功能回归，优先最小修复并加能复现原问题的测试。

## 2. 开始前的安全与工作方式

### 2.1 恢复现场

在 Windows 客户端仓库内：

```powershell
git status --short
git branch --show-current
git remote -v
git log -5 --oneline
git fetch origin
git merge-base --is-ancestor a3a69d3 HEAD
```

只有工作区干净、用户确认使用 main 时才 `git pull --ff-only`，否则保留所有现有改动，创建独立 worktree。若安装了 DevSpace Collab，按仓库说明执行 `dsc prime --json`、独立任务、阶段提交及本地集成；不覆盖并行任务，不强制重置或强推。

记录 Windows 版本、x64 架构、CPU/逻辑核、物理内存、WebView2 版本、供电方式与测试时间。验证工具链，而不是假定安装完成：

```powershell
rustc -vV
cargo --version
node --version
pnpm --version
python --version
$PSVersionTable
```

Rust 使用仓库 `rust-toolchain.toml`，本机目标为 `x86_64-pc-windows-msvc`；前端依据 `frontend/package.json` 和锁文件。Visual Studio MSVC 工具链、Windows SDK、WebView2 Runtime 或已授权的 WiUI 依赖缺失时先定位，不随意变更系统环境、全局代理、防火墙、证书或安全策略。

### 2.2 测试隔离与发布边界

- 所有测试使用新建 owner-private synthetic profile、临时目录、回环中继及显式测试授权，避免读写真正的 `.agentlink`、工作目录、系统 Skill 链接或现有远程会话；测试代码不得含真实协助码、密码、Token、私钥、公司数据或客户地址。
- 监听与代理涉及本机回环时仅使用明确批准的合成端点。真实跨网络/双机、安装更新、系统代理、外部插件下载或访问真实机器必须获得所有者单独明确授权。
- 不通过绕过发布脚本的 GitHub-hosted 检查在 Windows 本地打包 NSIS，不伪造环境变量、凭据或签名。用户的正式 Windows 安装包采用 GitHub Actions。不要自行触发 Actions、发布、更新线上或安装到正常使用的应用目录；若需要新的官方候选制品，说明理由与所需一次授权。
- 性能测量可使用已授权的 exact Windows Release 候选，或在仅作性能验证时构建 raw Release 程序（不生成 NSIS 安装器、不发布、不安装）。应先在隔离目录确认桌面资源、CLI/MCP 同来源，明确未签名的测试制品身份。绝不将 debug 程序结果和 Release 指标混为一谈。
- 不读取或复制真实用户资料。进程清理只能针对本次测试确切启动的进程/Job Object、可验证的 WebView2 实例与私有测试目录；异步任务终止后如不能确认归属，报告残留而不是全局杀进程。
- 仅清理自己创建的临时测试制品，保留 Cargo、pnpm 依赖缓存、用户原数据及必要的审查证据。不要提交编译缓存、安装包、环境文件或未经脱敏的日志。

## 3. P0：先消除真正的 Windows 正确性风险

### W01. Windows PowerShell 脚本的语法与本地验收

涉及 `scripts/perf/windows/run.ps1`。上一轮已加入 Win32 双证据、进程身份、测试目录与环境恢复，但 Mac 没有 PowerShell/Windows 运行环境，未执行真实脚本。

1. 在当前 Windows PowerShell 5.1（有 PowerShell 7 时亦验证）解析 AST，不启动应用：

```powershell
$script = (Resolve-Path 'scripts/perf/windows/run.ps1').Path
$tokens = $null
$errors = $null
[System.Management.Automation.Language.Parser]::ParseFile(
  $script, [ref]$tokens, [ref]$errors
) | Out-Null
if ($errors.Count -ne 0) {
  $errors | Format-List
  throw 'Windows perf script parse failed'
}
```

2. 使用合成程序/测试窗口验证进程启动身份与可见性采样；正常前台、隐藏、最小化、隐藏失败、窗口重现、根进程退出和 PID 复用均有独立测试。
3. 同时打开第二个不属于测试的 WebView2 实例；必须证明采样和清理不包含它。验证只通过进程树或精确本次 WebView2 用户数据目录与进程创建时间确认归属。
4. 确认 `HOME`、`USERPROFILE`、`APPDATA`、`LOCALAPPDATA`、`WEBVIEW2_USER_DATA_FOLDER` 以及继承的 AgentLink 环境变量在父进程中还原；测试数据全部落在独立临时目录。失败路径也要还原。
5. 对真实 Windows API/PowerShell 行为存在的问题添加可复现测试后修复，不用硬编码假返回值掩盖失败。

**验收：** 脚本语法、异常分支、双证据采集和隔离恢复真实通过；不能用“拿到 HWND”推断隐藏成功。

### W02. Windows ConPTY / Helper / Job Object 真实验证

源码重点：

- `crates/runtime/src/interactive_pty.rs`
- `crates/runtime/src/windows_terminal.rs`
- `crates/runtime/src/conpty_wire.rs`
- `crates/session-core/src/terminal_workspace.rs`
- `crates/runtime/tests/windows_process.rs`
- `crates/runtime/tests/windows_job_lifecycle.rs`

先跑现有测试（原生 Windows，不是交叉编译）：

```powershell
cargo fmt --all -- --check
cargo test --locked -p agentlink-runtime --lib
cargo test --locked -p agentlink-runtime --test windows_process --test windows_job_lifecycle
cargo test --locked -p agentlink-session-core --lib
cargo test --locked -p agentlink-transport --lib
cargo test --locked -p agentlink-desktop --lib
python scripts/perf/test_evidence.py
```

必须另外补充/执行真正的 ConPTY 端到端测试：

- 合成子程序关闭回显、暂停读 stdin、随后接收 16 KiB（两个 8 KiB 块），没有后续敲键或读操作也必须完整接收，校验字节顺序及 SHA-256。必要的待发送重试只在队列非空/EOF 待处理时发生；静止终端不能回到固定 10ms/50ms 轮询。
- 大段粘贴、中文/UTF-8、长行、尺寸改变、持续输出、回压时 EOF 先后顺序与输出尾部完整性，不能重复发送已经被接受的字节。
- 输入或输出通道满时仍可立即接管/取消/撤销/关闭；子进程自然退出、异常退出、主进程退出及 Job Object 关闭时清理真实受管进程树，验证无延迟副作用。
- WSS 有界队列正常/满/超时/取消/接收端关闭/异常终止/多连接时指标随实际队列回归，保证真实数据与权限校验不受改动影响。
- 使用 ETW/WPR/WPA、进程 CPU 时间差或其他可解释的本机计数证据比较 idle Helper 与 active Helper；仅“CPU 为 0”不足以证明没有固定高频唤醒。

**验收：** 真机无停滞、无重复、无输出缺口、无提前成功收据，终端控制/撤销不降级，空闲固定 10ms 循环已经消除。

### W03. Windows 安装及升级合同（独立授权后执行）

只使用经过验证的既有正式候选，或经用户明确同意的一次官方 Windows hosted Actions 构建。静态检查：

```powershell
python scripts/release/test-windows-installer-branding.py
python scripts/release/test-bundled-tools.py
```

在隔离测试账户/临时安装目录中测试新装、旧版覆盖升级、重复升级、卸载、取消安装：

- 比对官方版本化制品、SHA-256、签名与构建 provenance，不使用未知来源安装包。
- 新安装目录只包含 canonical 工具及桌面程序；旧版退役 sidecar 只有满足安装器既有“同安装目录、注册身份、普通文件、字节一致”的门禁才删除。用户创建的同名文件、hardlink/reparse/junction、PATH 中其他命令、身份及资料均保留。
- 旧桌面应用的升级身份、注册记录、受管 Skill 路径按已有合同工作，软件正常启动、canonical CLI/MCP stdio 工作；拒绝无法确认身份/来源的升级。
- 明确区分用户安装真实应用的验收与隔离候选验收。不得启动生产升级、正式签名或发布。

**验收：** 真安装器行为符合合同，或因缺少候选/授权明确 NOT_EXECUTED。仅编译 NASM/NSIS 脚本或静态分析不是已通过真实安装。

## 4. P1：Windows Release 性能基线与严格证据

### W04. 完成 Windows 构建证明和结果门禁

当前 runner 若没有证明源码与三件实际二进制对应，`build_identity.status` 为 `unverified`，严格门禁必须拒绝假通过。在运行正式基准前补齐 Windows 对应的 build receipt，复用现有性能与正式发行 provenance 约定，不引入另一套凭据系统。

- 来源：完整 Git commit/tree、构建前后干净状态及变更摘要、Cargo.lock、Cargo.toml、pnpm lock SHA-256、实际 WiUI 依赖及生成物指纹、Rust/Node/pnpm/MSVC/SDK/Release profile（含 LTO、strip、codegen units 等）。
- 制品：实际测试的 `devbridge-desktop.exe`、`agentlink.exe`、`agentlink-mcp.exe` SHA-256；记录实际执行目录，而不是仅记录另一个 installer 的哈希。
- 本地 raw Release 性能候选只能在真实构建时生成前后来源和精确二进制收据；正式候选还要核验官方 build provenance/签名。不可手工修改 receipt 为 verified，也不可把以后构建的文件指认成旧样本。
- 运行前后重新核验精确二进制及证据；构建后源码有变化、丢失 receipt、旧版已安装包或仅提供 installer 哈希无法对应到实际执行文件时如实 `INCONCLUSIVE`。
- `scripts/perf/common.py`、`scripts/perf/compare/compare.py` 和 `scripts/perf/test_evidence.py` 的严格门禁契约保持一致。Windows 有效验证的 binary_sha256 使用三个 canonical 文件名。

### W05. 执行可自动化的真实 Windows 场景

在物理 Windows x64、空闲工作机上，用已经辨认的独立 Release 候选进行 60 秒完整采样。先短冒烟确定隔离与指标证据可用，再只跑一次正式采样；不要反复构建安装包。

```powershell
# 替换为经过 W04 核验的独立 Release 实际可执行文件。
$AppExe = 'C:\path\to\isolated-candidate\devbridge-desktop.exe'
$OutDir = '.\target\perf-results\windows-release-exact'
powershell -NoProfile -File scripts/perf/windows/run.ps1 -AppExe $AppExe `
  -Scenario P01,P02,P03,P05 -DurationSeconds 60 -ColdStartRepetitions 3 -OutDir $OutDir

python scripts/perf/compare/compare.py "$OutDir\results.json" `
  --require-scenarios P01,P02,P03,P05 --fail-on-target-miss
```

如 W04 补充了明确的 receipt 参数，按修改后的脚本传入，并把实际 PowerShell 命令记入验收记录。若本机已装旧版而非当轮源码，不能将旧版结果算作当前版本。

| 场景 | 实测要求 |
|---|---|
| P01 冷启动 | 独立新 profile 3 次；首次 native 状态 IPC 毫秒、均值/中位值；如果可可靠自动化，再加首次实际可交互时间，不能拿首次进程出现冒充 |
| P02 前台空闲 | Root/进程树 CPU、Private Bytes、Working Set、线程与句柄、native state 到达率、受管进程残留 |
| P03 后台隐藏 | ShowWindowAsync 成功不是隐藏证据；采样 Win32 IsWindowVisible/IsIconic、process identity 与 fresh native window_visible 同时验证，至少 80% 采样可信隐藏，疑似窗口不算通过 |
| P05 Daemon 未运行 | 前后台独立采样，真实 endpoint 缺失，记录 native discovery/IPC 与分原因计数，四个实际周期验证，不截取最有利片段 |
| P06 Daemon 运行（补充） | 以独立 synthetic profile 主动启动同版本共享 Daemon，验证桌面后台观察无非必要刷新和正常退出，分开统计 Daemon/Helper |

关键阶段一阈值（口径为单核 CPU 百分比，100% 等于一个逻辑核满载）：

- 空闲核心平均 CPU ≤0.3%，后台客户端总 CPU ≤0.5%。
- Daemon 未运行的前台/后台实际探测速率及前台共享 Tauri IPC 取三项最大值 ≤4 次/分钟；不可用单一项代替。
- 后台无非关键刷新，理想 0 状态 IPC/分钟，撤销/过期/授权事件仍立即到达。
- 仅统计可证明属于本次实例的进程，闲置无意外受管进程；若现有 Windows runner 未能可靠测量 `unexpected_managed_processes`，先补精确归属与实测证据，不填 0。
- 内存首次获得真实 Windows Private Bytes/Working Set/RSS 和 WebView2 分项基线，不拿 macOS Physical Footprint 的绝对数值作 Windows 上限。
- 从 native JSONL 获取状态分区生成、IPC、文件窗口/写盘、摘要 worker、WSS 队列峰值与结束值；原生 JSONL 缺失、指标过时或 PID 无法确认时标记 partial/inconclusive。

不要为了过门禁修改阈值或隐藏量测样本。必要时查验 probe reason 以区分周期/焦点/显式连接/失败重试，而不是人为消除合法唤醒。

### W06. 已连接后台、传输与终端高负载

有真实第二授权端时执行；没有时先用**仅回环监听、合成文件和明确授权**的双端测试取得 correctness 证据，真实跨网络性能保留 NOT_EXECUTED。不要向用户真实对端发送未授权数据。

| 场景 | 最小重复验收 |
|---|---|
| P04 已连接后台 | 同时真实传输/查询 RPC；普通 queue 指标不唤醒隐藏 UI，撤销、能力和到期变化即时；恢复前台读取已知未消费状态。真实进程的 60 秒 CPU、内存、原生 IPC 与 native 关键事件证据 |
| P07 远程终端空闲 | 60 秒读请求 ≤1/s，空闲与忙时分别测 |
| P08 高速终端输出 | 30 秒持续输出，单飞游标、完整字节 SHA-256、无 gap/假回执；测输入回显 P95、吞吐和控制延迟 |
| P09 文件负载 | 1、2、4 路实际并发，先 16 MiB/128 MiB 合成文件，4/8/16 宽窗、暂停/恢复、取消、断开重连、目录混选、hash、独占不覆盖；查看接收预算和完结后的 gauge 回收。条件允许再做单次较大文件，不默认10 GiB |
| P10 历史任务 | 合成 100/500 条有界记录，日志浏览/筛选、只重建脏分区，测回显与渲染，不读取真实历史 |

- 本机 Mac 已经通过真实 WSS/Noise 回环 4 MiB 组合负载（文件、任务、终端、Loopback 转发、撤销）和真实本地 8 MiB 4/8/16 宽窗；这些不是 Windows 真机数据。Windows 受保护的文件语义、ConPTY、IPC 和一个真实授权会话是重点。
- 如同环境有旧版本 Release 对比，传输速度回退不超过 5%，终端输入 P95 不明显变慢；无可信 baseline 先记录真实数值，不能宣称达标对照。
- P09 内存：记录真实 controller/target 接收窗口预算、assembled live bytes、未确认发送窗口、WSS 收发数与字节、磁盘 worker；取消、错误与断开以后回归基线，区分统计漂移与真实内存泄漏。
- 始终使用合法授权目标和现有协议边界，不为了压力测试扩大可访问目录、Shell、代理范围或权限。

执行需要私有 relay/双端验收仓库时，由当前用户已有授权的本地 checkout 提供。先核验 public exact revision、私有 vendored contract 与 QA lock，再用其已有 `integration-workspace.py` 在独立临时目录组装；不把私有代码或凭据推到公开客户端仓库。如果只有公开仓则执行公开 unit/integration tests，记录这里的依赖缺失，不凭空构造已连接真机报告。

## 5. P2：按实测问题决定后续

- P11 浏览器/CUA：只在用户授权且已有已验证插件可用时，分别测试真实 WebView2/外部受管浏览器、选定窗口 CUA、操作结束、撤销和 idle 回收；区分本机系统手动授权与安全软件提示。禁止为验证关闭安全或捕获不相关窗口。
- P12 反复连接/断开：必要时先 10 次小样本检查稳定平台，再决定 50 次，不通篇长测。
- WebView 深度休眠仅原型与量化研究：释放多少内存、重建多久、恢复的授权/终端/待确认消息是否完整。不默认销毁 UI 或改全局系统会话。
- P13 在线更新的正式安装、P14 长时浸泡只有在用户明确授权后才执行。当前不进行。
- 不为首次 Windows 基准盲目改 Rust profile、替换框架、削弱签名或安全、改变后台终端可用性。优化以实际 Windows 数据和已有回归测试为准。

## 6. 交付物、验收和收尾

按照下列结构整理（目录名可用实际完整 SHA）：

```text
target/perf-results/windows-release-exact/
  results.json
  strict-evidence.json
  build-provenance.json 或测试 build receipt
  native metrics JSONL（脱敏）
  scenario-result.md
  regressions.md（如有实际失败）
```

最终汇总逐项注明：

| 状态 | 含义 |
|---|---|
| PASS | 有效实测数据与对应验收均满足 |
| FAIL | 已执行且有效结果不满足 |
| NOT_EXECUTED | 没有执行，写明缺少的条件/权限 |
| INCONCLUSIVE | 执行了但身份、隐藏、权限、样本或指标证据不足 |

交付 `scenario-result.md` 写明 Git SHA、实际 Windows 版本/硬件/工具链、测试的实际 Release 目录和三件哈希、可重跑的命令、验证的场景、每个数值的单位/采样时长和严格门禁结论。额外列出具体源码修复、commit、未执行场景及原因。所有结果先区分调试/Release、真实物理端/本地合成、运行测试/交叉编译。不要把“不报错”当性能改善。

若发现问题：先复现、添加针对性回归，独立工作树修复，定向测试→必要完整测试→本地合入；控件/业务功能之外尽量不扩大改动。代码提交与文档可以交接；日志、制品、凭据和安装包不提交。尚未获明确授权的正式发布、远程操作、外部通信、GitHub Actions 或安装升级保持未执行。
