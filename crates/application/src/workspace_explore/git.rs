//! Only Git metadata/blob plumbing. Never run status/diff filters, fsmonitor, hooks,
//! external diff programs, textconv, user commands or remote transports.
use super::*;
use sha2::Digest;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::io::AsyncReadExt;
const META_BYTES: u64 = 1024 * 1024;
fn git_error() -> DomainError {
    DomainError::new(
        ErrorCode::CapabilityUnavailable,
        "requires a local Git project with readable HEAD and index",
    )
}
/// Preflight Git metadata without traversing linked/reparse entries. Git can
/// read refs and objects (not just the top-level gitdir); those must stay under
/// this project. Refuse overlarge metadata rather than walk indefinitely.
fn checked_metadata(path: &Path, remaining: &mut usize, depth: usize) -> Result<(), DomainError> {
    if *remaining == 0 || depth > 32 {
        return Err(bounded());
    }
    *remaining -= 1;
    let m = std::fs::symlink_metadata(path).map_err(|_| git_error())?;
    if m.file_type().is_symlink() || !(m.is_file() || m.is_dir()) {
        return Err(git_error());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.is_file() && m.nlink() != 1 {
            return Err(git_error());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 {
            return Err(git_error());
        }
    }
    if m.is_dir() {
        if path.canonicalize().ok().as_deref() != Some(path) {
            return Err(git_error());
        }
        for entry in std::fs::read_dir(path).map_err(|_| git_error())? {
            checked_metadata(
                &entry.map_err(|_| git_error())?.path(),
                remaining,
                depth + 1,
            )?;
        }
    }
    Ok(())
}
fn reject_config_includes(path: &Path) -> Result<(), DomainError> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| git_error())?;
    if !meta.is_file() || meta.len() > 64 * 1024 {
        return Err(git_error());
    }
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(|_| git_error())?
        .take(64 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| git_error())?;
    if bytes.len() > 64 * 1024 {
        return Err(git_error());
    }
    let cfg = std::str::from_utf8(&bytes).map_err(|_| git_error())?;
    // Git's include/includeIf directives can open configuration outside the
    // approved root. Conservative section rejection also covers quoted or
    // whitespace-variant includeIf headers; no config content is returned.
    if cfg.trim_start_matches('\u{feff}').lines().any(|line| {
        line.trim_start().starts_with('[')
            && line
                .chars()
                .filter(|c| !c.is_ascii_whitespace())
                .collect::<String>()
                .to_ascii_lowercase()
                .starts_with("[include")
    }) {
        return Err(git_error());
    }
    Ok(())
}
fn validate_metadata(root: &Path) -> Result<(), DomainError> {
    let git = root.join(".git");
    for p in [&git, &git.join("objects"), &git.join("refs")] {
        let m = std::fs::symlink_metadata(p).map_err(|_| git_error())?;
        if !m.is_dir() || p.canonicalize().ok().as_deref() != Some(p) {
            return Err(git_error());
        }
    }
    for rel in [
        "commondir",
        "config.worktree",
        "objects/info/alternates",
        "objects/info/http-alternates",
    ] {
        match std::fs::symlink_metadata(git.join(rel)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(git_error()),
        }
    }
    let mut remaining = 32768;
    checked_metadata(&git, &mut remaining, 0)?;
    reject_config_includes(&git.join("config"))?;
    Ok(())
}
fn executable(root: &Path) -> Result<std::path::PathBuf, DomainError> {
    // Never resolve "git" from the project/current working directory (notably on Windows).
    let path = std::env::var_os("PATH").ok_or_else(git_error)?;
    let name = if cfg!(windows) { "git.exe" } else { "git" };
    std::env::split_paths(&path)
        .filter(|p| p.is_absolute())
        .filter_map(|p| p.join(name).canonicalize().ok())
        .find(|p| !p.starts_with(root) && p.is_file())
        .ok_or_else(git_error)
}
async fn cmd(root: &Path, args: &[&str], cap: u64) -> Result<Vec<u8>, DomainError> {
    let mut cmd = tokio::process::Command::from(crate::change_workspace::git_command_with(
        root,
        executable(root)?.as_os_str(),
    ));
    // Pin BOTH locations; repo configuration must not redirect the working tree.
    cmd.arg("--git-dir")
        .arg(".git")
        .arg("--work-tree")
        .arg(".")
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    tokio::time::timeout(Duration::from_secs(4), async {
        let mut child = cmd.spawn().map_err(|_| git_error())?;
        let mut pipe = child.stdout.take().ok_or_else(git_error)?.take(cap + 1);
        let mut data = Vec::new();
        pipe.read_to_end(&mut data).await.map_err(|_| git_error())?;
        if data.len() as u64 > cap {
            return Err(bounded());
        }
        if !child.wait().await.map_err(|_| git_error())?.success() {
            return Err(git_error());
        }
        Ok(data)
    })
    .await
    .map_err(|_| DomainError::new(ErrorCode::Timeout, "Git inspection exceeded time budget"))?
}
#[derive(Clone, PartialEq, Eq)]
struct Blob {
    mode: String,
    oid: String,
}
fn records(raw: &[u8], index: bool) -> Result<BTreeMap<String, Blob>, DomainError> {
    let mut map = BTreeMap::new();
    for r in raw.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let Ok(s) = std::str::from_utf8(r) else {
            continue;
        };
        let (head, path) = s.split_once('\t').ok_or_else(git_error)?;
        if !visible(path) {
            continue;
        }
        let parts: Vec<_> = head.split_ascii_whitespace().collect();
        if parts.len() != 3 {
            return Err(git_error());
        }
        let mode = parts[0];
        if !matches!(mode, "100644" | "100755") {
            continue;
        } // no links or submodules
        let oid = if index { parts[1] } else { parts[2] };
        if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(git_error());
        }
        let value = Blob {
            mode: if index && parts[2] != "0" {
                "conflict"
            } else {
                mode
            }
            .to_owned(),
            oid: oid.to_owned(),
        };
        map.insert(path.to_owned(), value);
    }
    Ok(map)
}
fn raw_oid(bytes: &[u8], len: usize) -> String {
    let header = format!("blob {}\0", bytes.len());
    if len == 40 {
        let mut h = sha1::Sha1::new();
        h.update(header);
        h.update(bytes);
        hex::encode(h.finalize())
    } else {
        let mut h = sha2::Sha256::new();
        h.update(header);
        h.update(bytes);
        hex::encode(h.finalize())
    }
}
pub(super) async fn inspect(
    scope: Arc<FileScope>,
    r: &WorkspaceRequest,
) -> Result<WorkspacePage, DomainError> {
    let root = scope.canonical_root();
    // Git can otherwise follow a gitfile, symlinked gitdir, common-dir file or
    // alternate object store into a completely different project. Support normal
    // standalone checkouts; linked metadata needs its own local scope in a future version.
    let metadata_root = root.to_owned();
    tokio::task::spawn_blocking(move || validate_metadata(&metadata_root))
        .await
        .map_err(|_| denied())??;
    let mut page = Page::new(r)?;
    if let WorkspaceQuery::GitDiff { path } = &r.query {
        check_path(&scope, path, false)?;
        let head = records(
            &cmd(root, &["ls-tree", "-z", "HEAD", "--", path], 8192).await?,
            false,
        )?;
        let baseline = if let Some(b) = head.get(path) {
            let raw = cmd(root, &["cat-file", "blob", &b.oid], FILE_BYTES as u64).await?;
            safe_text(&raw)?
        } else {
            String::new()
        };
        let s = scope.clone();
        let p = path.to_owned();
        let work = tokio::task::spawn_blocking(move || {
            let candidate = s.resolve_safe(&p, false)?;
            if !candidate.try_exists().map_err(|_| denied())? {
                return Ok(String::new());
            }
            let mut budget = FILE_BYTES;
            safe_text(&read_bytes(&s, &p, &mut budget)?)
        })
        .await
        .map_err(|_| denied())??;
        page.bind(baseline.as_bytes());
        page.bind(work.as_bytes());
        // Changed block in HEAD -> current redacted text; common prefix/suffix omitted.
        let a: Vec<_> = baseline.split_inclusive('\n').collect();
        let b: Vec<_> = work.split_inclusive('\n').collect();
        let front = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
        let tail = a[front..]
            .iter()
            .rev()
            .zip(b[front..].iter().rev())
            .take_while(|(x, y)| x == y)
            .count();
        let old = &a[front..a.len() - tail];
        let new = &b[front..b.len() - tail];
        // Exact line diff for repeated/disjoint edits. Refuse quadratic jobs over
        // budget instead of presenting unchanged middle sections as real changes.
        let cols = new.len() + 1;
        let cells = (old.len() + 1)
            .checked_mul(cols)
            .filter(|&n| n <= 1_000_000)
            .ok_or_else(bounded)?;
        let mut lcs = vec![0u32; cells];
        for i in (0..old.len()).rev() {
            for j in (0..new.len()).rev() {
                lcs[i * cols + j] = if old[i] == new[j] {
                    1 + lcs[(i + 1) * cols + j + 1]
                } else {
                    lcs[(i + 1) * cols + j].max(lcs[i * cols + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < old.len() || j < new.len() {
            if i < old.len() && j < new.len() && old[i] == new[j] {
                i += 1;
                j += 1;
                continue;
            }
            let remove = i < old.len()
                && (j == new.len() || lcs[(i + 1) * cols + j] >= lcs[i * cols + j + 1]);
            let (kind, line, num) = if remove {
                let s = old[i];
                i += 1;
                ("removed", s, front + i)
            } else {
                let s = new[j];
                j += 1;
                ("added", s, front + j)
            };
            if !page.add(
                path,
                kind,
                Some(num),
                Some(line.trim_end_matches(['\n', '\r'])),
            ) {
                break;
            }
        }
        return page.finish(r);
    }
    let head = records(
        &cmd(root, &["ls-tree", "-r", "-z", "HEAD"], META_BYTES).await?,
        false,
    )?;
    let index = records(
        &cmd(root, &["ls-files", "--stage", "-z"], META_BYTES).await?,
        true,
    )?;
    let untracked = cmd(
        root,
        &[
            "ls-files",
            "--others",
            "--exclude-per-directory=.gitignore",
            "-z",
        ],
        META_BYTES,
    )
    .await?;
    // Git's index and HEAD are authoritatively compared. Working-file comparison
    // is raw bytes, intentionally not repository-controlled clean/eol filters.
    let mut all: BTreeSet<String> = head.keys().chain(index.keys()).cloned().collect();
    for name in untracked.split(|b| *b == 0) {
        if let Ok(name) = std::str::from_utf8(name) {
            if visible(name) {
                all.insert(name.to_owned());
            }
        }
    }
    let r = r.clone();
    tokio::task::spawn_blocking(move || {
        let mut bytes = SCAN_BYTES;
        for (n, path) in all.into_iter().enumerate() {
            if n >= 4096 {
                page.page.omit(Omit::EntryBudget);
                break;
            }
            let Ok(abs) = scope.resolve_safe(&path, false) else {
                continue;
            };
            let prev = head.get(&path);
            let staged = index.get(&path);
            let mut left = match (prev, staged) {
                (None, Some(_)) => "A",
                (Some(_), None) => "D",
                (Some(a), Some(b)) if a != b => "M",
                _ => " ",
            };
            let right = match staged {
                None if prev.is_none() => {
                    left = "?";
                    "?"
                }
                None if abs.try_exists().ok() == Some(true) => "?",
                None => " ",
                Some(b) if b.mode == "conflict" => "U",
                Some(_) if abs.try_exists().ok() == Some(false) => "D",
                Some(b) => match read_bytes(&scope, &path, &mut bytes) {
                    Ok(raw) if raw_oid(&raw, b.oid.len()) == b.oid => " ",
                    Ok(_) => "M",
                    Err(_) => {
                        page.page.omit(Omit::Unreadable);
                        "~"
                    }
                },
            };
            if left == " " && right == " " {
                continue;
            }
            if !page.add(&path, "status", None, Some(&format!("{left}{right}"))) {
                break;
            }
        }
        page.finish(&r)
    })
    .await
    .map_err(|_| denied())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[tokio::test]
    async fn git_only_exposes_approved_text_paths_and_no_external_helpers(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let d = tempfile::tempdir()?;
        let root = d.path();
        let run = |args: &[&str]| -> Result<(), Box<dyn std::error::Error>> {
            assert!(
                crate::change_workspace::git_command_with(root, executable(root)?.as_os_str())
                    .args(args)
                    .output()?
                    .status
                    .success()
            );
            Ok(())
        };
        run(&["init", "-q"])?;
        fs::write(root.join(".env"), "hidden-value")?;
        fs::write(root.join("app.rs"), "stable\nTOKEN=old-secret\nold\n")?;
        run(&["add", ".env", "app.rs"])?;
        run(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@invalid",
            "commit",
            "-qm",
            "base",
        ])?;
        fs::write(root.join("app.rs"), "stable\nTOKEN=new-secret\nnew\n")?;
        fs::write(root.join(".env"), "changed-hidden-value")?;
        run(&[
            "config",
            "diff.external",
            "devbridge-nonexistent-external-helper",
        ])?;
        run(&[
            "config",
            "core.fsmonitor",
            "devbridge-nonexistent-external-helper",
        ])?;
        fs::write(
            root.join(".gitattributes"),
            "*.rs diff=custom filter=custom\n",
        )?;
        run(&[
            "config",
            "diff.custom.textconv",
            "devbridge-nonexistent-external-helper",
        ])?;
        run(&[
            "config",
            "filter.custom.clean",
            "devbridge-nonexistent-external-helper",
        ])?;
        run(&["config", "filter.custom.required", "true"])?;
        let scope = Arc::new(FileScope::new("P", root, None)?);
        let query = |q| WorkspaceRequest {
            scan_from: None,
            revision: None,
            query: q,
            offset: 0,
            limit: 64,
        };
        let status = inspect(scope.clone(), &query(WorkspaceQuery::GitStatus {})).await?;
        assert!(status
            .entries
            .iter()
            .any(|e| e.path == "app.rs" && e.text.as_deref() == Some(" M")));
        assert!(status.entries.iter().all(|e| !e.path.starts_with('.')));
        let diff = inspect(
            scope.clone(),
            &query(WorkspaceQuery::GitDiff {
                path: "app.rs".into(),
            }),
        )
        .await?;
        let raw = serde_json::to_string(&diff)?;
        assert!(raw.contains("removed") && raw.contains("added") && raw.contains("new"));
        assert!(
            !raw.contains("old-secret")
                && !raw.contains("new-secret")
                && !raw.contains("hidden-value")
        );
        assert!(inspect(
            scope,
            &query(WorkspaceQuery::GitDiff {
                path: ".env".into()
            })
        )
        .await
        .is_err());
        Ok(())
    }
    #[cfg(unix)]
    #[test]
    fn nested_linked_git_metadata_and_config_imports_are_refused(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::symlink;
        let d = tempfile::tempdir()?;
        let root = d.path().canonicalize()?;
        assert!(
            crate::change_workspace::git_command_with(&root, executable(&root)?.as_os_str())
                .args(["init", "-q"])
                .output()?
                .status
                .success()
        );
        validate_metadata(&root)?;
        let outside = tempfile::tempdir()?;
        fs::write(outside.path().join("private"), "SYNTHETIC_OUTSIDE")?;
        let linked = root.join(".git/refs/heads/link");
        symlink(outside.path().join("private"), &linked)?;
        assert!(validate_metadata(&root).is_err());
        fs::remove_file(linked)?;
        let cfg = root.join(".git/config");
        let mut text = fs::read_to_string(&cfg)?;
        text.push_str("\n[includeIf \"gitdir:**\"]\n  path = /unapproved/config\n");
        fs::write(cfg, text)?;
        assert!(validate_metadata(&root).is_err());
        fs::write(
            root.join(".git/config"),
            "\u{feff}[ INCLUDE ]\n path = /unapproved/config\n",
        )?;
        assert!(validate_metadata(&root).is_err());
        Ok(())
    }
    #[test]
    fn external_gitdir_or_alternate_is_not_treated_as_project_metadata(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let d = tempfile::tempdir()?;
        let real = d.path().canonicalize()?;
        assert!(
            crate::change_workspace::git_command_with(&real, executable(&real)?.as_os_str())
                .args(["init", "-q"])
                .output()?
                .status
                .success()
        );
        validate_metadata(&real)?;
        fs::write(
            real.join(".git/objects/info/alternates"),
            "/unapproved/store",
        )?;
        assert!(validate_metadata(&real).is_err());
        let adjacent = d.path().join("other");
        fs::create_dir(&adjacent)?;
        fs::write(
            adjacent.join(".git"),
            format!("gitdir: {}", real.join(".git").display()),
        )?;
        assert!(validate_metadata(&adjacent).is_err());
        Ok(())
    }
}
