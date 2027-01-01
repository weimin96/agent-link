use super::{file_err, Outcome};
use clap::Subcommand;
use devbridge_cli::batch_send::blocking;
use devbridge_domain::{DomainError, ErrorCode};
use devbridge_files::{
    batch::delta::{self, Basis, LocalAnchor, Mode},
    FileScope,
};
use std::{
    fs::{self, File},
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};

#[derive(Debug, Subcommand)]
pub(crate) enum DeltaCommand {
    /// 目标用户：仅为逐个指定的路径建立比对清单。只分享 basis，不分享 anchor。
    Basis {
        #[arg(long)]
        root_dir: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        anchor: PathBuf,
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// 来源用户：对该清单选定的路径创建一个有界增量包；不会自动发送。
    Pack {
        #[arg(long)]
        source_dir: PathBuf,
        #[arg(long)]
        basis: PathBuf,
        #[arg(long)]
        output: PathBuf,
        /// 来源用户同意发送的精确相对路径；收到的清单不能自行扩大范围。
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// 本机核实旧对象、待导入内容和实际可复用字节，不修改文件。
    Inspect {
        #[arg(long)]
        root_dir: PathBuf,
        #[arg(long)]
        anchor: PathBuf,
        #[arg(long)]
        bundle: String,
    },
    /// 目标用户：本机核对并导入。每项覆盖另行确认，不能远程代批。
    Receive {
        #[arg(long)]
        root_dir: PathBuf,
        #[arg(long)]
        anchor: PathBuf,
        #[arg(long)]
        bundle: String,
    },
}
fn suffix(p: &Path, ext: &str) -> Result<(), DomainError> {
    if p.extension().and_then(|v| v.to_str()) == Some(ext) {
        Ok(())
    } else {
        Err(DomainError::invalid_argument(
            "unexpected delta artifact extension",
        ))
    }
}
fn parent(p: &Path) -> &Path {
    p.parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}
fn open_artifact(p: &Path) -> Result<File, DomainError> {
    let scope = FileScope::new("LOCAL_ARTIFACT", parent(p), None)?;
    let name = p
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(file_err)?;
    Ok(scope.open_read(name)?.1)
}
fn local_anchor(scope: &FileScope, path: &Path, existing: bool) -> Result<(), DomainError> {
    suffix(path, "dbanchor")?;
    let p = if existing {
        fs::canonicalize(path)
    } else {
        fs::canonicalize(parent(path))
    }
    .map_err(|_| file_err())?;
    if p.starts_with(scope.canonical_root()) {
        return Err(DomainError::invalid_argument(
            "keep the local approval anchor outside the shared directory",
        ));
    }
    Ok(())
}
fn output<T>(
    path: &Path,
    write: impl FnOnce(&mut File) -> Result<T, DomainError>,
) -> Result<T, DomainError> {
    let mut stage = tempfile::NamedTempFile::new_in(parent(path)).map_err(|_| file_err())?;
    let result = write(stage.as_file_mut())?;
    stage.as_file().sync_all().map_err(|_| file_err())?;
    stage.persist_noclobber(path).map_err(|e| {
        if e.error.kind() == io::ErrorKind::AlreadyExists {
            DomainError::new(
                ErrorCode::RequestConflict,
                "output exists; choose a new file",
            )
        } else {
            file_err()
        }
    })?;
    Ok(result)
}
fn ask(phrase: &str) -> Result<bool, DomainError> {
    eprint!("输入 {phrase} 确认，回车取消：");
    io::stderr().flush().map_err(|_| file_err())?;
    let mut line = String::new();
    io::stdin().read_line(&mut line).map_err(|_| file_err())?;
    Ok(line.trim_end_matches(['\r', '\n']) == phrase)
}
fn confirm(root: &Path, r: &delta::Review) -> Result<bool, DomainError> {
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return Err(DomainError::new(
            ErrorCode::ApprovalRequired,
            "target-local terminal review required",
        ));
    }
    eprintln!(
        "目标目录：{}\n清单：{}",
        root.display().to_string().escape_debug(),
        r.manifest_sha256
    );
    for m in &r.members {
        eprintln!(
            "{:?}\t{}\t{} B\t{} → {}",
            m.mode,
            m.path,
            m.size,
            m.old_sha256.as_deref().unwrap_or("新建"),
            m.sha256
        );
    }
    if !ask("IMPORT")? {
        return Ok(false);
    }
    for m in &r.members {
        if matches!(m.mode, Mode::Full | Mode::Blocks) && !ask(&format!("REPLACE {}", m.path))? {
            return Ok(false);
        }
    }
    Ok(true)
}
pub(super) async fn run(cmd: DeltaCommand) -> Result<Outcome, DomainError> {
    blocking(move || dispatch(cmd)).await
}
fn dispatch(cmd: DeltaCommand) -> Result<Outcome, DomainError> {
    match cmd {
        DeltaCommand::Basis {
            root_dir,
            output: path,
            anchor,
            paths,
        } => {
            let scope = FileScope::new("DELTA", &root_dir, None)?;
            local_anchor(&scope, &anchor, false)?;
            suffix(&path, "dbbasis")?;
            let (basis, a) = delta::basis(&scope, &paths)?;
            // Publish the local identity anchor first; never export an unanchored basis.
            output(&anchor, |w| {
                serde_json::to_writer(w, &a).map_err(|_| file_err())
            })?;
            output(&path, |w| {
                serde_json::to_writer(w, &basis).map_err(|_| file_err())
            })?;
            Ok((
                serde_json::json!({"state":"basis_created","selected":paths.len(),"share":path}),
                None,
            ))
        }
        DeltaCommand::Pack {
            source_dir,
            basis,
            output: path,
            paths,
        } => {
            suffix(&basis, "dbbasis")?;
            suffix(&path, "dbdelta")?;
            let basis: Basis = delta::read_json(open_artifact(&basis)?)?;
            let scope = FileScope::new("SOURCE", &source_dir, None)?;
            let review = output(&path, |w| delta::pack(&scope, &basis, &paths, w))?;
            Ok((serde_json::to_value(review).map_err(|_| file_err())?, None))
        }
        DeltaCommand::Inspect {
            ref root_dir,
            ref anchor,
            ref bundle,
        }
        | DeltaCommand::Receive {
            ref root_dir,
            ref anchor,
            ref bundle,
        } => {
            let scope = FileScope::new("DELTA", root_dir, None)?;
            local_anchor(&scope, anchor, true)?;
            suffix(Path::new(bundle), "dbdelta")?;
            let a: LocalAnchor = delta::read_json(open_artifact(anchor)?)?;
            let (_, mut f) = scope.open_read(bundle)?;
            if matches!(cmd, DeltaCommand::Inspect { .. }) {
                return Ok((
                    serde_json::to_value(delta::inspect(&scope, &a, &mut f)?)
                        .map_err(|_| file_err())?,
                    None,
                ));
            }
            let receipt =
                delta::receive(&scope, &a, &mut f, |r| confirm(scope.canonical_root(), r))?;
            let code = (!receipt.complete).then(|| {
                receipt
                    .applied
                    .iter()
                    .find_map(|m| m.error)
                    .unwrap_or(ErrorCode::StateUnknown)
            });
            Ok((serde_json::to_value(receipt).map_err(|_| file_err())?, code))
        }
    }
}
