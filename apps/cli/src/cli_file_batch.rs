#[path = "cli_file_delta.rs"]
mod delta;
use super::{
    default_socket_path, print_json_ok, DomainError, ErrorCode, ExitCode, FileScope, RequestId,
    SessionId,
};
use agentlink_cli::batch_send::{blocking, deliver, output_file, BatchSource};
use agentlink_files::batch::{Batch, MemberState, Review};
use clap::Subcommand;
use std::{
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};

#[derive(Debug, Subcommand)]
pub(super) enum BatchCommand {
    /// 选择性目录比对与有界增量传输（目标本机复核）。
    Delta {
        #[command(subcommand)]
        command: delta::DeltaCommand,
    },
    /// 将选定文件合为一个包传送；接收后不会自动展开。
    Send {
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[arg(long, default_value = "PROJECT")]
        root: String,
        #[arg(long)]
        source_dir: PathBuf,
        /// 授权目录内的 .dbbatch 包路径，默认使用唯一文件名。
        #[arg(long)]
        to: Option<String>,
        /// 源目录内逐个列出的相对文件名。
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// 生成本地批传包，可用现有 push 命令续传；不覆盖已有输出。
    Pack {
        #[arg(long)]
        source_dir: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// 校验清单，查看新建、相同及冲突文件。
    Inspect {
        #[arg(long)]
        root_dir: PathBuf,
        /// 目标目录内已收到的包（相对路径）。
        #[arg(long)]
        bundle: String,
    },
    /// 在本机核对完整清单后导入；不同内容不覆盖。
    Receive {
        #[arg(long)]
        root_dir: PathBuf,
        #[arg(long)]
        bundle: String,
    },
}
fn file_err() -> DomainError {
    DomainError::new(ErrorCode::InternalError, "batch file operation failed")
}
fn open_local(root_dir: &Path, bundle: &str) -> Result<(FileScope, Batch), DomainError> {
    if !bundle.ends_with(".dbbatch") {
        return Err(DomainError::invalid_argument("expected .dbbatch input"));
    }
    let scope = FileScope::new("BATCH", root_dir, None)?;
    let (_, file) = scope.open_read(bundle)?;
    Ok((scope, Batch::read(file)?))
}
fn state_label(state: MemberState) -> &'static str {
    match state {
        MemberState::New => "新建",
        MemberState::Identical => "相同，跳过",
        MemberState::Conflict => "冲突，不覆盖",
        MemberState::Installed => "已安装",
        MemberState::Failed => "失败",
        MemberState::Unknown => "未核实",
        MemberState::NotAttempted => "未执行",
    }
}
fn confirm(root: &Path, review: &Review) -> Result<bool, DomainError> {
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return Err(DomainError::new(
            ErrorCode::ApprovalRequired,
            "import requires local interactive review",
        ));
    }
    eprintln!("目标目录：{}", root.display().to_string().escape_debug());
    eprintln!("清单：{}", review.manifest_sha256);
    for e in &review.members {
        eprintln!(
            "{}\t{}\t{} B\t{}",
            state_label(e.state),
            e.member.path,
            e.member.size,
            e.member.sha256
        );
    }
    eprint!("输入 IMPORT 确认，回车取消：");
    io::stderr().flush().map_err(|_| file_err())?;
    let mut response = String::new();
    io::stdin()
        .read_line(&mut response)
        .map_err(|_| file_err())?;
    Ok(response.trim_end_matches(['\r', '\n']) == "IMPORT")
}
type Outcome = (serde_json::Value, Option<ErrorCode>);

pub(super) async fn run(
    cmd: BatchCommand,
    json: bool,
    request: RequestId,
) -> Result<ExitCode, DomainError> {
    let outcome: Outcome =
        match cmd {
            BatchCommand::Delta { command } => delta::run(command).await?,
            BatchCommand::Send {
                session,
                socket,
                root,
                source_dir,
                to,
                paths,
            } => {
                let session_id = SessionId::parse(&session)?;
                let to = to.unwrap_or_else(|| format!("batch-{request}.dbbatch"));
                if !to.ends_with(".dbbatch") {
                    return Err(DomainError::invalid_argument(
                        "expected .dbbatch destination",
                    ));
                }
                let source = blocking(move || BatchSource::new(&source_dir)).await?;
                let batch = source.pack(paths).await?;
                let data = deliver(
                    &socket.unwrap_or_else(default_socket_path),
                    session_id,
                    batch,
                    root,
                    to,
                )
                .await?;
                (data, None)
            }
            BatchCommand::Pack {
                source_dir,
                output,
                paths,
            } => blocking(move || {
                let batch = Batch::pack(&FileScope::new("SOURCE", &source_dir, None)?, &paths)?;
                output_file(&batch, &output)?;
                let data = serde_json::json!({
                    "state":"packed", "output":output, "manifest_sha256":batch.manifest_sha256(),
                    "member_count":batch.members().len()
                });
                Ok((data, None))
            })
            .await?,
            BatchCommand::Inspect { root_dir, bundle } => {
                blocking(move || {
                    let (scope, batch) = open_local(&root_dir, &bundle)?;
                    Ok((
                        serde_json::to_value(batch.review(&scope)?).map_err(|_| file_err())?,
                        None,
                    ))
                })
                .await?
            }
            BatchCommand::Receive { root_dir, bundle } => {
                blocking(move || {
                    let (scope, batch) = open_local(&root_dir, &bundle)?;
                    let receipt =
                        batch.receive(&scope, |review| confirm(scope.canonical_root(), review))?;
                    let code = (!receipt.complete).then(|| {
                        receipt
                            .members
                            .iter()
                            .find_map(|e| e.error)
                            .unwrap_or(ErrorCode::RequestConflict)
                    });
                    Ok((serde_json::to_value(receipt).map_err(|_| file_err())?, code))
                })
                .await?
            }
        };
    let (value, code) = outcome;
    if let Some(code) = code {
        if json {
            let payload = serde_json::json!({
                "schema_version":1,"ok":false,"request_id":request,"data":value,
                "error":{"code":code,"retryable":false,"message":"批量导入未完成，请核对逐文件结果"}
            });
            println!("{payload}");
        } else {
            eprintln!("批量导入未完成：{value}");
        }
        return Ok(ExitCode::from(code.exit_code()));
    }
    if json {
        print_json_ok(request, value);
    } else {
        println!("{value}");
    }
    Ok(ExitCode::SUCCESS)
}
