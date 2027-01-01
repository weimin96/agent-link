mod cli_baseline;
mod cli_computer;
mod cli_connectivity;
mod cli_file_batch;
mod cli_file_collection;
mod cli_network;
mod cli_task_follow;
mod cli_task_wait;
mod cli_templates;
mod cli_update;
mod cli_workflow;
mod cli_workspace;
mod terminal_text;
use agentlink_application::{
    ensure_network_allowed, prepare_host_invite, serve_host_session_with_services, ApprovalPrompt,
    FingerprintVerifier, HostServices, HostSessionConfig, OwnerDecision, PendingApproval,
    PendingResumableRead, PendingResumableWrite, PendingTaskHistory, TaskApprover,
};
use agentlink_cli::daemon::{
    decode_info, default_socket_path, run_daemon, send_daemon_connect, send_daemon_request,
    ChangeDaemonOperation, ConnectCredential, DaemonRequest, TerminalDaemonOperation,
};
use agentlink_domain::{
    Capability, DeviceId, DomainError, ErrorCode, RequestId, SessionId, TaskId,
};
use agentlink_files::{FileScope, OverwritePreview, TransferManager, TransferOffer};
#[cfg(any(debug_assertions, feature = "test-fixtures"))]
use agentlink_identity::MemoryCredentialStore;
use agentlink_identity::{
    CredentialStore, DeviceIdentity, InMemoryAuditSink, SqliteCredentialStore, SystemClock,
};
use agentlink_runtime::ActionRegistry;
use agentlink_storage::TargetStore;
use agentlink_transport::{run_doctor, NetworkPolicy, TransportPreference};
use async_trait::async_trait;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use std::collections::BTreeSet;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use terminal_text::SafeTerminalText;

