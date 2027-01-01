//! Explicit, bounded, sender-local page queue. No receiver-side execution or import.
mod journal;
mod prepare;
use super::{default_socket_path, print_json_ok};
use agentlink_cli::batch_send::{blocking, PreparedBatch};
use agentlink_domain::{DomainError, ErrorCode, RequestId, SessionId};
use agentlink_files::{batch::Batch, FileScope};
use clap::{Subcommand, ValueEnum};
use serde_json::{json, Value};
use std::{path::PathBuf, process::ExitCode};

#[derive(Clone, Copy, Debug, ValueEnum)]
pub(super) enum State {
    Pending,
    Unconfirmed,
    Delivered,
}
impl State {
    fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Unconfirmed => "unconfirmed",
            Self::Delivered => "delivered",
        }
    }
}
#[derive(Debug, Subcommand)]
pub(super) enum Command {
    /// 按显式 JSON 路径清单冻结小文件；仅在本机生成待发送的包。
    Prepare {
        #[arg(long)]
        source_dir: PathBuf,
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        work_dir: PathBuf,
    },
    /// 读取本机队列；游标为上一页最后一个包号。
    Status {
        #[arg(long)]
        queue: PathBuf,
        #[arg(long, default_value_t = 0)]
        after: u32,
        #[arg(long,default_value_t=25,value_parser=clap::value_parser!(u16).range(1..=100))]
        limit: u16,
        #[arg(long, value_enum)]
        state: Option<State>,
    },
    /// 串行发送待处理的包；每个包仍经目标端原有授权，不远程展开。
    Send {
        #[arg(long)]
        queue: PathBuf,
        #[arg(long)]
        session: String,
        #[arg(long)]
        socket: Option<PathBuf>,
        #[arg(long,default_value_t=1024,value_parser=clap::value_parser!(u16).range(1..=1024))]
        max_pages: u16,
    },
}

fn invalid() -> DomainError {
    DomainError::invalid_argument("invalid collection manifest or queue")
}
fn unavailable() -> DomainError {
    DomainError::new(
        ErrorCode::StateUnknown,
        "local collection unavailable; inspect the queue before retrying",
    )
}
fn conflict() -> DomainError {
    DomainError::new(
        ErrorCode::RequestConflict,
        "collection belongs to another session or has an unconfirmed page; inspect before retrying",
    )
}
fn local_name(n: u32) -> String {
    format!("page-{n:04}.dbbatch")
}
pub(super) async fn run(
    cmd: Command,
    as_json: bool,
    request: RequestId,
) -> Result<ExitCode, DomainError> {
    let data = match cmd {
        Command::Prepare {
            source_dir,
            manifest,
            work_dir,
        } => blocking(move || prepare::build(&source_dir, &manifest, &work_dir)).await?,
        Command::Status {
            queue,
            after,
            limit,
            state,
        } => blocking(move || journal::status(&queue, after, limit, state)).await?,
        Command::Send {
            queue,
            session,
            socket,
            max_pages,
        } => {
            send(
                queue,
                SessionId::parse(&session)?,
                socket.unwrap_or_else(default_socket_path),
                max_pages,
            )
            .await?
        }
    };
    if as_json {
        print_json_ok(request, data)
    } else {
        println!("{data}")
    };
    Ok(ExitCode::SUCCESS)
}
async fn send(
    queue: PathBuf,
    session: SessionId,
    socket: PathBuf,
    max_pages: u16,
) -> Result<Value, DomainError> {
    let mut delivered = 0;
    for _ in 0..max_pages {
        let root = queue.clone();
        let step = blocking(move || {
            let mut db = journal::open(&root, true)?;
            let Some((id, page, manifest, count)) = journal::next(&db, session)? else {
                return Ok(None);
            };
            let scope = FileScope::new("COLLECTION", &root, None)?;
            let (_, file) = scope.open_read(&local_name(page))?;
            agentlink_files::private_staging::verify_file(&file)?;
            let batch = Batch::read(file)?;
            if batch.manifest_sha256() != manifest || batch.members().len() != count as usize {
                return Err(invalid());
            }
            // Disk/tempdir/hash errors are still purely local: leave the page pending.
            let prepared =
                PreparedBatch::stage(batch, format!("collection-{id}-{page:04}.dbbatch"))?;
            journal::claim(&mut db, session, page)?;
            Ok(Some((id, page, prepared)))
        })
        .await?;
        let Some((id, page, prepared)) = step else {
            break;
        };
        // From claim onward delivery might have happened; never replay without a receipt.
        let receipt = prepared.send(&socket, session, "PROJECT".into()).await?;
        let digest = receipt["transfer"]["sha256"]
            .as_str()
            .ok_or_else(unavailable)?
            .to_owned();
        let root = queue.clone();
        blocking(move || journal::complete(&root, id, page, session, &digest)).await?;
        delivered += 1;
    }
    let summary = blocking(move || {
        let db = journal::open(&queue, false)?;
        journal::summary(&db)
    })
    .await?;
    Ok(json!({"sent_pages_this_call":delivered,"summary":summary,"member_import_verified":false}))
}
