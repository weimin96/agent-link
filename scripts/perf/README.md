# AgentLink 性能验收脚本

外部脚本测量真实 Release 进程树与制品，不依赖常驻遥测服务，也不在界面增加性能面板。
所有未测指标一律输出 `null`（JSON）或在 `status` 中标记 `not_executed` 并写明前置条件，绝不填入示例数值。


**Windows 真机接力：** [Windows 验收计划](WINDOWS-VERIFICATION-PLAN.md) 给 Windows 上的 AI 开发助手直接执行，涵盖真实性复核、ConPTY、进程归属、制品证明、性能门禁及未测项。

## 目录

- `macos/build_release.py`：按官方锁定流程构建 release `AgentLink.app`（sidecar 暂存、身份与 MCP stdio 校验、ad-hoc 签名及 `bundled-tools installed` 验证）。支持 `--target-dir` 与 `--cargo-env KEY=VALUE` 做 LTO/opt-level 对照实验。
- `macos/run.sh`：调用 `scenarios/run.py` 的 macOS 入口。
- `macos/sampler.py`：macOS 进程树采样、WKWebView XPC 归属、`footprint` 物理内存采集。
- `windows/run.ps1`：Windows PowerShell 进程树/WebView2 采样（单核 CPU 百分比、Private Bytes、Working Set、句柄数、精确归属的意外受管进程数），并在运行前后核验隔离 Release 目录的 `build-receipt.json`。
- `windows/verify-receipt.py`：校验 Windows 构建收据（源码、锁文件、工具链、前端入口、实际执行目录与三个 canonical 可执行文件 SHA-256）。
- `windows/test-runner.ps1`：W01 真机测试（PowerShell 5.1/7）；用 `windows/test-fixture.cs` 编译的合成窗口/伪 WebView2 验证进程身份、可见性双证据、隐藏失败/重现、环境隔离恢复、根进程退出与清理隔离。
- `scenarios/manifest.json`：P01–P14 场景定义、前置依赖和报告阶段一/理想目标阈值。
- `scenarios/run.py`：场景执行器；每次运行使用隔离的临时 `HOME` profile（`0700`），结束后只回收属于本次测试实例的进程。
- `compare/compare.py`：阶段一/理想目标门禁评估与两次基线对比（平台一致时才比较 CPU/内存差异）。

## 原生按需观测点

桌面进程或显式启动的 `--shared-core-daemon` 进程在设置 `AGENTLINK_PERF_METRICS_FILE=/abs/path.jsonl` 时，每秒追加一行 JSON 并 flush：

- `transfer_memory`：14 个真实传输内存计数器（16/8 MiB 接收窗口 semaphore 预留字节、实时接收窗口字节、未确认上传窗口字节/分片数、SHA worker/队列块字节、磁盘 worker 数、WSS 收发队列消息数与 `payload` 字节）。
- `desktop`：`state_materialization_passes` / `state_materialized_sections`、`state_ipc_requests`（`get_app_state`、`get_app_state_delta`、`get_cached_task_log` 调用数）、`shared_tauri_ipc_requests`（`shared_sessions`、`shared_watch_changes`、`shared_daemon_snapshot` 调用数）、原生 `shared_discovery_probes` / `shared_probe_reasons`（实际探测原因计数）/ `shared_watch_calls` / `shared_events_emitted`、`shared_endpoint_present`、`window_visible`、`webview_ready` 和精确的 `webview_ready_unix_ms`。

不设置该环境变量时不会启动任何观测任务或定时器；由桌面拉起的子 daemon 会清除该变量继承，避免多进程写同一文件。传输内存指标的计数均挂在真实缓冲/队列所有权生命周期上（RAII guard 或 semaphore/channel 配对计数），取消或异常路径自动释放。

## 运行

```sh
# 1. 构建 release .app（产物在 worktree-build target 目录的 release/bundle/macos/ 下）
python3 scripts/perf/macos/build_release.py

# 2. 查看 P01–P14 场景与前置条件
python3 scripts/perf/scenarios/run.py --list

# 3. 跑当前可在 macOS 无外部对端下自动执行的场景（含完整 14 场景未执行说明用 --scenario all）
python3 scripts/perf/scenarios/run.py --scenario P01,P02,P03,P05,P06 --out target/perf-results/run-a

# 4. 快速短窗口冒烟（短窗口内不足两次跳变的周期速率会输出 null，不做窗口边界外推）
python3 scripts/perf/scenarios/run.py --scenario P02,P03 --duration-seconds 15 --skip-frontend-build --out /tmp/perf-smoke

# 5. 门禁评估或与旧基线比较
python3 scripts/perf/compare/compare.py target/perf-results/run-a/results.json
python3 scripts/perf/compare/compare.py baseline-results.json candidate-results.json --fail-on-regression

# Windows（在 Windows 主机 PowerShell 中运行；本机无 Windows 实测时不得宣称 Windows 指标已验证）
powershell -ExecutionPolicy Bypass -File scripts/perf/windows/run.ps1 -AppExe 'C:\path\to\agentlink-desktop.exe' -Scenario P01,P02,P03 -OutDir .\target\perf-results\win
# 可选：-ReadyTimeoutSeconds 300（等待原生 webview_ready 与窗口的最长秒数）
```