#[derive(Debug, Parser)]
#[command(
    name = "agentlink",
    version,
    about = "AgentLink CLI — 授权式跨平台开发协助工具",
    long_about = None
)]
struct Cli {
    /// 以 JSON 格式输出结构化结果
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum PolicyArg {
    Auto,
    LanDirect,
    P2pDirect,
    Enterprise,
    RelayOnly,
    Offline,
}

impl From<PolicyArg> for NetworkPolicy {
    fn from(value: PolicyArg) -> Self {
        match value {
            PolicyArg::Auto => Self::Auto,
            PolicyArg::LanDirect => Self::LanDirect,
            PolicyArg::P2pDirect => Self::P2pDirect,
            PolicyArg::Enterprise => Self::Enterprise,
            PolicyArg::RelayOnly => Self::RelayOnly,
            PolicyArg::Offline => Self::Offline,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum TransportArg {
    Auto,
    Wss,
    Https,
}

impl From<TransportArg> for TransportPreference {
    fn from(value: TransportArg) -> Self {
        match value {
            TransportArg::Auto => Self::Auto,
            TransportArg::Wss => Self::WssOnly,
            TransportArg::Https => Self::HttpsOnly,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum RequestedCapability {
    Diagnostics,
    FileRead,
    FileWrite,
    PredefinedAction,
    FullTerminal,
    NetworkForward,
    Computer,
    Browser,
}
impl From<RequestedCapability> for Capability {
    fn from(value: RequestedCapability) -> Self {
        match value {
            RequestedCapability::Diagnostics => Self::Diagnostics,
            RequestedCapability::FileRead => Self::FileRead,
            RequestedCapability::FileWrite => Self::FileWrite,
            RequestedCapability::PredefinedAction => Self::PredefinedAction,
            RequestedCapability::Computer => Self::Computer,
            RequestedCapability::NetworkForward => Self::NetworkForward,
            RequestedCapability::FullTerminal => Self::FullTerminal,
            RequestedCapability::Browser => Self::Browser,
        }
    }
}

#[derive(Debug, clap::Args)]
struct HostResources {
    /// Offer scoped network sharing; the local owner must approve exact services.
    #[arg(long)]
    allow_network_forward: bool,
    /// Permit requests to read anonymous web documents; address and disclosure each require target consent.
    #[arg(long)]
    allow_browser_documents: bool,
    /// Owner-selected initial anonymous web document for browser current; never a personal browser tab.
    #[arg(long, value_name = "URL")]
    browser_page: Option<String>,
    /// Explicitly opt into the locally installed pinned Agent Browser and JS-capable isolated profile.
    #[arg(long, requires = "browser_page")]
    managed_browser: bool,
    /// Explicit target-owned project directory; enables authorized file reads.
    #[arg(long)]
    project_root: Option<PathBuf>,
    /// Allow requests for each individually approved file write.
    #[arg(long, requires = "project_root")]
    allow_file_write: bool,
    /// Explicitly allow individual requests for a full user terminal (WSS only).
    #[arg(long, requires = "project_root")]
    allow_full_terminal: bool,
    /// Optional private terminal audit journal; defaults to a dedicated owner-private location.
    #[arg(long, requires = "allow_full_terminal")]
    terminal_db: Option<PathBuf>,
    /// Target-owned local JSON array of fixed predefined actions.
    #[arg(long, requires_all = ["project_root", "task_db"])]
    actions_file: Option<PathBuf>,
    /// Target-owned SQLite task store (required with --actions-file).
    #[arg(long, requires = "actions_file")]
    task_db: Option<PathBuf>,
    /// Private journal outside the shared project, enables approved resumable file writes.
    #[arg(long, requires = "allow_file_write")]
    transfer_db: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum IdentityAction {
    Init,
    Show,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// 输出版本信息
    Version,
    /// Initialize or show the public identity in the local encrypted SQLite vault.
    Identity {
        #[arg(value_enum)]
        action: IdentityAction,
        #[arg(long, default_value = "default")]
        profile: String,
    },
    /// 独立本机终端工作台；与远程协助生命周期分离
    Workspace {
        #[command(subcommand)]
        command: cli_workspace::WorkspaceCommand,
    },
    /// Check or download a signed online CLI/MCP update.
    Update {
        #[arg(long, value_enum, default_value = "auto")]
        policy: PolicyArg,
        #[command(subcommand)]
        action: cli_update::UpdateCommand,
    },
    /// 检查本机环境、代理配置、中继健康与 WSS 可达性
    Doctor {
        /// 中继服务地址（如 http://127.0.0.1:8443）
        #[arg(long)]
        relay: Option<String>,
        /// 网络策略模式
        #[arg(long, value_enum, default_value = "auto")]
        policy: PolicyArg,
        /// 严格检查模式：当网络不可用或策略阻止时返回非零退出码
        #[arg(long)]
        check: bool,
    },
    /// Local offline diagnostic reports or an explicitly authorized live comparison.
    Diagnostic {
        #[command(subcommand)]
        action: DiagnosticCommand,
    },
    /// Review and run bounded fixed-action workflow plans.
    Workflow {
        #[command(subcommand)]
        action: cli_workflow::WorkflowCommand,
    },
    /// 启动本地会话守护进程（Unix 同用户 socket / Windows 加密管道）
    Daemon {
        /// 在独立进程组启动同用户核心（不自动连接或恢复旧会话）
        #[arg(long, conflicts_with = "stop_idle")]
        background: bool,
        /// 仅在没有活跃或待连接会话时停止本地核心
        #[arg(long)]
        stop_idle: bool,
        /// 本地 IPC 端点（Unix ~/.agentlink-ipc/core.sock；Windows LOCALAPPDATA/AgentLink/ipc/core.sock；已有旧安装使用已核验兼容地址）
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// 管理守护进程中的持久会话
    Session {
        #[command(subcommand)]
        action: SessionSubcommand,
    },
    /// Read local controller receipts: historical evidence, not remote grants.
    History {
        #[arg(long)]
        device: Option<String>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// Inspect or explicitly bind verified peer identities (does not authorize remote operations).
    Device {
        #[command(subcommand)]
        action: DeviceSubcommand,
    },
    /// 通过持久会话查询目标端脱敏设备信息
    Info {
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// 断开并撤销指定的持久会话
    Disconnect {
        #[arg(long)]
        session: String,
        #[arg(long, default_value = "user_disconnect")]
        reason: String,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// 启动目标端可见审批控制台，生成一次性邀请码并响应已批准的只读查询
    Host {
        /// 中继服务地址
        #[arg(long)]
        relay: String,
        /// Optional public STUN IP or hostname:port; only used with p2p-direct.
        #[arg(long)]
        stun: Option<String>,
        /// Optional public TURN UDP IP:port. Prompts privately for credentials.
        #[arg(long)]
        turn: Option<String>,
        /// 本机展示别名
        #[arg(long, default_value = "target-host")]
        alias: String,
        /// 隔离配置档名（生产统一使用加密 SQLite 凭据库）
        #[arg(long, default_value = "default")]
        profile: String,
        /// 仅限本地开发测试：使用内存测试身份（不触碰生产凭据库）
        #[cfg(any(debug_assertions, feature = "test-fixtures"))]
        #[arg(long)]
        ephemeral_test_identity: bool,
        /// 网络策略模式
        #[arg(long, value_enum, default_value = "auto")]
        policy: PolicyArg,
        /// 传输通道偏好
        #[arg(long, value_enum, default_value = "auto")]
        transport: TransportArg,
        #[command(flatten)]
        resources: HostResources,
    },
    /// 主控端输入一次性邀请码，建立端到端加密会话并查询已批准设备信息
    Connect {
        /// 对方显示的设备 ID；协助码通过标准输入单独提供
        #[arg(long)]
        device_id: String,
        /// 中继服务地址
        #[arg(long)]
        relay: String,
        /// Optional public STUN IP or hostname:port; only used with p2p-direct.
        #[arg(long)]
        stun: Option<String>,
        /// Optional public TURN UDP IP:port. Prompts privately for credentials.
        #[arg(long)]
        turn: Option<String>,
        /// 主控端展示别名
        #[arg(long, default_value = "controller-cli")]
        alias: String,
        /// 隔离配置档名
        #[arg(long, default_value = "default")]
        profile: String,
        /// 仅限本地开发测试：使用内存测试身份
        #[cfg(any(debug_assertions, feature = "test-fixtures"))]
        #[arg(long)]
        ephemeral_test_identity: bool,
        /// 从标准输入读取目标设备的临时或长期协助码（避免出现在进程参数与命令历史中）
        #[arg(long)]
        prompt_code: bool,
        /// 网络策略模式
        #[arg(long, value_enum, default_value = "auto")]
        policy: PolicyArg,
        /// 传输通道偏好
        #[arg(long, value_enum, default_value = "auto")]
        transport: TransportArg,
        /// 本地守护进程 IPC 端点（Unix ~/.agentlink-ipc/core.sock；Windows LOCALAPPDATA/AgentLink/ipc/core.sock；已有旧安装使用已核验兼容地址）
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Repeat to request additional capabilities; the target owner can deny them.
        #[arg(long, value_enum, default_value = "diagnostics")]
        capability: Vec<RequestedCapability>,
    },
    /// 列出或执行目标端预定义动作（通过持久会话远程调度）
    Action {
        #[command(subcommand)]
        action: ActionSubcommand,
    },
    /// 查询远程或本地任务状态、分页日志与取消
    Task {
        #[command(subcommand)]
        action: TaskSubcommand,
    },
    /// Local target-only retained transfer administration.
    Transfer {
        #[command(subcommand)]
        action: LocalTransferSubcommand,
    },
    /// 对已获准的远程项目进行只读探索，每次由目标端批准。
    Project {
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        /// 上一页返回的版本标识，配合 --offset 检查翻页期间的数据变化。
        #[arg(long)]
        revision: Option<String>,
        #[arg(long, default_value_t = 32)]
        limit: usize,
        #[command(subcommand)]
        action: ProjectSubcommand,
    },
    /// 受限目录文件列表（拒绝路径穿越、符号链接逃逸与敏感文件）
    File {
        #[command(subcommand)]
        action: FileSubcommand,
    },
    /// Use an explicitly approved target browser capability.
    Browser {
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[command(subcommand)]
        action: BrowserSubcommand,
    },
    /// Manage explicit services on the local loopback endpoint of an approved session.
    Network {
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[command(subcommand)]
        action: cli_network::NetworkAction,
    },
    /// Operate reviewed controls in a window selected by the target owner.
    Computer {
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Unique operation ID. Do not retry an unconfirmed action with a new ID.
        #[arg(long)]
        operation_id: String,
        #[command(subcommand)]
        action: cli_computer::ComputerSubcommand,
    },
    /// 真实 WSS 目标端逐次批准的完整用户终端。
    Terminal {
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[command(subcommand)]
        action: TerminalSubcommand,
    },
    /// 仅在目标端本机检查或清理保留的独立工作区（先停止会话）。
    ChangeLocal {
        #[command(subcommand)]
        action: ChangeLocalSubcommand,
    },
    /// 目标端逐次审批的独立 Git 变更计划与验证/交付/恢复。
    Change {
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[command(subcommand)]
        action: ChangeSubcommand,
    },
    /// 推送文件到授权目录（传入 --session 走远程流式传输，支持 --dry-run 覆盖预览）
    Push {
        local_file: PathBuf,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[arg(long, default_value = "PROJECT")]
        root: String,
        #[arg(long)]
        root_dir: Option<PathBuf>,
        #[arg(long)]
        to: String,
        #[arg(long)]
        dry_run: bool,
        /// Opt in to retention of approved partial bytes on network interruption.
        #[arg(long,conflicts_with_all=["resume","dry_run"])]
        resumable: bool,
        /// Stable original ID for a new resumable push (generated if omitted).
        #[arg(long, requires = "resumable")]
        transfer_id: Option<String>,
        /// Explicitly reapply for the original transfer using identical local content/path.
        #[arg(long,conflicts_with_all=["resumable","transfer_id","dry_run"])]
        resume: Option<String>,
        /// Suspend at or after this absolute confirmed byte offset.
        #[arg(long)]
        pause_after_bytes: Option<u64>,
    },
    /// 从授权目录拉取只读文件到本地（传入 --session 走远程流式传输）
    Pull {
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[arg(long, default_value = "PROJECT")]
        root: String,
        #[arg(long)]
        root_dir: Option<PathBuf>,
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: PathBuf,
        #[arg(long, conflicts_with = "resume")]
        resumable: bool,
        #[arg(long, requires = "resumable")]
        transfer_id: Option<String>,
        #[arg(long, conflicts_with_all = ["resumable", "transfer_id"])]
        resume: Option<String>,
        #[arg(long)]
        pause_after_bytes: Option<u64>,
    },
    /// Inspect or discard local retained pull receipts (no remote access).
    PullCache {
        #[arg(long)]
        socket: Option<PathBuf>,
        #[command(subcommand)]
        action: PullCacheSubcommand,
    },
}

#[derive(Debug, Subcommand)]
enum BrowserSubcommand {
    /// Open/inspect the selected independent browser, no URL needed.
    Inspect {
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Click a reviewed opaque control.
    Click {
        control_id: String,
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Fill a reviewed control. Read ordinary text from stdin.
    Fill {
        control_id: String,
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Navigate the already selected origin; exact URL from stdin.
    Navigate {
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Close this session's independent browser.
    Close {
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Read an exact anonymous HTTPS or target-local loopback HTTP document; the target reviews the excerpt before sharing. URL from stdin.
    Read {
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Inspect the target-selected or last reviewed page; no URL, no personal tabs, no stdin.
    Current {
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Inspect or activate an approved anonymous document link/search field. JSON request from stdin.
    Document {
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Check the target’s enabled driver using a private local form, not a personal browser.
    CheckTools {
        #[arg(long)]
        request_id: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum TerminalSubcommand {
    Open {
        #[arg(long)]
        terminal_id: Option<String>,
        #[arg(long, default_value_t = 80)]
        cols: u16,
        #[arg(long, default_value_t = 24)]
        rows: u16,
    },
    /// Supply raw bytes from stdin, never command-line secrets.
    Input {
        terminal_id: String,
    },
    Read {
        terminal_id: String,
        #[arg(long, default_value_t = 0)]
        cursor: u64,
        #[arg(long, default_value_t = 24576)]
        limit: u32,
    },
    Resize {
        terminal_id: String,
        #[arg(long)]
        cols: u16,
        #[arg(long)]
        rows: u16,
    },
    Close {
        terminal_id: String,
    },
    /// Open a terminal and interact via input lines; local Ctrl+C stops it.
    Attach {
        #[arg(long, default_value_t = 80)]
        cols: u16,
        #[arg(long, default_value_t = 24)]
        rows: u16,
    },
}
#[derive(Debug, Subcommand)]
enum ChangeLocalSubcommand {
    List {
        #[arg(long)]
        project_root: PathBuf,
        #[arg(long)]
        transfer_db: PathBuf,
    },
    Discard {
        change_id: String,
        #[arg(long)]
        project_root: PathBuf,
        #[arg(long)]
        transfer_db: PathBuf,
    },
}
#[derive(Debug, clap::Subcommand)]
enum ProjectSubcommand {
    Tree {
        #[arg(default_value = "")]
        path: String,
    },
    Glob {
        pattern: String,
        #[arg(long, default_value = "")]
        path: String,
    },
    Search {
        query: String,
        #[arg(long)]
        scan_from: Option<String>,
        #[arg(long, default_value = "")]
        path: String,
    },
    Read {
        path: String,
    },
    GitStatus,
    GitDiff {
        path: String,
    },
}

#[derive(Debug, Subcommand)]
enum ChangeSubcommand {
    Context {
        #[arg(long = "path")]
        paths: Vec<String>,
    },
    Propose {
        plan: PathBuf,
    },
    Recover {
        change_id: String,
        #[arg(long)]
        plan_sha256: String,
    },
    Status {
        change_id: String,
        #[arg(long)]
        review_sha256: String,
    },
    Apply {
        change_id: String,
        #[arg(long)]
        review_sha256: String,
    },
    Discard {
        change_id: String,
        #[arg(long)]
        review_sha256: String,
    },
    Restore {
        change_id: String,
        #[arg(long)]
        review_sha256: String,
    },
    Validate {
        change_id: String,
        #[arg(long)]
        review_sha256: String,
        #[arg(long)]
        action: String,
        #[arg(long)]
        request_id: Option<String>,
    },
}
#[derive(Debug, Subcommand)]
enum PullCacheSubcommand {
    List,
    Discard { transfer_id: String },
}

#[derive(Debug, Subcommand)]
enum FileSubcommand {
    /// 显式清单的分页小文件传输队列
    Collection {
        #[command(subcommand)]
        command: cli_file_collection::Command,
    },
    /// 批量传送和本机导入小文件
    Batch {
        #[command(subcommand)]
        command: cli_file_batch::BatchCommand,
    },
    /// 列出授权目录内允许的文件（传入 --session 走远程会话）
    List {
        /// Continue an earlier remote directory page; omit to refresh.
        #[arg(long, requires = "session")]
        cursor: Option<String>,
        #[arg(long, requires = "session", value_parser=clap::value_parser!(u16).range(1..=256))]
        limit: Option<u16>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[arg(long, default_value = "PROJECT")]
        root: String,
        #[arg(long)]
        root_dir: Option<PathBuf>,
        #[arg(long, default_value = ".")]
        path: String,
    },
}

#[derive(Debug, Subcommand)]
enum DeviceSubcommand {
    List {
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    Bind {
        #[arg(long)]
        session: String,
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    Unbind {
        device_id: String,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
}
#[derive(Debug, Subcommand)]
enum SessionSubcommand {
    /// 列出当前活跃的持久会话
    List {
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// 查看指定持久会话详情
    Show {
        session_id: String,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum ActionSubcommand {
    /// 列出目标端已注册的预定义动作
    List {
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// 提交执行目标端预定义动作（支持 --request-id 实现幂等重试）
    Run {
        name: String,
        #[arg(long)]
        session: String,
        #[arg(long)]
        request_id: Option<String>,
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Return once the target acknowledges submission, not task completion.
        #[arg(long, conflicts_with_all = ["wait", "timeout"])]
        detach: bool,
        /// Wait for a confirmed terminal state (default).
        #[arg(long)]
        wait: bool,
        /// Maximum local wait after acceptance in seconds; does not cancel the task.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..=86400))]
        timeout: Option<u64>,
        #[arg(last = true)]
        args: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
enum LocalTransferSubcommand {
    /// Inspect this daemon session's actual controller transfer observations.
    Active {
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// List retained writes in the local target's private journal, never remotely.
    List {
        #[arg(long)]
        project_root: PathBuf,
        #[arg(long)]
        transfer_db: PathBuf,
    },
    /// Revoke the exact retained ID and safely delete only bound temporary files.
    Discard {
        transfer_id: String,
        #[arg(long)]
        project_root: PathBuf,
        #[arg(long)]
        transfer_db: PathBuf,
    },
}
fn default_local_task_db() -> PathBuf {
    let current = PathBuf::from(".agentlink-local/target.sqlite");
    let legacy = PathBuf::from(".devbridge-local/target.sqlite");
    // Preserve prior local task history, without moving a database or its WAL.
    if std::fs::symlink_metadata(&current).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        && !std::fs::symlink_metadata(&legacy).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    {
        legacy
    } else {
        current
    }
}

#[derive(Debug, Subcommand)]
enum TaskSubcommand {
    /// 列出该持久会话内真实已受理的任务回执（最近已知状态）
    List {
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// 申请目标端批准，只读恢复同一认证设备的历史任务
    History {
        #[arg(required_unless_present = "request_id", conflicts_with = "request_id")]
        task_id: Option<String>,
        /// 原 action run 请求 ID（任务受理回执丢失时使用）
        #[arg(long, required_unless_present = "task_id")]
        request_id: Option<String>,
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
    /// 查询任务当前状态与退出码（传入 --session 走远程会话）
    Status {
        task_id: String,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[arg(long, default_value_os_t = default_local_task_db())]
        db: PathBuf,
    },
    /// 分页读取任务脱敏输出（支持 --json 或 --jsonl 事件流；传入 --session 走远程会话）
    Logs {
        task_id: String,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[arg(long, default_value_os_t = default_local_task_db())]
        db: PathBuf,
        #[arg(long, default_value_t = 0)]
        offset: u64,
        #[arg(long, default_value_t = 32768)]
        limit: usize,
        /// JSONL 事件流起始游标（seq > after_seq）
        #[arg(long, default_value_t = 0)]
        after_seq: i64,
        /// 每行输出一条 JSON 事件（JSONL）
        #[arg(long)]
        jsonl: bool,
        /// Keep reading until the target reports terminal state and output is drained.
        #[arg(long)]
        follow: bool,
    },
    /// 取消远程运行中的任务
    Cancel {
        task_id: String,
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
    },
}

struct InteractiveFingerprintVerifier;

#[async_trait]
impl FingerprintVerifier for InteractiveFingerprintVerifier {
    async fn verify_peer(
        &self,
        peer_device_id: DeviceId,
        peer_fingerprint: &str,
        local_fingerprint: &str,
        already_pinned: bool,
    ) -> bool {
        self.verify_peer_with_code(
            peer_device_id,
            peer_fingerprint,
            local_fingerprint,
            already_pinned,
            None,
            None,
        )
        .await
    }
    async fn verify_peer_with_code(
        &self,
        peer_device_id: DeviceId,
        peer_fingerprint: &str,
        local_fingerprint: &str,
        already_pinned: bool,
        verification_code: Option<&str>,
        _expires_at_ms: Option<i64>,
    ) -> bool {
        if already_pinned {
            return true;
        }
        eprintln!("\n========== AgentLink 主控端指纹核验 ==========");
        eprintln!("目标设备 ID : {peer_device_id}");
        if let Some(code) = verification_code.filter(|_| io::stderr().is_terminal()) {
            eprintln!("本次身份核验码：{code}（通过电话或当面与对端比较；旧版请交叉核对指纹）");
        }
        eprintln!("目标指纹    : {peer_fingerprint}");
        eprintln!("本机指纹    : {local_fingerprint}");
        eprintln!("==============================================");
        eprint!("请与目标端核对指纹一致后输入 'yes' 继续（其他输入拒绝）: ");
        let _ = io::stderr().flush();

        tokio::task::spawn_blocking(|| {
            let mut input = String::new();
            let _ = io::stdin().lock().read_line(&mut input);
            matches!(input.trim().to_ascii_lowercase().as_str(), "yes" | "y")
        })
        .await
        .unwrap_or(false)
    }
}

fn read_browser_input(limit: usize) -> Result<String, DomainError> {
    use std::io::Read;
    let mut s = String::new();
    io::stdin()
        .take((limit + 3) as u64)
        .read_to_string(&mut s)
        .map_err(|_| DomainError::invalid_argument("invalid browser input"))?;
    let s = s.trim_end_matches(['\r', '\n']).to_owned();
    if s.len() > limit {
        return Err(DomainError::invalid_argument("browser input too long"));
    }
    Ok(s)
}
struct InteractiveApprovalConsole {
    registry: Option<Arc<ActionRegistry>>,
}

// A target owner's terminal read may remain blocked after Ctrl+C. Use a
// detached, single-request thread so the Tokio runtime can shut down safely.
async fn read_owner_line() -> String {
    // A blocking TTY read may outlive a cancelled approval. Never leave a queue
    // of readers that could consume input intended for a different review.
    static READING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    use std::sync::atomic::Ordering;
    if READING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return String::new();
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let mut input = String::new();
        let value = if io::stdin().lock().read_line(&mut input).is_ok() {
            input.trim().to_ascii_lowercase()
        } else {
            String::new()
        };
        READING.store(false, Ordering::Release);
        let _ = tx.send(value);
    });
    rx.await.unwrap_or_default()
}

/// Parse only explicit target-side words, never a remote request flag.
fn local_session_choice(
    line: &str,
    can_live: bool,
    can_command: bool,
    can_write: bool,
) -> Option<agentlink_application::LocalApprovalOptions> {
    let word = line.strip_suffix("+new-files");
    if word.is_some() && !can_write {
        return None;
    }
    let (until_disconnect, command_preauthorized) = match word.unwrap_or(line) {
        "approve" => (false, false),
        "approve-commands" if can_command => (false, true),
        "approve-live" if can_live => (true, false),
        "approve-live-commands" if can_live && can_command => (true, true),
        _ => return None,
    };
    Some(agentlink_application::LocalApprovalOptions {
        until_disconnect,
        command_preauthorized,
        new_files_preauthorized: word.is_some(),
        ..Default::default()
    })
}
#[async_trait]
impl ApprovalPrompt for InteractiveApprovalConsole {
    fn pairing_started(
        &self,
        pending: &agentlink_application::PendingPairing,
    ) -> Result<(), DomainError> {
        if io::stderr().is_terminal() {
            eprintln!(
                "本次身份核验码：{}（尚未授权；通过可信渠道与对端比较）",
                pending.verification_code.expose()
            );
        }
        Ok(())
    }
    async fn prompt_owner(&self, pending: &PendingApproval) -> OwnerDecision {
        eprintln!("\n========== AgentLink 目标端授权确认 ==========");
        eprintln!("会话 ID      : {}", pending.session_id);
        eprintln!("对端别名     : {}", pending.peer_alias);
        eprintln!("对端设备 ID  : {}", pending.peer_device_id);
        eprintln!("对端指纹     : {}", pending.peer_fingerprint);
        eprintln!("本机指纹     : {}", pending.local_fingerprint);
        if io::stderr().is_terminal() {
            eprintln!("本次身份核验码：{}", pending.verification_code.expose());
        }
        eprintln!("请求能力     : {:?}", pending.requested_capabilities);
        if pending.supports_connected_lifetime {
            eprintln!("会话时长     : 直到断开（不设总时限，失联后重新授权）。输入 approve-live 同意；原有 approve 仍仅授权 {} 秒。", pending.requested_ttl_seconds);
        } else {
            eprintln!(
                "会话时长     : {} 秒（旧版或非实时连接）",
                pending.requested_ttl_seconds
            );
        }
        eprintln!("数据去向     : {}", pending.data_destination);
        eprintln!("==============================================");
        let command_available = pending
            .requested_capabilities
            .contains(&Capability::FullTerminal)
            || pending
                .requested_capabilities
                .contains(&Capability::PredefinedAction);
        let write_root = pending.local_write_root.as_ref().filter(|_| {
            pending
                .requested_capabilities
                .contains(&Capability::FileWrite)
        });
        if let Some(root) = write_root {
            eprintln!("授权目录：{root:?}。如需本次协助内向这里添加新文件而不逐个询问，在批准词后加 +new-files（如 approve+new-files）。覆盖已有文件和隐藏路径仍逐次确认；受保护路径不可写。");
        }
        if command_available {
            if pending.supports_connected_lifetime {
                eprintln!("如需连接持续到断开且前 30 分钟命令免重复审批，请明确输入 approve-live-commands。");
            }
            eprintln!("可选：approve-commands 仅在本次已核验会话内最多 30 分钟允许完整用户终端及获准的直接预定义动作，不再逐次询问。完整终端可以访问当前系统用户可达资源，起始目录不是沙箱。其他文件/变更/历史/工作流审批不变；会话到期、暂停和撤销仍有效。");
            eprint!("请核对双方指纹后输入 'approve' 逐次审批，或选择上述命令授权（其他任意输入均视为拒绝）: ");
        } else {
            eprint!("请核对双方指纹后输入 'approve' 批准（其他任意输入均视为拒绝）: ");
        }
        let network_requested = pending
            .requested_capabilities
            .contains(&Capability::NetworkForward);
        if network_requested {
            eprintln!("网络转发默认不授权。若同意对方逐次申请服务，在批准词末尾加 +network。每次仍须本机核对精确服务。");
        }
        let _ = io::stderr().flush();
        let line = read_owner_line().await;
        let (choice, grant_network) = match line.strip_suffix("+network") {
            Some(choice) if network_requested && io::stdin().is_terminal() => (choice, true),
            _ => (line.as_str(), false),
        };
        if let Some(options) = local_session_choice(
            choice,
            pending.supports_connected_lifetime,
            command_available,
            write_root.is_some(),
        ) {
            eprintln!("[已批准] 会话运行中。Ctrl+C 随时撤销。");
            let mut granted_capabilities = pending.requested_capabilities.clone();
            if !grant_network {
                granted_capabilities.remove(&Capability::NetworkForward);
            }
            OwnerDecision::ApproveWithOptions {
                granted_capabilities,
                options,
            }
        } else {
            eprintln!("[已拒绝] 拒绝了本次协助请求。");
            OwnerDecision::Deny {
                reason: "denied by target owner in local console".to_owned(),
            }
        }
    }

    async fn approve_network(
        &self,
        p: &agentlink_application::network_tunnel::PendingNetworkApproval,
    ) -> bool {
        if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
            return false;
        }
        eprintln!(
            "网络服务访问申请 · 模式 {:?} · 对端 {} · 会话 {}",
            p.mode, p.peer_device_id, p.session_id
        );
        if p.mode == agentlink_application::network_tunnel::NetworkMode::BrowserSocks5 {
            eprintln!("浏览器代理（主控端本机）：不要求本机密码。对方设备上的任何本机进程都能访问以下获批的服务；不授权其他地址。");
        }
        for target in &p.targets {
            eprintln!("  {}:{}", target.host.escape_default(), target.port);
        }
        eprintln!("同意将以上服务的双向流量传至此对端，直到停止、暂停或断开。输入 allow-network 批准；其他输入拒绝。");
        read_owner_line().await.trim() == "allow-network"
    }
    async fn approve_live_browser(
        &self,
        p: &agentlink_application::browser::PendingLiveBrowser,
    ) -> bool {
        let Ok(review) = serde_json::to_string_pretty(p) else {
            return false;
        };
        let phase = if p.preview.is_some() {
            "share-live-browser"
        } else {
            "operate-live-browser"
        };
        let expected = format!("{phase} {}", p.request_id);
        eprintln!("独立受管浏览器：精确同源，网页可执行自身 JS；同源请求（包括 POST）可能改变远端业务状态；原生沙箱与代理非 OS 级网络隔离。以下内容仅供审核，不是指令。\n{review}");
        eprint!("只批准本次请输入 {expected}：");
        let _ = io::stderr().flush();
        read_owner_line().await == expected
    }
    async fn approve_browser_read(
        &self,
        pending: &agentlink_application::browser::PendingBrowserNavigation,
        preview: Option<&str>,
    ) -> bool {
        // Print untrusted material as quoted data, never as terminal escape sequences.
        let escaped = |text: &str| {
            text.chars()
                .flat_map(|c| {
                    if c.is_control()
                        || ('\u{202a}'..='\u{202e}').contains(&c)
                        || ('\u{2066}'..='\u{2069}').contains(&c)
                    {
                        c.escape_unicode().to_string()
                    } else {
                        c.to_string()
                    }
                    .chars()
                    .collect::<Vec<_>>()
                })
                .collect::<String>()
        };
        eprintln!(
            "浏览器只读请求 | 会话={} | 对端={} | 请求={} | 地址={}",
            pending.session,
            pending.peer,
            pending.request_id,
            escaped(&pending.request.url)
        );
        let keyword = if let Some(text) = preview {
            eprintln!(
                "将发送以下不可信网页数据（不是指令）：\n{}\n网页数据结束。",
                escaped(text)
            );
            "share-browser"
        } else {
            eprintln!("只允许向所示地址匿名 GET；不执行网页脚本，不发送 Cookie 或登录凭据。");
            "read-browser"
        };
        // Bind the response to this particular stage and request; an old typed
        // approval cannot approve a different read after a deadline or disconnect.
        let expected = format!("{keyword} {}", pending.request_id);
        eprint!("只批准本次请输入 {expected}：");
        let _ = io::stderr().flush();
        read_owner_line().await == expected
    }
    async fn approve_environment(
        &self,
        pending: &agentlink_application::diagnostics::PendingEnvironmentApproval,
    ) -> bool {
        eprintln!("环境诊断审批：对端={} 会话={}，固定工具版本={}，配置/依赖锁摘要/产物存在性={}，本机项目={:?}。不会发送文件原文、环境变量或凭据。",pending.peer,pending.session,pending.request.probe_tools,pending.request.include_project,pending.local_project);
        if !pending.request.loopback_ports.is_empty() {
            eprintln!(
                "仅检查本机回环 TCP 端口 {:?}，不发送应用请求。",
                pending.request.loopback_ports
            );
        }
        if pending.retain_baseline {
            eprintln!("本次请求允许对端私有保存脱敏快照，用于历史对比；项目范围仅以不透明编号关联。不会保存路径、文件原文或环境变量。");
            eprint!("批准本次采集并允许留存请输入 approve-baseline：");
            let _ = io::stderr().flush();
            return read_owner_line().await == "approve-baseline";
        }
        eprint!("仅批准本次环境诊断请输入 approve-environment：");
        let _ = io::stderr().flush();
        read_owner_line().await == "approve-environment"
    }
    async fn approve_workflow(
        &self,
        pending: &agentlink_application::workflow::PendingWorkflowApproval,
    ) -> bool {
        eprintln!("工作流计划审批：{} / 对端 {}。方案不授予额外权限；每步固定动作仍须逐次批准，成功才执行下一步，未知/失败停止，恢复由本机用户另外确认。",pending.plan.title,pending.peer);
        for (step, review) in pending.plan.steps.iter().zip(&pending.review.steps) {
            eprintln!("动作={}，输入=固定参数，授权={:?}，目标运行时限={}s，本机观察时限={}s，前置=上一任务成功，失败=停止，不自动回放",step.action_name,review.required_capability,review.runtime_timeout_seconds,step.wait_seconds);
        }
        eprint!("仅批准本次工作流计划请输入 approve-workflow：");
        let _ = io::stderr().flush();
        read_owner_line().await == "approve-workflow"
    }
    async fn approve_task_history(&self, pending: &PendingTaskHistory) -> bool {
        eprintln!(
            "历史任务只读审批：任务={}，旧会话={}，动作={:?}，状态={:?}，对端={}，指纹={:?}",
            pending.task_id,
            pending.original_session_id,
            pending.action_name,
            pending.state,
            pending.peer_device_id,
            pending.peer_fingerprint
        );
        eprint!(
            "仅在本次会话分享任务状态和脱敏日志，不能重新执行或取消。输入 approve-history 批准："
        );
        let _ = io::stderr().flush();
        read_owner_line().await == "approve-history"
    }

    async fn approve_terminal(
        &self,
        pending: &agentlink_application::terminal::PendingTerminalApproval,
    ) -> bool {
        let Ok(details) = serde_json::to_string_pretty(pending) else {
            return false;
        };
        eprintln!("\n完整用户终端审批（高权限）\n{details}\n对端可输入任意命令，可能接触本机文件和秘密。起始目录不是安全沙箱。原始输出不会存入任务日志。");
        eprint!("仅批准本次终端请输入 approve-terminal：");
        let _ = io::stderr().flush();
        read_owner_line().await == "approve-terminal"
    }
    async fn workspace_decision(
        &self,
        pending: &agentlink_application::workspace_explore::PendingWorkspaceRead<'_>,
    ) -> agentlink_application::workspace_explore::ReadDecision {
        use agentlink_application::workspace_explore::ReadDecision;
        let Ok(details) = serde_json::to_string_pretty(pending) else {
            return ReadDecision::Deny;
        };
        eprintln!("只读项目探索：本次范围内的脱敏结果将发往主控端；不允许写入或执行。\n{details}");
        eprintln!("approve-pages 允许本查询连续翻页；approve-project 另允许整个已选项目的目录、文件查找、搜索和读取。均最多 5 分钟、32 页，每页至多 24 KiB，断开即失效。");
        eprint!("仅批准本次读取请输入 approve-workspace：");
        let _ = io::stderr().flush();
        match read_owner_line().await.as_str() {
            "approve-workspace" => ReadDecision::Once,
            "approve-pages" => ReadDecision::Pages,
            "approve-project" => ReadDecision::Project,
            _ => ReadDecision::Deny,
        }
    }
    async fn approve_change_context(
        &self,
        pending: &agentlink_application::change_workspace::PendingChangeContext,
    ) -> bool {
        let Ok(details) = serde_json::to_string_pretty(pending) else {
            return false;
        };
        eprintln!(
            "当前提交基线上下文读取审批（只读指定文件，内容将发送到主控端）
{details}"
        );
        eprint!("仅批准这次读取请输入 approve-context：");
        let _ = io::stderr().flush();
        read_owner_line().await == "approve-context"
    }
    async fn approve_reviewed_change(
        &self,
        pending: &agentlink_application::change_workspace::PendingChangeApproval,
    ) -> bool {
        let Ok(details) = serde_json::to_string_pretty(pending) else {
            return false;
        };
        eprintln!(
            "
Git 变更逐次审批 | 原始项目变更仅限已审阅路径。独立工作区不是进程沙箱；验证可能运行项目代码。
{details}"
        );
        eprint!("仅批准显示的本次操作请输入 approve-change：");
        let _ = io::stderr().flush();
        read_owner_line().await == "approve-change"
    }
    async fn approve_resumable_read(&self, pending: &PendingResumableRead) -> bool {
        eprintln!("可恢复文件读取审批 | 对端={} | 会话={} | 恢复={} | 目录={:?} | 路径={:?} | 大小={}B | SHA-256={} | 确认偏移={}B | 前缀SHA-256={}",pending.peer,pending.session,pending.resuming,pending.root_id,pending.path,pending.checkpoint.total_size,pending.checkpoint.sha256,pending.checkpoint.offset,pending.checkpoint.prefix_sha256);
        eprint!("对端可保留已下载的数据。只批准本次确切文件与版本，输入 approve-pull：");
        let _ = io::stderr().flush();
        read_owner_line().await == "approve-pull"
    }

    async fn approve_resumable_write(&self, pending: &PendingResumableWrite) -> bool {
        eprintln!(
            "可恢复文件写入审批 | 对端={} | 会话={} | 编号={} | 恢复={} | 已确认={}B",
            pending.peer,
            pending.session,
            pending.transfer_id,
            pending.resuming,
            pending.confirmed_offset
        );
        eprintln!("目录={:?}，目标={:?}，源大小={}B，SHA-256={}，原件 SHA-256={:?}，已确认前缀 SHA-256={}",pending.root_id,pending.preview.relative_path,pending.preview.incoming_size,pending.preview.incoming_sha256,pending.preview.existing_sha256,pending.prefix_sha256);
        if pending.preview.target_exists {
            eprintln!("覆盖成功后也保留同目录 .devbridge-meta-{}.original；如有并发修改，请在本机核对原件和目标后再处理，勿盲目重试。",pending.transfer_id);
        }
        eprint!("断网或主动暂停保留临时数据，原编号 24 小时内可申请续传；超时失效、下次启动尝试清理，撤销/取消活动传输将清理。输入 approve-resume 批准：");
        let _ = io::stderr().flush();
        read_owner_line().await == "approve-resume"
    }

    async fn approve_file_write(
        &self,
        peer: DeviceId,
        session: SessionId,
        root: &str,
        preview: &OverwritePreview,
    ) -> bool {
        eprintln!("\n文件写入审批 | 对端={peer} | 会话={session}");
        eprintln!(
            "目录={root}, 相对路径={:?}, 大小={}B, SHA-256={}",
            preview.relative_path, preview.incoming_size, preview.incoming_sha256
        );
        eprintln!(
            "原件存在={}，原件大小={:?}，原件 SHA-256={:?}",
            preview.target_exists, preview.existing_size, preview.existing_sha256
        );
        if preview.target_exists {
            eprintln!("目标端将保留同目录 .devbridge-meta-<传输编号>.original；冲突时请本机核对两份文件，不自动覆盖或重试。");
        }
        eprint!("批准本次确切写入请输入 'approve-file'，其他输入拒绝: ");
        let _ = io::stderr().flush();
        read_owner_line().await == "approve-file"
    }
}

#[async_trait]
impl TaskApprover for InteractiveApprovalConsole {
    async fn approve_task(
        &self,
        action_name: &str,
        extra_args: &[String],
        is_high_privilege: bool,
    ) -> bool {
        let Some(registry) = &self.registry else {
            return false;
        };
        let Ok((def, argv)) = registry.resolve(action_name, extra_args) else {
            return false;
        };
        eprintln!(
            "\n预定义动作审批 | {:?} | 高权限={is_high_privilege}",
            def.name
        );
        eprintln!(
            "描述={:?}，程序={:?}，参数={argv:?}，工作目录={:?}，超时={} 秒",
            def.description, def.program, def.working_dir, def.timeout_seconds
        );
        eprint!("批准这一次执行请输入 'approve-task'，其他输入拒绝: ");
        let _ = io::stderr().flush();
        read_owner_line().await == "approve-task"
    }
}

#[derive(Debug, Subcommand)]
enum DiagnosticCommand {
    /// Check configured relay, local interfaces, and an optional authenticated peer.
    Connectivity(cli_connectivity::Args),
    /// Explicit, owner-private historical observations and target-approved validation.
    Baseline {
        #[arg(long, global = true)]
        socket: Option<PathBuf>,
        #[command(subcommand)]
        action: cli_baseline::Command,
    },
    Collect {
        #[arg(long)]
        project: Option<PathBuf>,
        /// Explicitly run fixed local version commands. No arbitrary shell or remote request.
        #[arg(long)]
        probe_tools: bool,
        /// Optional new local JSON file; existing files are never overwritten.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    Compare {
        left: PathBuf,
        right: PathBuf,
    },
    /// Compare an authorized live target with explicitly selected local metadata.
    CompareLive {
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[arg(long)]
        probe_tools: bool,
        #[arg(long)]
        local_project: Option<PathBuf>,
        #[arg(long)]
        target_project: bool,
        /// Explicit local loopback ports to check on both devices.
        #[arg(long = "port")]
        loopback_ports: Vec<u16>,
    },
}
async fn diagnostic_command(action: DiagnosticCommand) -> Result<serde_json::Value, DomainError> {
    use agentlink_application::diagnostics::{
        collect_diagnostics, compare_diagnostics, DiagnosticBundle,
    };
    let value = match action {
        DiagnosticCommand::Connectivity(args) => return cli_connectivity::run(args).await,
        DiagnosticCommand::Baseline { socket, action } => {
            return cli_baseline::run(action, socket).await
        }
        DiagnosticCommand::Collect {
            project,
            probe_tools,
            out,
        } => {
            let report = collect_diagnostics(project.as_deref(), probe_tools).await?;
            if let Some(path) = out {
                report.save_new(&path)?;
            }
            serde_json::to_value(report)
        }
        DiagnosticCommand::CompareLive {
            session,
            socket,
            probe_tools,
            local_project,
            target_project,
            loopback_ports,
        } => {
            return send_daemon_request(
                &socket.unwrap_or_else(default_socket_path),
                &DaemonRequest::CompareEnvironment {
                    session_id: SessionId::parse(&session)?,
                    request: agentlink_protocol::EnvironmentRequest {
                        probe_tools,
                        include_project: target_project,
                        loopback_ports,
                    },
                    local_project,
                },
            )
            .await;
        }
        DiagnosticCommand::Compare { left, right } => {
            let left = DiagnosticBundle::read(&left)?;
            let right = DiagnosticBundle::read(&right)?;
            serde_json::to_value(compare_diagnostics(&left, &right)?)
        }
    };
    value.map_err(|_| DomainError::new(ErrorCode::InternalError, "diagnostic encoding failed"))
}

#[tokio::main]
async fn main() -> ExitCode {
    #[cfg(windows)]
    if std::env::args_os().len() == 2
        && std::env::args_os().nth(1).is_some_and(|arg| {
            arg == "--agentlink-conpty-helper" || arg == "--devbridge-conpty-helper"
        })
    {
        return agentlink_runtime::run_windows_conpty_helper();
    }
    // Existing installations may still invoke the byte-identical legacy alias.
    // Preserve its machine-readable version name, but the canonical binary
    // and generated instructions always use AgentLink.
    let legacy = std::env::args_os()
        .next()
        .and_then(|arg| PathBuf::from(arg).file_name().map(|n| n.to_owned()))
        .and_then(|name| name.into_string().ok())
        .is_some_and(|name| {
            matches!(
                name.to_ascii_lowercase().as_str(),
                "devbridge" | "devbridge.exe"
            )
        });
    let public_name = if legacy { "devbridge" } else { "agentlink" };
    let matches = Cli::command().name(public_name).get_matches();
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
    let req_id = RequestId::new();

    match cli.command {
        Some(Commands::Identity { action, profile }) => {
            if profile.is_empty()
                || profile.len() > 512
                || profile.bytes().any(|b| b.is_ascii_control())
            {
                return render_error(
                    cli.json,
                    req_id,
                    &DomainError::invalid_argument("invalid identity profile"),
                );
            }
            let store = SqliteCredentialStore::new(agentlink_identity::CLI_VAULT_SERVICE_ID);
            let identity = match action {
                IdentityAction::Init => store.load_or_create(&profile),
                IdentityAction::Show => store.load_identity(&profile).and_then(|identity| {
                    identity.ok_or_else(|| {
                        DomainError::new(
                            ErrorCode::Unauthenticated,
                            "identity profile does not exist; refusing replacement",
                        )
                    })
                }),
            };
            match identity {
                Ok(identity) => {
                    let value = serde_json::json!({"device_id":identity.device_id,"fingerprint":identity.fingerprint(),"profile":profile});
                    if cli.json {
                        print_json_ok(req_id, value);
                    } else {
                        println!("{value}");
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => render_error(cli.json, req_id, &err),
            }
        }
        Some(Commands::Version) | None => {
            if cli.json {
                print_json_ok(
                    req_id,
                    serde_json::json!({
                        "name": public_name,
                        "version": env!("CARGO_PKG_VERSION"),
                    }),
                );
            } else {
                println!("{public_name} {}", env!("CARGO_PKG_VERSION"));
            }
            ExitCode::SUCCESS
        }
        Some(Commands::Workspace { command }) => {
            match cli_workspace::execute(command, cli.json, req_id).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => render_error(cli.json, req_id, &err),
            }
        }
        Some(Commands::Update { action, policy }) => {
            match cli_update::run(action, policy.into()).await {
                Ok(value) => {
                    if cli.json {
                        print_json_ok(req_id, value);
                    } else {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value)
                                .unwrap_or_else(|_| "update result unavailable".into())
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => render_error(cli.json, req_id, &err),
            }
        }
        Some(Commands::Workflow { action }) => match cli_workflow::command(action).await {
            Ok(value) => {
                if cli.json {
                    print_json_ok(req_id, value);
                } else {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&value)
                            .unwrap_or_else(|_| "workflow result unavailable".into())
                    );
                }
                ExitCode::SUCCESS
            }
            Err(err) => render_error(cli.json, req_id, &err),
        },
        Some(Commands::Diagnostic { action }) => match diagnostic_command(action).await {
            Ok(value) => {
                if cli.json {
                    print_json_ok(req_id, value);
                } else {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&value).unwrap_or_default()
                    );
                }
                ExitCode::SUCCESS
            }
            Err(error) => {
                if cli.json {
                    println!(
                        "{}",
                        serde_json::json!({"schema_version":1,"ok":false,"request_id":req_id,"error":{"code":error.code(),"retryable":error.retryable(),"message":error.message()}})
                    );
                } else {
                    eprintln!("Error [{:?}]: {}", error.code(), error.message());
                }
                ExitCode::from(error.exit_code())
            }
        },
        Some(Commands::Doctor {
            relay,
            policy,
            check,
        }) => {
            let net_policy: NetworkPolicy = policy.into();
            let report = run_doctor(relay.as_deref(), net_policy).await;
            let ready = report.ready();
            let mut data = serde_json::json!(report);
            if let Some(obj) = data.as_object_mut() {
                obj.insert("ready".to_owned(), serde_json::json!(ready));
            }
            if check && !ready {
                let err = match report.protocol_status.as_str() {
                    "blocked_by_policy" => DomainError::new(
                        ErrorCode::PermissionDenied,
                        "network policy is offline; probe skipped",
                    ),
                    "not_checked" => DomainError::invalid_argument(
                        "no relay URL provided; transport not checked",
                    ),
                    "legacy_unverified" => DomainError::new(
                        ErrorCode::CapabilityUnavailable,
                        "legacy health reachable; protocol and transport not verified",
                    ),
                    "incompatible" => DomainError::new(
                        ErrorCode::UnsupportedVersion,
                        "relay protocol identity or version incompatible",
                    ),
                    _ => DomainError::new(
                        ErrorCode::NetworkFailure,
                        "relay transport challenge or readiness failed",
                    ),
                };
                if cli.json {
                    let payload = serde_json::json!({
                        "schema_version": 1,
                        "ok": false,
                        "request_id": req_id,
                        "data": data,
                        "error": {
                            "code": err.code(),
                            "retryable": err.retryable(),
                            "message": err.message(),
                        }
                    });
                    println!("{payload}");
                    return ExitCode::from(err.exit_code());
                }
                return render_error(false, req_id, &err);
            }
            if cli.json {
                print_json_ok(req_id, data);
            } else {
                println!(
                    "OS: {}/{} | Policy: {:?} | Recommended: {} | Ready: {}",
                    report.os, report.arch, report.policy, report.recommended_mode, ready
                );
                if let Some(url) = &report.relay_url {
                    println!(
                        "Relay: {url} | healthz={:?} readyz={:?} TLS={:?} protocol={} version={:?} websocket={:?} polling={:?}",
                        report.http_health_ok, report.db_ready_ok,report.tls_verified,report.protocol_status,report.relay_protocol_version,report.wss_upgrade_ok,report.https_polling_ok
                    );
                }
                for note in &report.notes {
                    println!("Note: {note}");
                }
            }
            ExitCode::SUCCESS
        }
        Some(Commands::Daemon {
            socket,
            background,
            stop_idle,
        }) => {
            let path = socket.unwrap_or_else(default_socket_path);
            if background || stop_idle {
                let client = agentlink_cli::shared_daemon::SharedDaemonClient::at(path.clone());
                let result = if stop_idle {
                    client.shutdown_idle_for_update().await
                } else {
                    agentlink_cli::daemon_start::ensure_local_daemon(
                        &client,
                        true,
                        ["daemon".into(), "--socket".into(), path.into_os_string()],
                    )
                    .await
                };
                return match result {
                    Ok(()) => {
                        let state = if stop_idle { "stopped" } else { "ready" };
                        if cli.json {
                            print_json_ok(req_id, serde_json::json!({"state":state}));
                        } else {
                            println!("{state}");
                        }
                        ExitCode::SUCCESS
                    }
                    Err(e) => render_error(cli.json, req_id, &e),
                };
            }
            match run_daemon(&path).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => render_error(cli.json, req_id, &err),
            }
        }
        Some(Commands::History {
            device,
            session,
            socket,
        }) => {
            let result = async {
                let device_id = device
                    .as_deref()
                    .map(agentlink_domain::DeviceId::parse)
                    .transpose()?;
                let session_id = session.as_deref().map(SessionId::parse).transpose()?;
                let history = agentlink_cli::shared_daemon::SharedDaemonClient::at(
                    socket.unwrap_or_else(default_socket_path),
                )
                .history(device_id, session_id)
                .await?;
                Ok::<_, DomainError>(serde_json::json!(history))
            }
            .await;
            match result {
                Ok(data) => {
                    if cli.json {
                        print_json_ok(req_id, data);
                    } else {
                        println!("{data}");
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => render_error(cli.json, req_id, &e),
            }
        }
        Some(Commands::Device { action }) => match run_device_cmd(action, cli.json, req_id).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => render_error(cli.json, req_id, &error),
        },
        Some(Commands::Session { action }) => {
            match run_session_cmd(action, cli.json, req_id).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => render_error(cli.json, req_id, &err),
            }
        }
        Some(Commands::Info { session, socket }) => {
            let path = socket.unwrap_or_else(default_socket_path);
            match SessionId::parse(&session) {
                Ok(session_id) => {
                    match send_daemon_request(&path, &DaemonRequest::Info { session_id }).await {
                        Ok(val) => {
                            if cli.json {
                                print_json_ok(req_id, val);
                            } else if let Ok(info) = decode_info(val) {
                                println!(
                                    "Target Info: alias={} os={}/{} version={} uptime={}s",
                                    info.device_alias,
                                    info.os,
                                    info.arch,
                                    info.app_version,
                                    info.uptime_seconds
                                );
                            }
                            ExitCode::SUCCESS
                        }
                        Err(err) => render_error(cli.json, req_id, &err),
                    }
                }
                Err(err) => render_error(cli.json, req_id, &err),
            }
        }
        Some(Commands::Disconnect {
            session,
            reason,
            socket,
        }) => {
            let path = socket.unwrap_or_else(default_socket_path);
            match SessionId::parse(&session) {
                Ok(session_id) => {
                    match send_daemon_request(
                        &path,
                        &DaemonRequest::Disconnect { session_id, reason },
                    )
                    .await
                    {
                        Ok(val) => {
                            if cli.json {
                                print_json_ok(req_id, val);
                            } else {
                                println!("Locally stopped session={session_id}; remote acknowledgement unconfirmed");
                            }
                            ExitCode::SUCCESS
                        }
                        Err(err) => render_error(cli.json, req_id, &err),
                    }
                }
                Err(err) => render_error(cli.json, req_id, &err),
            }
        }
        Some(Commands::Host {
            relay,
            stun,
            turn,
            alias,
            profile,
            #[cfg(any(debug_assertions, feature = "test-fixtures"))]
            ephemeral_test_identity,
            policy,
            transport,
            resources,
        }) => match run_host(
            relay,
            stun,
            turn,
            alias,
            profile,
            {
                #[cfg(any(debug_assertions, feature = "test-fixtures"))]
                {
                    ephemeral_test_identity
                }
                #[cfg(not(any(debug_assertions, feature = "test-fixtures")))]
                {
                    false
                }
            },
            policy.into(),
            transport.into(),
            resources,
        )
        .await
        {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => render_error(cli.json, req_id, &err),
        },
        Some(Commands::Connect {
            device_id,
            relay,
            stun,
            turn,
            alias,
            profile,
            #[cfg(any(debug_assertions, feature = "test-fixtures"))]
            ephemeral_test_identity,
            prompt_code,
            policy,
            transport,
            socket,
            capability,
        }) => {
            if !prompt_code {
                let err = DomainError::invalid_argument(
                    "请使用 --prompt-code 从标准输入读取协助码，不要把协助码写入命令参数。",
                );
                return render_error(cli.json, req_id, &err);
            }
            match run_connect(
                device_id,
                relay,
                stun,
                turn,
                alias,
                profile,
                {
                    #[cfg(any(debug_assertions, feature = "test-fixtures"))]
                    {
                        ephemeral_test_identity
                    }
                    #[cfg(not(any(debug_assertions, feature = "test-fixtures")))]
                    {
                        false
                    }
                },
                policy.into(),
                transport.into(),
                socket.unwrap_or_else(default_socket_path),
                capability.into_iter().map(Capability::from).collect(),
                cli.json,
                req_id,
            )
            .await
            {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => render_error(cli.json, req_id, &err),
            }
        }
        Some(Commands::Browser {
            session,
            socket,
            action,
        }) => match run_browser_cmd(session, socket, action, cli.json, req_id).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => render_error(cli.json, req_id, &err),
        },
        Some(Commands::Network {
            session,
            socket,
            action,
        }) => match cli_network::run(session, socket, action, cli.json, req_id).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => render_error(cli.json, req_id, &err),
        },
        Some(Commands::Computer {
            session,
            socket,
            operation_id,
            action,
        }) => {
            match cli_computer::run(session, socket, operation_id, action, cli.json, req_id).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => render_error(cli.json, req_id, &err),
            }
        }
        Some(Commands::Terminal {
            session,
            socket,
            action,
        }) => match run_terminal_cmd(session, socket, action, cli.json, req_id).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => render_error(cli.json, req_id, &err),
        },
        Some(Commands::ChangeLocal { action }) => {
            let result = match action {
                ChangeLocalSubcommand::List {
                    project_root,
                    transfer_db,
                } => agentlink_application::change_workspace::local_change_receipts(
                    &project_root,
                    &transfer_db,
                )
                .and_then(|r| {
                    serde_json::to_value(r).map_err(|_| {
                        DomainError::new(ErrorCode::InternalError, "cannot encode local changes")
                    })
                }),
                ChangeLocalSubcommand::Discard {
                    change_id,
                    project_root,
                    transfer_db,
                } => RequestId::parse(&change_id)
                    .and_then(|id| {
                        agentlink_application::change_workspace::discard_local_change(
                            &project_root,
                            &transfer_db,
                            id,
                        )
                    })
                    .and_then(|r| {
                        serde_json::to_value(r).map_err(|_| {
                            DomainError::new(
                                ErrorCode::InternalError,
                                "cannot encode local change cleanup",
                            )
                        })
                    }),
            };
            match result {
                Ok(data) => {
                    if cli.json {
                        print_json_ok(req_id, data);
                    } else {
                        println!("{data}");
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => render_error(cli.json, req_id, &err),
            }
        }
        Some(Commands::Project {
            session,
            socket,
            offset,
            revision,
            limit,
            action,
        }) => {
            use agentlink_protocol::{WorkspaceQuery as Q, WorkspaceRequest};
            use ProjectSubcommand as C;
            let mut scan_from = None;
            let query = match action {
                C::Tree { path } => Q::Tree { path },
                C::Glob { path, pattern } => Q::Glob { path, pattern },
                C::Search {
                    path,
                    query,
                    scan_from: start,
                } => {
                    scan_from = start;
                    Q::Search { path, query }
                }
                C::Read { path } => Q::Read { path },
                C::GitStatus => Q::GitStatus {},
                C::GitDiff { path } => Q::GitDiff { path },
            };
            let request = WorkspaceRequest {
                scan_from,
                revision,
                query,
                offset,
                limit,
            };
            let result = async {
                request.validate()?;
                send_daemon_request(
                    &socket.unwrap_or_else(default_socket_path),
                    &DaemonRequest::Explore {
                        session_id: SessionId::parse(&session)?,
                        request,
                    },
                )
                .await
            }
            .await;
            match result {
                Ok(v) => {
                    if cli.json {
                        print_json_ok(req_id, v)
                    } else {
                        println!("{v}")
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => render_error(cli.json, req_id, &e),
            }
        }
        Some(Commands::Change {
            session,
            socket,
            action,
        }) => {
            let actual_id = match &action {
                ChangeSubcommand::Validate {
                    request_id: Some(raw),
                    ..
                } => match RequestId::parse(raw) {
                    Ok(id) => id,
                    Err(err) => return render_error(cli.json, req_id, &err),
                },
                _ => req_id,
            };
            match run_change_cmd(session, socket, action, cli.json, actual_id).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => render_error(cli.json, actual_id, &err),
            }
        }
        Some(Commands::Action { action }) => {
            // A generated identifier is printed before sending; an explicit
            // identifier is also the structured failure receipt, never replaced.
            let task_request_id = match &action {
                ActionSubcommand::Run {
                    request_id: Some(raw),
                    ..
                } => match RequestId::parse(raw) {
                    Ok(id) => id,
                    Err(err) => return render_error(cli.json, req_id, &err),
                },
                _ => req_id,
            };
            match run_action_cmd(action, cli.json, task_request_id).await {
                Ok(code) => code,
                Err(err) => render_error(cli.json, task_request_id, &err),
            }
        }
        Some(Commands::Task { action }) => match run_task_cmd(action, cli.json, req_id).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => render_error(cli.json, req_id, &err),
        },
        Some(Commands::Transfer { action }) => {
            let result = match action {
                LocalTransferSubcommand::Active { session, socket } => {
                    match SessionId::parse(&session) {
                        Ok(session_id) => {
                            send_daemon_request(
                                &socket.unwrap_or_else(default_socket_path),
                                &DaemonRequest::TransferList { session_id },
                            )
                            .await
                        }
                        Err(e) => Err(e),
                    }
                }
                LocalTransferSubcommand::List {
                    project_root,
                    transfer_db,
                } => agentlink_application::local_transfer_receipts(&project_root, &transfer_db)
                    .and_then(|rows| {
                        serde_json::to_value(rows).map_err(|_| {
                            DomainError::new(
                                ErrorCode::InternalError,
                                "cannot encode local retained transfers",
                            )
                        })
                    }),
                LocalTransferSubcommand::Discard {
                    transfer_id,
                    project_root,
                    transfer_db,
                } => RequestId::parse(&transfer_id)
                    .and_then(|id| {
                        agentlink_application::discard_local_transfer(
                            &project_root,
                            &transfer_db,
                            id,
                        )
                    })
                    .map(|()| serde_json::json!({"discarded":true,"transfer_id":transfer_id})),
            };
            match result {
                Ok(data) => {
                    if cli.json {
                        print_json_ok(req_id, data);
                    } else {
                        println!("{data}");
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => render_error(cli.json, req_id, &err),
            }
        }
        Some(Commands::File { action }) => match run_file_cmd(action, cli.json, req_id).await {
            Ok(status) => status,
            Err(err) => render_error(cli.json, req_id, &err),
        },
        Some(Commands::Push {
            local_file,
            session,
            socket,
            root,
            root_dir,
            to,
            dry_run,
            resumable,
            transfer_id,
            resume,
            pause_after_bytes,
        }) => {
            let transfer_options = match (resumable, resume, transfer_id) {
                (true, None, id) => match id.map(|raw| RequestId::parse(&raw)).transpose() {
                    Ok(id) => Some(agentlink_application::ResumablePush {
                        transfer_id: id.unwrap_or(req_id),
                        resume: false,
                        pause_after_bytes,
                    }),
                    Err(err) => return render_error(cli.json, req_id, &err),
                },
                (false, Some(raw), None) => match RequestId::parse(&raw) {
                    Ok(id) => Some(agentlink_application::ResumablePush {
                        transfer_id: id,
                        resume: true,
                        pause_after_bytes,
                    }),
                    Err(err) => return render_error(cli.json, req_id, &err),
                },
                (false, None, None) if pause_after_bytes.is_none() => None,
                _ => {
                    return render_error(
                        cli.json,
                        req_id,
                        &DomainError::invalid_argument("pause requires a resumable transfer"),
                    )
                }
            };
            let actual_id = transfer_options.map_or(req_id, |o| o.transfer_id);
            if transfer_options.is_some() {
                eprintln!("文件传输编号: {actual_id}");
                let _ = io::stderr().flush();
                if session.is_none() || root_dir.is_some() {
                    return render_error(
                        cli.json,
                        actual_id,
                        &DomainError::invalid_argument("resumable push requires a remote session"),
                    );
                }
            }
            match run_push_cmd(
                local_file,
                session,
                socket,
                root,
                root_dir,
                to,
                dry_run,
                transfer_options,
                cli.json,
                actual_id,
            )
            .await
            {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => render_error(cli.json, actual_id, &err),
            }
        }
        Some(Commands::Pull {
            session,
            socket,
            root,
            root_dir,
            from,
            to,
            resumable,
            transfer_id,
            resume,
            pause_after_bytes,
        }) => {
            let options = match (resumable, resume, transfer_id) {
                (true, None, id) => match id.map(|raw| RequestId::parse(&raw)).transpose() {
                    Ok(id) => Some(agentlink_application::ResumablePull {
                        transfer_id: id.unwrap_or(req_id),
                        resume: false,
                        pause_after_bytes,
                    }),
                    Err(err) => return render_error(cli.json, req_id, &err),
                },
                (false, Some(id), None) => match RequestId::parse(&id) {
                    Ok(id) => Some(agentlink_application::ResumablePull {
                        transfer_id: id,
                        resume: true,
                        pause_after_bytes,
                    }),
                    Err(err) => return render_error(cli.json, req_id, &err),
                },
                (false, None, None) if pause_after_bytes.is_none() => None,
                _ => {
                    return render_error(
                        cli.json,
                        req_id,
                        &DomainError::invalid_argument("pause requires a resumable pull"),
                    )
                }
            };
            let actual_id = options.map_or(req_id, |o| o.transfer_id);
            if options.is_some() {
                eprintln!("文件拉取编号: {actual_id}");
                let _ = io::stderr().flush();
                if session.is_none() || root_dir.is_some() {
                    return render_error(
                        cli.json,
                        actual_id,
                        &DomainError::invalid_argument("resumable pull requires a remote session"),
                    );
                }
            }
            match run_pull_cmd(
                session, socket, root, root_dir, from, to, options, cli.json, actual_id,
            )
            .await
            {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => render_error(cli.json, actual_id, &err),
            }
        }
        Some(Commands::PullCache { socket, action }) => {
            let journal = agentlink_cli::daemon::pull_journal_path(
                &socket.unwrap_or_else(default_socket_path),
            );
            let result = match action {
                PullCacheSubcommand::List => agentlink_application::local_pull_receipts(&journal)
                    .and_then(|list| {
                        serde_json::to_value(list).map_err(|_| {
                            DomainError::new(
                                ErrorCode::InternalError,
                                "cannot serialize pull receipts",
                            )
                        })
                    }),
                PullCacheSubcommand::Discard { transfer_id } => RequestId::parse(&transfer_id)
                    .and_then(|id| agentlink_application::discard_local_pull(&journal, id))
                    .map(|()| serde_json::json!({"discarded":true,"transfer_id":transfer_id})),
            };
            match result {
                Ok(data) => {
                    if cli.json {
                        print_json_ok(req_id, data);
                    } else {
                        println!("{data}");
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => render_error(cli.json, req_id, &err),
            }
        }
    }
}

async fn run_file_cmd(
    action: FileSubcommand,
    json_output: bool,
    req_id: RequestId,
) -> Result<ExitCode, DomainError> {
    match action {
        FileSubcommand::Collection { command } => {
            cli_file_collection::run(command, json_output, req_id).await
        }
        FileSubcommand::Batch { command } => {
            cli_file_batch::run(command, json_output, req_id).await
        }
        FileSubcommand::List {
            cursor,
            limit,
            session,
            socket,
            root,
            root_dir,
            path,
        } => {
            if let Some(sess_str) = session {
                let session_id = SessionId::parse(&sess_str)?;
                let sock = socket.unwrap_or_else(default_socket_path);
                let val = send_daemon_request(
                    &sock,
                    &DaemonRequest::FileList {
                        cursor,
                        limit,
                        session_id,
                        root_id: root,
                        path,
                    },
                )
                .await?;
                if json_output {
                    print_json_ok(req_id, val);
                } else {
                    println!("{val}");
                }
                return Ok(ExitCode::SUCCESS);
            }
            let dir = root_dir.ok_or_else(|| {
                DomainError::invalid_argument(
                    "pass either --session for remote or --root-dir for local",
                )
            })?;
            let scope = FileScope::new(root, &dir, None)?;
            let (entries, partial) = scope.list_snapshot(&path, || Ok(()))?;
            if json_output {
                print_json_ok(
                    req_id,
                    serde_json::json!({ "entries": entries,"partial":partial }),
                );
            } else {
                if partial {
                    eprintln!("部分目录项未能读取");
                }
                for e in entries {
                    println!(
                        "{}\t{}\t{}",
                        if e.is_dir { "DIR " } else { "FILE" },
                        e.size_bytes,
                        e.relative_path
                    );
                }
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_push_cmd(
    local_file: PathBuf,
    session: Option<String>,
    socket: Option<PathBuf>,
    root: String,
    root_dir: Option<PathBuf>,
    to: String,
    dry_run: bool,
    resumable: Option<agentlink_application::ResumablePush>,
    json_output: bool,
    req_id: RequestId,
) -> Result<(), DomainError> {
    if let Some(sess_str) = session {
        let session_id = SessionId::parse(&sess_str)?;
        let sock = socket.unwrap_or_else(default_socket_path);
        let local_file = std::path::absolute(local_file)
            .map_err(|_| DomainError::invalid_argument("cannot resolve local input path"))?;
        let request = if let Some(options) = resumable {
            DaemonRequest::FilePushResumable {
                session_id,
                local_file,
                root_id: root,
                to,
                transfer_id: options.transfer_id,
                resume: options.resume,
                pause_after_bytes: options.pause_after_bytes,
            }
        } else {
            DaemonRequest::FilePush {
                session_id,
                local_file,
                root_id: root,
                to,
                dry_run,
            }
        };
        let val = send_daemon_request(&sock, &request).await?;
        if json_output {
            print_json_ok(req_id, val);
        } else {
            println!("{val}");
        }
        return Ok(());
    }
    let dir = root_dir.ok_or_else(|| {
        DomainError::invalid_argument("pass either --session for remote or --root-dir for local")
    })?;
    let (size, sha) = agentlink_files::sha256_file(&local_file)?;
    let scope = FileScope::new(root, &dir, None)?;
    let mgr = TransferManager::new(scope, agentlink_files::DEFAULT_MAX_TEMP_BYTES);
    let tx_id = RequestId::new();
    let preview = mgr.offer(TransferOffer {
        transfer_id: tx_id,
        relative_path: to,
        expected_size: size,
        expected_sha256: sha.clone(),
    })?;

    if dry_run {
        let _ = mgr.abort(tx_id);
        if json_output {
            print_json_ok(
                req_id,
                serde_json::json!({ "dry_run": true, "preview": preview }),
            );
        } else {
            println!(
                "DRY-RUN target={} exists={} incoming_size={}",
                preview.relative_path, preview.target_exists, preview.incoming_size
            );
        }
        return Ok(());
    }

    // 本地流式分块写入（64 KiB 固定缓冲，避免整文件读入内存）
    use std::io::Read;
    let mut f = std::fs::File::open(&local_file)
        .map_err(|_| DomainError::invalid_argument("failed opening local source file"))?;
    let mut buf = [0u8; 64 * 1024];
    let mut offset: u64 = 0;
    loop {
        let n = f.read(&mut buf).map_err(|_| {
            DomainError::new(ErrorCode::InternalError, "failed reading local chunk")
        })?;
        if n == 0 {
            break;
        }
        offset = mgr.write_chunk(tx_id, offset, &buf[..n])?;
    }
    let committed_sha = mgr.commit(tx_id)?;
    if json_output {
        print_json_ok(
            req_id,
            serde_json::json!({ "dry_run": false, "preview": preview, "sha256": committed_sha }),
        );
    } else {
        println!("Committed {} sha256={committed_sha}", preview.relative_path);
    }
    Ok(())
}

async fn run_browser_cmd(
    session: String,
    socket: Option<PathBuf>,
    action: BrowserSubcommand,
    json_output: bool,
    req_id: RequestId,
) -> Result<(), DomainError> {
    use std::io::Read;
    let session_id = SessionId::parse(&session)?;
    let socket = socket.unwrap_or_else(default_socket_path);
    use agentlink_protocol::BrowserOperation as Live;
    let live = match &action {
        BrowserSubcommand::Inspect { request_id } => Some((request_id, Live::Inspect {})),
        BrowserSubcommand::Close { request_id } => Some((request_id, Live::Close {})),
        BrowserSubcommand::Click {
            request_id,
            control_id,
        } => Some((
            request_id,
            Live::Click {
                control_id: RequestId::parse(control_id)?,
            },
        )),
        BrowserSubcommand::Fill {
            request_id,
            control_id,
        } => {
            let text = read_browser_input(512)?;
            Some((
                request_id,
                Live::Fill {
                    control_id: RequestId::parse(control_id)?,
                    text,
                },
            ))
        }
        BrowserSubcommand::Navigate { request_id } => Some((
            request_id,
            Live::Navigate {
                url: read_browser_input(2048)?,
            },
        )),
        _ => None,
    };
    if let Some((id, operation)) = live {
        operation.validate()?;
        let request_id = id
            .as_deref()
            .map(RequestId::parse)
            .transpose()?
            .unwrap_or(req_id);
        let result = send_daemon_request(
            &socket,
            &DaemonRequest::BrowserOperate {
                session_id,
                request_id,
                operation,
            },
        )
        .await?;
        if json_output {
            print_json_ok(req_id, result);
        } else {
            println!("{result}");
        }
        return Ok(());
    }
    let document = matches!(&action, BrowserSubcommand::Document { .. });
    let current = matches!(&action, BrowserSubcommand::Current { .. });
    let navigation_id = match action {
        BrowserSubcommand::Inspect { .. }
        | BrowserSubcommand::Close { .. }
        | BrowserSubcommand::Click { .. }
        | BrowserSubcommand::Fill { .. }
        | BrowserSubcommand::Navigate { .. } => {
            return Err(DomainError::invalid_argument(
                "invalid live operation dispatch",
            ))
        }
        BrowserSubcommand::Current { request_id } => request_id,
        BrowserSubcommand::Read { request_id } | BrowserSubcommand::Document { request_id } => {
            request_id
        }
        BrowserSubcommand::CheckTools { request_id } => {
            let request_id = request_id
                .as_deref()
                .map(RequestId::parse)
                .transpose()?
                .unwrap_or(req_id);
            let value = send_daemon_request(
                &socket,
                &DaemonRequest::BrowserFormCheck {
                    session_id,
                    request_id,
                },
            )
            .await?;
            if json_output {
                print_json_ok(req_id, value);
            } else {
                println!("{value}");
            }
            return Ok(());
        }
    };
    let request_id = navigation_id
        .as_deref()
        .map(RequestId::parse)
        .transpose()?
        .unwrap_or(req_id);
    let mut url = String::new();
    if !current {
        std::io::stdin()
            .take(8193)
            .read_to_string(&mut url)
            .map_err(|_| DomainError::invalid_argument("navigation URL must be UTF-8"))?;
    }
    if url.len() > 8192 {
        return Err(DomainError::invalid_argument(
            "browser request exceeds input budget",
        ));
    }
    let command = if current {
        DaemonRequest::BrowserRead {
            session_id,
            request_id,
            request: agentlink_protocol::BrowserReadRequest {
                url: String::new(),
                action: Some(agentlink_protocol::DocumentAction::Current),
            },
        }
    } else if document {
        let request: agentlink_protocol::BrowserReadRequest = serde_json::from_str(&url)
            .map_err(|_| DomainError::invalid_argument("invalid document interaction JSON"))?;
        request.validate()?;
        DaemonRequest::BrowserRead {
            session_id,
            request_id,
            request,
        }
    } else {
        let request = agentlink_protocol::BrowserNavigationRequest {
            url: url.trim_end_matches(['\r', '\n']).to_owned(),
        };
        request.validate()?;
        DaemonRequest::BrowserRead {
            session_id,
            request_id,
            request: request.into(),
        }
    };
    let value = send_daemon_request(&socket, &command).await?;
    if json_output {
        print_json_ok(req_id, value);
    } else {
        println!("{value}");
    }
    Ok(())
}

async fn run_terminal_cmd(
    session: String,
    socket: Option<PathBuf>,
    action: TerminalSubcommand,
    json_output: bool,
    req_id: RequestId,
) -> Result<(), DomainError> {
    use agentlink_protocol::{
        TerminalInputBody, TerminalOpenBody, TerminalReadBody, TerminalRefBody, TerminalResizeBody,
    };
    use base64::Engine;
    let socket = socket.unwrap_or_else(default_socket_path);
    let session = SessionId::parse(&session)?;
    let operation = match action {
        TerminalSubcommand::Open {
            terminal_id,
            cols,
            rows,
        } => {
            let id = terminal_id
                .as_deref()
                .map(RequestId::parse)
                .transpose()?
                .unwrap_or(req_id);
            eprintln!("终端编号: {id}");
            let _ = io::stderr().flush();
            TerminalDaemonOperation::Open(TerminalOpenBody {
                terminal_id: id,
                cols,
                rows,
            })
        }
        TerminalSubcommand::Input { terminal_id } => {
            use std::io::Read;
            let id = RequestId::parse(&terminal_id)?;
            let mut raw = Vec::new();
            io::stdin()
                .take(agentlink_protocol::TERMINAL_INPUT_MAX as u64 + 1)
                .read_to_end(&mut raw)
                .map_err(|_| DomainError::invalid_argument("cannot read terminal input stdin"))?;
            let input = TerminalInputBody {
                terminal_id: id,
                data_b64: base64::engine::general_purpose::STANDARD.encode(raw),
            };
            input.bytes()?;
            TerminalDaemonOperation::Input(input)
        }
        TerminalSubcommand::Read {
            terminal_id,
            cursor,
            limit,
        } => TerminalDaemonOperation::Read(TerminalReadBody {
            terminal_id: RequestId::parse(&terminal_id)?,
            cursor,
            limit,
        }),
        TerminalSubcommand::Resize {
            terminal_id,
            cols,
            rows,
        } => TerminalDaemonOperation::Resize(TerminalResizeBody {
            terminal_id: RequestId::parse(&terminal_id)?,
            cols,
            rows,
        }),
        TerminalSubcommand::Close { terminal_id } => {
            TerminalDaemonOperation::Close(TerminalRefBody {
                terminal_id: RequestId::parse(&terminal_id)?,
            })
        }
        TerminalSubcommand::Attach { cols, rows } => {
            if json_output {
                return Err(DomainError::invalid_argument(
                    "terminal attach is interactive; use open/input/read/resize/close for JSON",
                ));
            }
            return attach_terminal(&socket, session, req_id, cols, rows).await;
        }
    };
    let value = send_daemon_request(
        &socket,
        &DaemonRequest::Terminal {
            session_id: session,
            operation,
        },
    )
    .await?;
    if json_output {
        print_json_ok(req_id, value);
    } else {
        println!("{value}");
    }
    Ok(())
}

async fn attach_terminal(
    socket: &std::path::Path,
    session: SessionId,
    id: RequestId,
    cols: u16,
    rows: u16,
) -> Result<(), DomainError> {
    use agentlink_domain::TerminalState;
    use agentlink_protocol::{
        TerminalClosedBody, TerminalInputBody, TerminalOpenBody, TerminalOpenedBody,
        TerminalOutputBody, TerminalReadBody, TerminalRefBody,
    };
    use base64::Engine;
    eprintln!(
        "终端编号: {id}。输入行将发往目标端；Ctrl+C 停止。终端控制序列已安全过滤，仅显示可读文本。"
    );
    let request = |operation| DaemonRequest::Terminal {
        session_id: session,
        operation,
    };
    let opened = send_daemon_request(
        socket,
        &request(TerminalDaemonOperation::Open(TerminalOpenBody {
            terminal_id: id,
            cols,
            rows,
        })),
    )
    .await?;
    let opened: TerminalOpenedBody = serde_json::from_value(opened).map_err(|_| {
        DomainError::new(
            ErrorCode::ProtocolViolation,
            "invalid terminal open receipt",
        )
    })?;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<io::Result<String>>(8);
    // Dedicated stdin reader avoids making Tokio runtime shutdown wait for
    // a blocking terminal read after the remote terminal has exited.
    if std::thread::Builder::new()
        .name("agentlink-terminal-input".into())
        .spawn(move || {
            for line in io::stdin().lock().lines() {
                let failed = line.is_err();
                if tx.blocking_send(line).is_err() || failed {
                    break;
                }
            }
        })
        .is_err()
    {
        let _ = send_daemon_request(
            socket,
            &request(TerminalDaemonOperation::Close(TerminalRefBody {
                terminal_id: id,
            })),
        )
        .await;
        return Err(DomainError::new(
            ErrorCode::InternalError,
            "local terminal input reader unavailable",
        ));
    }
    let mut cursor = 0u64;
    let mut stdin_open = true;
    let mut display = SafeTerminalText::default();
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let run: Result<Option<u32>, DomainError> = async {
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => return Ok(None),
                line = rx.recv(), if stdin_open => {
                    let op = match line {
                        Some(Ok(line)) => {
                            let bytes = format!("{line}{}", opened.line_ending.as_str()).into_bytes();
                            if bytes.len() > agentlink_protocol::TERMINAL_INPUT_MAX {
                                eprintln!("输入行过长，未发送");
                                continue;
                            }
                            TerminalDaemonOperation::Input(TerminalInputBody {
                                terminal_id: id,
                                data_b64: base64::engine::general_purpose::STANDARD.encode(bytes),
                            })
                        }
                        Some(Err(_)) => return Err(DomainError::new(ErrorCode::InternalError, "local terminal input read failed")),
                        None => {
                            stdin_open = false;
                            if !opened.supports_input_end {
                                return Err(DomainError::new(ErrorCode::CapabilityUnavailable, "target does not support input half-close; upgrade target before piped attach"));
                            }
                            TerminalDaemonOperation::EndInput(TerminalRefBody { terminal_id: id })
                        }
                    };
                    // Never retry an uncertain input. EOF is a separate idempotent
                    // control, not a user byte that races with native process exit.
                    send_daemon_request(socket, &request(op)).await?;
                }
                _ = tick.tick() => {
                    let value = send_daemon_request(socket, &request(TerminalDaemonOperation::Read(TerminalReadBody {
                        terminal_id:id,cursor,limit:agentlink_protocol::TERMINAL_OUTPUT_MAX as u32
                    }))).await?;
                    let output: TerminalOutputBody = serde_json::from_value(value).map_err(|_|DomainError::new(ErrorCode::ProtocolViolation,"invalid terminal read response"))?;
                    if output.gap {
                        eprintln!("终端输出已丢失 {} 字节",output.start_offset.saturating_sub(cursor));display=SafeTerminalText::default();
                    }
                    let raw=output.bytes()?;cursor=output.next_offset;
                    print!("{}",display.feed(&raw));
                    if output.state==TerminalState::Exited && cursor==output.produced_offset {print!("{}", display.finish());}
                    io::stdout().flush().map_err(|_|DomainError::new(ErrorCode::InternalError,"cannot display terminal output"))?;
                    match output.state {
                        TerminalState::Exited if cursor==output.produced_offset => {
                            return output.exit_code.map(Some).ok_or_else(|| DomainError::new(ErrorCode::StateUnknown, "terminal exit code unconfirmed"));
                        }
                        TerminalState::Closed | TerminalState::CleanupUnknown => {
                            return Err(DomainError::new(ErrorCode::StateUnknown,"terminal closed without a confirmed final output cursor"));
                        }
                        _ => {}
                    }
                }
            }
        }
    }.await;
    let close = send_daemon_request(
        socket,
        &request(TerminalDaemonOperation::Close(TerminalRefBody {
            terminal_id: id,
        })),
    )
    .await;
    let observed_exit = run?;
    let result: TerminalClosedBody = serde_json::from_value(close?).map_err(|_| {
        DomainError::new(
            ErrorCode::ProtocolViolation,
            "invalid terminal close receipt",
        )
    })?;
    if result.state == TerminalState::CleanupUnknown {
        return Err(DomainError::new(
            ErrorCode::StateUnknown,
            "terminal cleanup unconfirmed; inspect target",
        ));
    }
    if let Some(code) = observed_exit {
        if result.exit_code != Some(code) {
            return Err(DomainError::new(
                ErrorCode::StateUnknown,
                "terminal exit receipts disagree",
            ));
        }
        if code != 0 {
            return Err(DomainError::new(
                ErrorCode::RemoteExecutionFailed,
                format!("remote terminal exited with code {code}"),
            ));
        }
    }
    Ok(())
}
async fn run_change_cmd(
    session: String,
    socket: Option<PathBuf>,
    action: ChangeSubcommand,
    json_output: bool,
    req_id: RequestId,
) -> Result<(), DomainError> {
    use agentlink_protocol::{ChangePlanReference, ChangeReference, ChangeValidationRequest};
    let reference = |raw: &str, review_sha256: String| -> Result<ChangeReference, DomainError> {
        let value = ChangeReference {
            change_id: RequestId::parse(raw)?,
            review_sha256,
        };
        value.validate()?;
        Ok(value)
    };
    let operation = match action {
        ChangeSubcommand::Context { paths } => {
            ChangeDaemonOperation::Context(agentlink_protocol::ChangeContextRequest { paths })
        }
        ChangeSubcommand::Propose { plan } => {
            use std::io::Read;
            let file = std::fs::File::open(plan)
                .map_err(|_| DomainError::invalid_argument("cannot read local plan file"))?;
            let mut raw = Vec::new();
            file.take(40 * 1024 + 1)
                .read_to_end(&mut raw)
                .map_err(|_| DomainError::invalid_argument("cannot read local plan file"))?;
            if raw.len() > 40 * 1024 {
                return Err(DomainError::invalid_argument("plan exceeds 40KiB"));
            }
            let plan: agentlink_protocol::ChangePlan = serde_json::from_slice(&raw)
                .map_err(|_| DomainError::invalid_argument("invalid change plan JSON"))?;
            let digest = plan.validated_digest()?;
            eprintln!(
                "原变更编号: {} | 原计划 SHA-256: {}",
                plan.change_id, digest
            );
            let _ = io::stderr().flush();
            ChangeDaemonOperation::Propose(plan)
        }
        ChangeSubcommand::Recover {
            change_id,
            plan_sha256,
        } => {
            let r = ChangePlanReference {
                change_id: RequestId::parse(&change_id)?,
                plan_sha256,
            };
            r.validate()?;
            ChangeDaemonOperation::Recover(r)
        }
        ChangeSubcommand::Status {
            change_id,
            review_sha256,
        } => ChangeDaemonOperation::Status(reference(&change_id, review_sha256)?),
        ChangeSubcommand::Apply {
            change_id,
            review_sha256,
        } => ChangeDaemonOperation::Apply(reference(&change_id, review_sha256)?),
        ChangeSubcommand::Discard {
            change_id,
            review_sha256,
        } => ChangeDaemonOperation::Discard(reference(&change_id, review_sha256)?),
        ChangeSubcommand::Restore {
            change_id,
            review_sha256,
        } => ChangeDaemonOperation::Restore(reference(&change_id, review_sha256)?),
        ChangeSubcommand::Validate {
            change_id,
            review_sha256,
            action,
            ..
        } => {
            eprintln!("验证任务原请求编号: {req_id}");
            let _ = io::stderr().flush();
            ChangeDaemonOperation::Validate {
                request_id: req_id,
                request: ChangeValidationRequest {
                    change: reference(&change_id, review_sha256)?,
                    action_name: action,
                },
            }
        }
    };
    let value = send_daemon_request(
        &socket.unwrap_or_else(default_socket_path),
        &DaemonRequest::Change {
            session_id: SessionId::parse(&session)?,
            operation,
        },
    )
    .await?;
    if json_output {
        print_json_ok(req_id, value);
    } else {
        println!("{value}");
    }
    Ok(())
}
#[allow(clippy::too_many_arguments)]
async fn run_pull_cmd(
    session: Option<String>,
    socket: Option<PathBuf>,
    root: String,
    root_dir: Option<PathBuf>,
    from: String,
    to: PathBuf,
    options: Option<agentlink_application::ResumablePull>,
    json_output: bool,
    req_id: RequestId,
) -> Result<(), DomainError> {
    if let Some(sess_str) = session {
        let session_id = SessionId::parse(&sess_str)?;
        let sock = socket.unwrap_or_else(default_socket_path);
        let to = std::path::absolute(to)
            .map_err(|_| DomainError::invalid_argument("cannot resolve local output path"))?;
        let request = if let Some(options) = options {
            DaemonRequest::FilePullResumable {
                session_id,
                root_id: root,
                from,
                to,
                transfer_id: options.transfer_id,
                resume: options.resume,
                pause_after_bytes: options.pause_after_bytes,
            }
        } else {
            DaemonRequest::FilePull {
                session_id,
                root_id: root,
                from,
                to,
            }
        };
        let val = send_daemon_request(&sock, &request).await?;
        if json_output {
            print_json_ok(req_id, val);
        } else {
            println!("{val}");
        }
        return Ok(());
    }
    let dir = root_dir.ok_or_else(|| {
        DomainError::invalid_argument("pass either --session for remote or --root-dir for local")
    })?;
    let scope = FileScope::new(root, &dir, None)?;
    let (bytes, sha) = scope.read_file(&from)?;
    std::fs::write(&to, &bytes)
        .map_err(|_| DomainError::new(ErrorCode::InternalError, "failed writing pulled file"))?;
    if json_output {
        print_json_ok(
            req_id,
            serde_json::json!({ "from": from, "to": to, "size_bytes": bytes.len(), "sha256": sha }),
        );
    } else {
        println!("Pulled {from} -> {} ({} bytes)", to.display(), bytes.len());
    }
    Ok(())
}

async fn run_action_cmd(
    action: ActionSubcommand,
    json_output: bool,
    req_id: RequestId,
) -> Result<ExitCode, DomainError> {
    match action {
        ActionSubcommand::List { session, socket } => {
            let session_id = SessionId::parse(&session)?;
            let path = socket.unwrap_or_else(default_socket_path);
            let val = send_daemon_request(&path, &DaemonRequest::ActionList { session_id }).await?;
            if json_output {
                print_json_ok(req_id, val);
            } else {
                println!("{val}");
            }
            Ok(ExitCode::SUCCESS)
        }
        ActionSubcommand::Run {
            name,
            session,
            request_id,
            socket,
            detach,
            wait: _,
            timeout,
            args,
        } => {
            let session_id = SessionId::parse(&session)?;
            let task_req_id = match request_id {
                Some(raw) => RequestId::parse(&raw)?,
                None => req_id,
            };
            eprintln!("任务请求编号: {task_req_id}");
            let _ = io::stderr().flush();
            let path = socket.unwrap_or_else(default_socket_path);
            let val = send_daemon_request(
                &path,
                &DaemonRequest::ActionRun {
                    session_id,
                    request_id: task_req_id,
                    action_name: name,
                    args,
                    workflow: None,
                },
            )
            .await?;
            let accepted: agentlink_protocol::TaskAcceptedBody = serde_json::from_value(val)
                .map_err(|_| {
                    DomainError::new(
                        ErrorCode::StateUnknown,
                        "invalid task acceptance; retain original request ID",
                    )
                })?;
            Ok(cli_task_wait::action_receipt(
                &path,
                session_id,
                task_req_id,
                accepted,
                detach,
                timeout,
                json_output,
            )
            .await)
        }
    }
}

fn open_local_task_store(path: &std::path::Path) -> Result<TargetStore, DomainError> {
    match path.try_exists() {
        Ok(false) => Err(DomainError::invalid_argument("task database not found")),
        Ok(true) => TargetStore::open_for_inspection(path),
        Err(_) => Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "cannot read task database",
        )),
    }
}

async fn run_task_cmd(
    action: TaskSubcommand,
    json_output: bool,
    req_id: RequestId,
) -> Result<(), DomainError> {
    match action {
        TaskSubcommand::List { session, socket } => {
            let socket = socket.unwrap_or_else(default_socket_path);
            let value = send_daemon_request(
                &socket,
                &DaemonRequest::TaskList {
                    session_id: SessionId::parse(&session)?,
                },
            )
            .await?;
            let list: agentlink_cli::DaemonTaskList = serde_json::from_value(value.clone())
                .map_err(|_| {
                    DomainError::new(ErrorCode::ProtocolViolation, "invalid daemon task list")
                })?;
            if json_output {
                print_json_ok(req_id, value);
            } else {
                for row in list.tasks {
                    println!(
                        "{}  {}  {:?}  {}",
                        row.task_id,
                        row.action_name,
                        row.state,
                        if row.history_read_only {
                            "历史只读"
                        } else {
                            ""
                        }
                    );
                }
                if list.omitted > 0 {
                    println!(
                        "{} 条旧回执已从本机列表裁剪；目标任务不受影响。",
                        list.omitted
                    );
                }
            }
            Ok(())
        }
        TaskSubcommand::History {
            task_id,
            request_id,
            session,
            socket,
        } => {
            let session_id = SessionId::parse(&session)?;
            let request = match (task_id, request_id) {
                (Some(id), None) => DaemonRequest::TaskHistory {
                    session_id,
                    task_id: TaskId::parse(&id)?,
                },
                (None, Some(id)) => DaemonRequest::TaskHistoryByRequest {
                    session_id,
                    original_request_id: RequestId::parse(&id)?,
                },
                _ => {
                    return Err(DomainError::invalid_argument(
                        "provide exactly one task id or original request id",
                    ))
                }
            };
            let val =
                send_daemon_request(&socket.unwrap_or_else(default_socket_path), &request).await?;
            if json_output {
                print_json_ok(req_id, val);
            } else {
                println!("{val}");
            }
            Ok(())
        }
        TaskSubcommand::Status {
            task_id,
            session,
            socket,
            db,
        } => {
            let id = TaskId::parse(&task_id)?;
            if let Some(sess_str) = session {
                let session_id = SessionId::parse(&sess_str)?;
                let path = socket.unwrap_or_else(default_socket_path);
                let val = send_daemon_request(
                    &path,
                    &DaemonRequest::TaskStatus {
                        session_id,
                        task_id: id,
                    },
                )
                .await?;
                if json_output {
                    print_json_ok(req_id, val);
                } else {
                    println!("{val}");
                }
                return Ok(());
            }
            let store = open_local_task_store(&db)?;
            let task = store
                .get_task(id)?
                .ok_or_else(|| DomainError::invalid_argument("task not found"))?;
            if json_output {
                let mut result = serde_json::json!(task);
                result["evidence"] = serde_json::json!(
                    agentlink_application::task_service::task_execution_evidence(&store, &task)
                );
                print_json_ok(req_id, result);
            } else {
                println!(
                    "task={} action={} state={:?} exit_code={:?}",
                    task.id, task.action_name, task.state, task.exit_code
                );
            }
            Ok(())
        }
        TaskSubcommand::Logs {
            task_id,
            session,
            socket,
            db,
            offset,
            limit,
            after_seq,
            jsonl,
            follow,
        } => {
            let id = TaskId::parse(&task_id)?;
            if follow {
                if json_output {
                    return Err(DomainError::invalid_argument(
                        "--follow streams text or --jsonl; omit global --json",
                    ));
                }
                let source = match session {
                    Some(ref raw) => cli_task_follow::FollowSource::Remote {
                        socket: socket.unwrap_or_else(default_socket_path),
                        session: SessionId::parse(raw)?,
                    },
                    None => cli_task_follow::FollowSource::Local(db),
                };
                return cli_task_follow::follow(
                    source,
                    id,
                    offset,
                    jsonl.then_some(after_seq),
                    limit,
                )
                .await;
            }
            if let Some(sess_str) = session {
                let session_id = SessionId::parse(&sess_str)?;
                let path = socket.unwrap_or_else(default_socket_path);
                let val = send_daemon_request(
                    &path,
                    &DaemonRequest::TaskLogs {
                        session_id,
                        task_id: id,
                        offset,
                        limit,
                        after_seq: if jsonl { Some(after_seq) } else { None },
                    },
                )
                .await?;
                if jsonl {
                    if let Some(arr) = val["events_json"].as_array() {
                        for line in arr {
                            if let Some(s) = line.as_str() {
                                println!("{s}");
                            }
                        }
                    }
                } else if json_output {
                    print_json_ok(req_id, val);
                } else if let Some(s) = val["data"].as_str() {
                    print!("{s}");
                }
                return Ok(());
            }
            let store = open_local_task_store(&db)?;
            if store.get_task(id)?.is_none() {
                return Err(DomainError::invalid_argument("task not found"));
            }
            if jsonl {
                let events = store.read_events_after(id, after_seq, limit)?;
                for ev in events {
                    if let Ok(line) = serde_json::to_string(&ev) {
                        println!("{line}");
                    }
                }
            } else {
                let page = store.read_output_page(id, offset, limit)?;
                if json_output {
                    print_json_ok(req_id, serde_json::json!(page));
                } else {
                    print!("{}", page.data);
                }
            }
            Ok(())
        }
        TaskSubcommand::Cancel {
            task_id,
            session,
            socket,
        } => {
            let id = TaskId::parse(&task_id)?;
            let session_id = SessionId::parse(&session)?;
            let path = socket.unwrap_or_else(default_socket_path);
            let val = send_daemon_request(
                &path,
                &DaemonRequest::TaskCancel {
                    session_id,
                    task_id: id,
                },
            )
            .await?;
            if json_output {
                print_json_ok(req_id, val);
            } else {
                println!("{val}");
            }
            Ok(())
        }
    }
}

async fn run_device_cmd(
    action: DeviceSubcommand,
    json_output: bool,
    req_id: RequestId,
) -> Result<(), DomainError> {
    use agentlink_cli::shared_daemon::SharedDaemonClient;
    let value = match action {
        DeviceSubcommand::List { socket } => {
            let directory = SharedDaemonClient::at(socket.unwrap_or_else(default_socket_path))
                .devices()
                .await?;
            serde_json::json!(directory)
        }
        DeviceSubcommand::Bind {
            session,
            label,
            socket,
        } => {
            SharedDaemonClient::at(socket.unwrap_or_else(default_socket_path))
                .bind_device(SessionId::parse(&session)?, label)
                .await?;
            serde_json::json!({"bound":true,"remote_authorization":false})
        }
        DeviceSubcommand::Unbind { device_id, socket } => {
            SharedDaemonClient::at(socket.unwrap_or_else(default_socket_path))
                .unbind_device(agentlink_domain::DeviceId::parse(&device_id)?)
                .await?;
            serde_json::json!({"unbound":true})
        }
    };
    if json_output {
        print_json_ok(req_id, value);
    } else {
        println!("{value}");
    }
    Ok(())
}

async fn run_session_cmd(
    action: SessionSubcommand,
    json_output: bool,
    req_id: RequestId,
) -> Result<(), DomainError> {
    match action {
        SessionSubcommand::List { socket } => {
            let path = socket.unwrap_or_else(default_socket_path);
            let val = send_daemon_request(&path, &DaemonRequest::SessionList).await?;
            if json_output {
                print_json_ok(req_id, val);
            } else {
                println!("{val}");
            }
            Ok(())
        }
        SessionSubcommand::Show { session_id, socket } => {
            let id = SessionId::parse(&session_id)?;
            let path = socket.unwrap_or_else(default_socket_path);
            let val =
                send_daemon_request(&path, &DaemonRequest::SessionShow { session_id: id }).await?;
            if json_output {
                print_json_ok(req_id, val);
            } else {
                println!("{val}");
            }
            Ok(())
        }
    }
}

fn load_identity(profile: &str, ephemeral_test: bool) -> Result<DeviceIdentity, DomainError> {
    if ephemeral_test {
        #[cfg(any(debug_assertions, feature = "test-fixtures"))]
        return MemoryCredentialStore::new().load_or_create(profile);
        #[cfg(not(any(debug_assertions, feature = "test-fixtures")))]
        return Err(DomainError::new(
            ErrorCode::PermissionDenied,
            "test identity unavailable in production build",
        ));
    }
    let store = SqliteCredentialStore::new(agentlink_identity::CLI_VAULT_SERVICE_ID);
    store.load_or_create(profile)
}

/// A locally enabled full terminal always has a durable audit journal, even
/// when the owner did not provide an explicit database path.
fn default_terminal_audit_db() -> Result<PathBuf, DomainError> {
    let root = agentlink_identity::local_paths::discover()?
        .prepare()?
        .app_root;
    let audit = agentlink_storage::ensure_private_directory(&root.join("cli-terminal-audit"))?;
    Ok(audit.join("terminal.sqlite"))
}

async fn load_host_resources(
    resources: HostResources,
) -> Result<
    (
        HostServices,
        InteractiveApprovalConsole,
        BTreeSet<Capability>,
        Option<tokio::sync::watch::Sender<u64>>,
    ),
    DomainError,
> {
    let terminal_db = if resources.allow_full_terminal
        && resources.terminal_db.is_none()
        && resources.task_db.is_none()
        && resources.transfer_db.is_none()
    {
        Some(default_terminal_audit_db()?)
    } else {
        resources.terminal_db
    };
    let (mut services, registry, mut caps) = agentlink_application::load_local_host_resources(
        agentlink_application::LocalHostResources {
            project_root: resources.project_root,
            allow_file_write: resources.allow_file_write,
            allow_full_terminal: resources.allow_full_terminal,
            terminal_db,
            actions_file: resources.actions_file,
            task_db: resources.task_db,
            transfer_db: resources.transfer_db,
        },
    )?;
    if resources.allow_network_forward {
        caps.insert(Capability::NetworkForward);
    }
    if resources.allow_browser_documents || resources.browser_page.is_some() {
        if let Some(url) = resources.browser_page {
            let target = agentlink_protocol::BrowserNavigationRequest { url };
            target.validate()?;
            services.browser_selection = Some(tokio::sync::watch::channel(Some(target)).0);
        }
        services.browser = Some(Arc::new(
            agentlink_application::browser::StaticDocumentReader,
        ));
        caps.insert(Capability::Browser);
    }
    let plugin_lease = if resources.managed_browser {
        #[cfg(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(windows, target_arch = "x86_64")
        ))]
        {
            let root = agentlink_identity::local_paths::discover()?.app_root;
            let bin = root
                .join("plugins/agent-browser/versions/0.45.1")
                .join(if cfg!(windows) {
                    "windows-x86_64/agent-browser-win32-x64.exe"
                } else {
                    "darwin-aarch64/agent-browser"
                });
            let (lease, rx) = tokio::sync::watch::channel(0);
            let driver =
                agentlink_application::browser::managed::ManagedFormDriver::new(bin, rx).await?;
            services.browser = Some(Arc::new(driver));
            Some(lease)
        }
        #[cfg(not(any(
            all(target_os = "macos", target_arch = "aarch64"),
            all(windows, target_arch = "x86_64")
        )))]
        {
            return Err(DomainError::new(
                ErrorCode::CapabilityUnavailable,
                "managed browser not available on this platform",
            ));
        }
    } else {
        None
    };
    let prompt = InteractiveApprovalConsole { registry };
    if prompt.registry.is_some() {
        services.task_approver = Some(Arc::new(InteractiveApprovalConsole {
            registry: prompt.registry.clone(),
        }));
    }
    Ok((services, prompt, caps, plugin_lease))
}

async fn prompt_turn_config(
    endpoint: Option<String>,
    policy: NetworkPolicy,
) -> Result<Option<agentlink_transport::relay_client::TurnConfig>, DomainError> {
    let Some(endpoint) = endpoint else {
        return Ok(None);
    };
    if !policy.allows_p2p_direct() {
        return Err(DomainError::invalid_argument(
            "TURN 仅可用于 P2P 直连优先模式",
        ));
    }
    agentlink_transport::relay_client::parse_stun_literal_endpoint(
        endpoint.strip_prefix("turn:").unwrap_or(&endpoint),
    )?
    .ok_or_else(|| DomainError::invalid_argument("请输入 TURN 地址"))?;
    if !io::stdin().is_terminal() {
        return Err(DomainError::invalid_argument(
            "请使用交互终端私密输入 TURN 凭据",
        ));
    }
    tokio::task::spawn_blocking(move || {
        let username = rpassword::prompt_password("TURN 用户名: ")
            .map_err(|_| DomainError::invalid_argument("无法读取 TURN 用户名"))?;
        let password = rpassword::prompt_password("TURN 密码: ")
            .map_err(|_| DomainError::invalid_argument("无法读取 TURN 密码"))?;
        agentlink_transport::relay_client::TurnConfig::new(&endpoint, username, password).map(Some)
    })
    .await
    .map_err(|_| DomainError::invalid_argument("TURN 凭据输入失败"))?
}

#[allow(clippy::too_many_arguments)]
async fn run_host(
    relay_url: String,
    stun: Option<String>,
    turn: Option<String>,
    device_alias: String,
    profile: String,
    ephemeral_test: bool,
    policy: NetworkPolicy,
    preference: TransportPreference,
    resources: HostResources,
) -> Result<(), DomainError> {
    ensure_network_allowed(policy)?;
    if !policy.allows_remote_tools()
        && (resources.allow_browser_documents || resources.browser_page.is_some())
    {
        return Err(DomainError::new(
            agentlink_domain::ErrorCode::PermissionDenied,
            "当前网络策略不允许直接读取网页；未访问本机凭据或网络。",
        ));
    }
    let stun_endpoint =
        agentlink_transport::relay_client::parse_stun_endpoint(stun.as_deref().unwrap_or(""))?;
    let identity = load_identity(&profile, ephemeral_test)?;
    let (mut services, prompt, allowed_capabilities, _plugin_lease) =
        load_host_resources(resources).await?;
    let turn_config = prompt_turn_config(turn, policy).await?;
    let config = HostSessionConfig {
        turn_config,
        stun_endpoint,
        relay_url,
        policy,
        preference,
        device_alias,
        allowed_capabilities,
        invite_ttl_seconds: Some(600),
    };
    let address = agentlink_transport::RelayHttpClient::new(&config.relay_url)?
        .public_device_address(identity.device_id)
        .await
        .ok()
        .flatten();
    let prepared = prepare_host_invite(&config, &identity).await?;
    services.network_lane_credential = prepared.network_lane_credential;

    eprintln!("=== AgentLink 目标端控制台 ===");
    eprintln!("本机设备 ID : {}", identity.device_id);
    if let Some(address) = address {
        eprintln!("本机数字 ID : {address}");
    }
    eprintln!("本机指纹    : {}", prepared.local_fingerprint);
    eprintln!("一次性协助码: {}", prepared.invite_code.expose());
    eprintln!("有效期      : 10 分钟（单次有效，按 Ctrl+C 随时本地撤销）");

    let (revoke_tx, revoke_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!("\n[本地撤销] 正在立即终止会话并关闭入口...");
            let _ = revoke_tx.send(true);
        }
    });

    let clock = Arc::new(SystemClock);
    let audit = Arc::new(InMemoryAuditSink::new());
    serve_host_session_with_services(
        &config,
        &identity,
        (prepared.route_id, prepared.mailbox.clone()),
        &prompt,
        clock,
        audit,
        revoke_rx,
        services,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_connect(
    target_device_id: String,
    relay_url: String,
    stun: Option<String>,
    turn: Option<String>,
    alias: String,
    profile: String,
    ephemeral_test: bool,
    policy: NetworkPolicy,
    preference: TransportPreference,
    socket_path: PathBuf,
    requested_capabilities: BTreeSet<Capability>,
    json_output: bool,
    req_id: RequestId,
) -> Result<(), DomainError> {
    ensure_network_allowed(policy)?;
    let target_device_id = agentlink_transport::RelayHttpClient::new(&relay_url)?
        .resolve_device_address(&target_device_id)
        .await?;
    let stun_endpoint =
        agentlink_transport::relay_client::parse_stun_endpoint(stun.as_deref().unwrap_or(""))?;
    let turn_config = prompt_turn_config(turn, policy).await?;
    if turn_config.is_some() {
        agentlink_session_core::shared_daemon::SharedDaemonClient::at(socket_path.clone())
            .require_custom_turn_support()
            .await?;
    }
    if let Some(endpoint) = &stun_endpoint {
        agentlink_session_core::shared_daemon::SharedDaemonClient::at(socket_path.clone())
            .require_custom_stun_support(endpoint.is_hostname())
            .await?;
    }
    agentlink_session_core::shared_daemon::SharedDaemonClient::at(socket_path.clone())
        .require_connect_support()
        .await?;
    let code = tokio::task::spawn_blocking(|| {
        if io::stdin().is_terminal() {
            // Do not echo invitation codes in the real terminal.
            return rpassword::prompt_password("请输入目标端协助码: ").map(|s| s.trim().to_owned());
        }
        eprint!("请输入目标端协助码: ");
        let _ = io::stderr().flush();
        let mut buf = String::new();
        io::stdin()
            .lock()
            .read_line(&mut buf)
            .map(|_| buf.trim().to_owned())
    })
    .await
    .map_err(|_| DomainError::new(ErrorCode::InternalError, "failed reading invite code"))?
    .map_err(|_| DomainError::new(ErrorCode::InvalidArgument, "failed reading invite code"))?;

    if code.is_empty() {
        return Err(DomainError::invalid_argument("invite code cannot be empty"));
    }

    let verifier = InteractiveFingerprintVerifier;
    let summary = send_daemon_connect(
        &socket_path,
        &DaemonRequest::Connect {
            target_device_id,
            connect_request_id: None,
            relay_url,
            stun_endpoint,
            turn_config,
            policy,
            preference,
            alias,
            profile,
            credential: ConnectCredential::Cli,
            ephemeral_test,
            invite_code: code,
            requested_capabilities,
        },
        &verifier,
    )
    .await?;

    if json_output {
        print_json_ok(req_id, serde_json::json!(summary));
    } else {
        println!(
            "Connected session={} target={} fingerprint={} mode={}",
            summary.session_id,
            summary.target_device_id,
            summary.target_fingerprint,
            summary.transport_mode
        );
    }
    Ok(())
}

fn print_json_ok(request_id: RequestId, data: serde_json::Value) {
    let payload = serde_json::json!({
        "schema_version": 1,
        "ok": true,
        "request_id": request_id,
        "data": data,
        "error": null,
    });
    println!("{payload}");
}

fn render_error(json: bool, request_id: RequestId, err: &DomainError) -> ExitCode {
    if json {
        let payload = serde_json::json!({
            "schema_version": 1,
            "ok": false,
            "request_id": request_id,
            "data": null,
            "error": {
                "code": err.code(),
                "retryable": err.retryable(),
                "message": err.message(),
            }
        });
        println!("{payload}");
    } else {
        eprintln!("Error [{:?}]: {}", err.code(), err.message());
    }
    ExitCode::from(err.exit_code())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_file_consent_is_explicit_local_and_independent_of_commands_and_lifetime(
    ) -> Result<(), &'static str> {
        for (word, live, cmd) in [
            ("approve", false, false),
            ("approve-live", true, false),
            ("approve-commands", false, true),
            ("approve-live-commands", true, true),
        ] {
            let old = local_session_choice(word, true, true, true)
                .ok_or("expected explicit local approval")?;
            assert!(!old.new_files_preauthorized);
            let word = format!("{word}+new-files");
            let fresh = local_session_choice(&word, true, true, true)
                .ok_or("expected explicit local approval")?;
            assert!(fresh.new_files_preauthorized);
            assert_eq!(
                (fresh.until_disconnect, fresh.command_preauthorized),
                (live, cmd)
            );
            assert!(local_session_choice(&word, true, true, false).is_none());
        }
        for unknown in [
            "new-files",
            "approve-live+new-files+new-files",
            "approve-unknown+new-files",
        ] {
            assert!(local_session_choice(unknown, true, true, true).is_none());
        }
        assert!(local_session_choice("approve-live+new-files", false, true, true).is_none());
        assert!(local_session_choice("approve-commands+new-files", true, false, true).is_none());
        Ok(())
    }

    #[test]
    fn parses_version_and_doctor_subcommands() {
        let cli = Cli::try_parse_from(["agentlink", "version", "--json"]);
        assert!(cli.is_ok());
        if let Ok(parsed) = cli {
            assert!(parsed.json);
            assert!(matches!(parsed.command, Some(Commands::Version)));
        }

        let doctor = Cli::try_parse_from([
            "agentlink",
            "doctor",
            "--relay",
            "http://127.0.0.1:8443",
            "--json",
        ]);
        assert!(doctor.is_ok());
    }
}