## 指标口径

- CPU：`%` 为单核口径，`ΔCPU 时间 / Δ墙钟时间 × 100`（100% 等于占满一个逻辑核）。`core_cpu_average` 只计原生主进程，`cpu_average` 计入主进程、`ppid` 后代进程以及按 `launchctl` `bundle ID` 精确归属且排除启动前已存在实例的 WebKit `WebContent/GPU/Networking` XPC 进程。
- 内存：macOS 使用 `/usr/bin/footprint -j` 每进程 `footprint`（Physical Footprint）之和，并单列 `webkit_footprint_mib` 衡量 WebView 内存贡献；`memory_private_mib` 在 macOS 保持 `null`（Windows 脚本输出真实 Private Bytes）。
- 速率：不变计数输出精确 `0.0`；窗口内观测增量 ≥3 时取全部样本对计数的最小二乘斜率（平滑 1s 采样网格量化，不做单步外推）；1–2 次跳变时取跳变中点间距均值；观测不到两个跳变时输出 `null`。完整 60s 相位默认覆盖 15s 发现周期至少 3 个间隔。
- 冷启动 P01：`webview_ready_unix_ms`（原生首次收到 WebView 状态 IPC 的毫秒时间戳）减去外部 `Popen` 启动墙钟时间，默认 3 个独立新 profile 重复；不等同于完整交互 P95，完整交互时间单列 `operational_time_ms: null`。
- 后台场景 P03/P05/P06：必须用新鲜的原生 `window_visible == false` 采样确认窗口确实隐藏（`window_hidden_fraction >= 0.8` 且 `status == measured`）才评级隐藏态目标；Windows 还要求窗口句柄与测试进程启动身份匹配、IsWindowVisible/IsIconic 与原生证据都确认隐藏，缺失样本不得计为成功。osascript 无辅助功能权限时如实标 `partial`。
- Windows 测试每次启动独立 HOME、USERPROFILE、APPDATA、LOCALAPPDATA 和 WebView2 用户目录，恢复父进程环境；原始 native JSONL 保留在结果目录。WebView2 通过启动时间、进程树或精确测试用户数据路径归属，PID 复用不能计入或被清理。尚未实际执行的 Windows 指标不宣称通过。Windows 桌面首次启动会串行核验私有 profile 的 ACL，窗口与原生指标出现较晚：`run.ps1` 用 `-ReadyTimeoutSeconds`（默认 300）显式等待原生 `webview_ready` 与窗口就绪后再采样，并在 P02/P03/P05 的 `observations` 记录 `app_ready` 与 `ready_wait_ms`，不使用固定短休眠。

## 制品身份与严格验收

macOS 构建脚本在签名后的 App 旁生成 `AgentLink.app.perf-build.json`，记录构建前后 Git HEAD/tree、工作区状态与变更摘要、锁文件 SHA-256、Release profile、三个实际可执行文件 SHA-256 和已打包的前端入口。测量前后验证同一制品；无凭据、dirty 构建或字节变化一律是诊断数据，不能作严格验收。Windows 在隔离 Release 目录生成 `build-receipt.json`（`schema_version: 2`，`candidate_kind: raw-release-unsigned`，明确未签名、非官方发布），同样绑定构建前后源码状态、锁文件、Rust/Node/pnpm/MSVC/SDK/Release profile、前端 dist 入口、实际执行目录及 `agentlink-desktop.exe`/`agentlink.exe`/`agentlink-mcp.exe` 三件 SHA-256；`run.ps1` 运行前后调用 `verify-receipt.py` 核验并把摘要写入 `build_identity`，严格门禁要求两次核验均通过、三件哈希匹配且 receipt 哈希有效，否则为 `unverified`/`INCONCLUSIVE`。

`--fail-on-target-miss` 会检查完整证据而不仅是数值超标；可用 `--require-scenarios P01,P02,P03,P05,P06` 指定必须执行的场景。缺失、部分执行以及无法确认隐藏状态的结果分别显示 NOT_EXECUTED / INCONCLUSIVE，不能算 PASS。首个状态 IPC 仍与完整可操作时间区分。

## 未自动执行的场景

P04/P07–P12 需要第二个已授权对端、已安装的受管浏览器插件或显式外部负载授权；P13 需要内部更新端点与安装授权；P14 默认 8 小时浸泡。脚本对它们输出 `not_executed` 和 `requires` 列表，而不是伪造通过。
