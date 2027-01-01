#!/usr/bin/env python3
"""Isolate native client builds and bind packaged desktop artifacts to the exact source."""
import argparse
from contextlib import contextmanager
import errno
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess as sp
import sys
import tempfile
import time
from release.artifact_names import versioned_names


ROOT = Path(__file__).resolve().parents[1]
TARGET = ROOT / "target/agentlink-v1"


def git(*args):
    return sp.check_output(["git", "-C", ROOT, *args])


def regular_output(path):
    if path.resolve() != path:
        raise ValueError(f"refusing linked output: {path.relative_to(ROOT)}")
    return path


def write_json(path, value):
    with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=path.parent, delete=False) as f:
        json.dump(value, f, sort_keys=True)
        temp = f.name
    os.replace(temp, path)


def regular_file(path, flags=os.O_RDONLY):
    """Open only a local regular single-link file; check the opened identity too."""
    regular_output(path)

    def check(metadata):
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1
                or getattr(metadata, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
            raise ValueError(f"refusing non-regular or linked file: {path.relative_to(ROOT)}")

    try:
        check(path.lstat())
    except FileNotFoundError:
        if not flags & os.O_CREAT:
            raise
    flags |= getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_BINARY", 0) | getattr(os, "O_NONBLOCK", 0)
    fd = os.open(path, flags, 0o600)
    try:
        opened = os.fstat(fd)
        actual = path.lstat()
        check(opened)
        check(actual)
        if not os.path.samestat(opened, actual):
            raise ValueError(f"file changed while opening: {path.relative_to(ROOT)}")
        return fd
    except BaseException:
        os.close(fd)
        raise


@contextmanager
def initialization_lock(parent):
    # The lock is OUTSIDE the owned build directory, so creating or recovering
    # it cannot turn an otherwise empty, unowned build root into an artifact.
    # Never unlink this inode. The OS releases the lock when the process dies.
    path = parent / ".agentlink-v1.init.lock"
    fd = regular_file(path, os.O_CREAT | os.O_RDWR)
    try:
        deadline = time.monotonic() + 30
        while True:
            try:
                if os.name == "nt":
                    import msvcrt
                    os.lseek(fd, 0, os.SEEK_SET)
                    # Windows byte-range locks may extend beyond end of file.
                    msvcrt.locking(fd, msvcrt.LK_NBLCK, 1)
                else:
                    import fcntl
                    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except OSError as error:
                if error.errno not in (errno.EACCES, errno.EAGAIN, errno.EWOULDBLOCK, errno.EDEADLK):
                    raise
                if time.monotonic() >= deadline:
                    raise ValueError("timed out waiting for worktree initialization lock") from error
                time.sleep(0.025)
        # Do not continue if the lock pathname was swapped while waiting.
        regular_output(path)
        locked = os.fstat(fd)
        if locked.st_nlink != 1 or not os.path.samestat(locked, path.lstat()):
            raise ValueError("worktree initialization lock changed")
        yield
    finally:
        os.close(fd)


def verify_owner(owner, expected):
    fd = regular_file(owner)
    try:
        with os.fdopen(fd, "r", encoding="utf-8") as file:
            # An owner marker is small metadata, not an arbitrary file to import.
            raw = file.read(65537)
        if len(raw) > 65536:
            raise ValueError("ownership marker too large")
        actual = json.loads(raw)
    except (ValueError, UnicodeError) as error:
        raise ValueError("invalid existing build ownership marker; preserving it") from error
    if (not isinstance(actual, dict) or type(actual.get("version")) is not int
            or actual != expected):
        raise ValueError("build directory belongs to a different worktree")


def publish_owner(parent, owner, expected):
    # Write in the parent so process death BEFORE publication cannot strand
    # partially written artifacts in an unowned TARGET. The lock serializes
    # cooperating initializers. Existing metadata is never repaired/overwritten.
    temp = None
    try:
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=parent,
                                         prefix=".agentlink-v1-owner-", delete=False) as file:
            temp = Path(file.name)
            json.dump(expected, file)
            file.flush()
            os.fsync(file.fileno())
        if owner.exists() or owner.is_symlink():
            verify_owner(owner, expected)
        elif any(TARGET.iterdir()):
            raise ValueError("isolated build directory already contains unowned artifacts")
        else:
            os.replace(temp, owner)
            temp = None
    finally:
        if temp is not None:
            temp.unlink(missing_ok=True)


def layout():
    if Path(os.fsdecode(git("rev-parse", "--show-toplevel")).strip()).resolve() != ROOT:
        raise ValueError("helper must run from its own Git checkout")

    def check_paths():
        for path in (TARGET.parent, TARGET, TARGET / "debug", TARGET / "release",
                     TARGET / "release/bundle", ROOT / "frontend/dist", ROOT / "release-output"):
            regular_output(path)

    check_paths()
    TARGET.parent.mkdir(parents=True, exist_ok=True)
    expected = {"version": 1, "worktree": str(ROOT)}
    with initialization_lock(TARGET.parent):
        check_paths()
        TARGET.mkdir(exist_ok=True)
        owner = regular_output(TARGET / "checkout.json")
        if not owner.exists():
            if any(TARGET.iterdir()):
                raise ValueError("isolated build directory already contains unowned artifacts")
            publish_owner(TARGET.parent, owner, expected)
        verify_owner(owner, expected)
        # Revalidate under the same lock after establishing ownership, before
        # issuing the target path to any Cargo/pnpm subprocess.
        check_paths()
    return TARGET


def environment():
    layout()
    env = os.environ.copy()
    # Cargo also accepts build.target-dir/build.build-dir via config or environment.
    # Pin both the final outputs and the incremental/build-script intermediates.
    for name in ("CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_BUILD_DIR"):
        env[name] = str(TARGET)
    return env


def sha(path):
    digest = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def sources():
    # HEAD binds committed content. Include staged/unstaged build inputs AND nonignored
    # untracked inputs, so an unfinished fix in the same worktree cannot reuse a receipt.
    inputs = ("Cargo.toml", "Cargo.lock", "rust-toolchain.toml", ".cargo", "crates", "apps",
              "frontend", "scripts", ".github/workflows")
    delta = hashlib.sha256(git("diff", "--no-ext-diff", "--no-textconv", "--binary", "HEAD", "--", *inputs))
    for raw in sorted(git("ls-files", "--others", "--exclude-standard", "-z", "--", *inputs).split(b"\0")):
        if raw:
            path = ROOT / os.fsdecode(raw)
            content = (os.fsencode(os.readlink(path)) if path.is_symlink()
                       else bytes.fromhex(sha(path)))
            delta.update(raw + b"\0" + hashlib.sha256(content).digest())
    return {"worktree": str(ROOT), "head": git("rev-parse", "HEAD").decode().strip(),
            "build_input_delta_sha256": delta.hexdigest()}


def release(cmd):
    env = environment()
    before = sources()
    out = regular_output(ROOT / "release-output")
    if out.exists():
        raise ValueError("release-output exists; preserve/move prior artifacts before packaging")
    if cmd == "macos" and sys.platform == "darwin":
        argv = ["bash", "scripts/release/macos.sh"]
        version = json.loads((ROOT / "apps/desktop/tauri.conf.json").read_text(encoding="utf-8"))["version"]
        arch = "aarch64" if os.uname().machine == "arm64" else os.uname().machine
        files = [versioned_names(version, "darwin-" + arch)[0]]
    elif cmd == "macos-candidate" and sys.platform == "darwin":
        argv = ["bash", "scripts/release/macos-candidate.sh"]
        files = ["AgentLink.app.candidate.tar.gz"]
    elif cmd == "windows" and os.name == "nt":
        argv = ["pwsh", "-NoProfile", "-File", "scripts/release/windows.ps1"]
        files = ["AgentLink-setup.exe"]
    else:
        raise ValueError("packaging must run on the selected native OS")
    sp.run(argv, cwd=ROOT, env=env, check=True)
    if sources() != before:
        raise ValueError("checkout changed during packaging; do not publish")
    # Signed updater artifacts are optional; bind their actual bytes too.
    if (out / "update-fragment.json").is_file():
        fragment = json.loads((out / "update-fragment.json").read_text(encoding="utf-8"))
        additions = [*fragment["files"], "update-fragment.json"]
        if any(Path(f).name != f for f in additions):
            raise ValueError("invalid updater artifact name")
        files = list(dict.fromkeys([*files, *additions]))
    # Bind the private review receipt as well as downloadable files; the
    # publisher will independently verify the actual signed macOS bytes.
    if (out / "macos-signer-proof.json").is_file():
        if cmd != "macos":
            raise ValueError("unexpected macOS signer proof")
        files.append("macos-signer-proof.json")
    provenance = {
        "schema": 1, "git_head": before["head"], "build_input_delta_sha256": before["build_input_delta_sha256"],
        "platform": cmd, "sha256": {f: sha(regular_output(out / f)) for f in files}}
    if cmd == "windows" and env.get("AGENTLINK_WINDOWS_ARTIFACT_VERSION"):
        fields = {n: env.get(n, "") for n in ("GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT")}
        if any(not value.isascii() or not value.isdecimal() or len(value) > 20 for value in fields.values()):
            raise ValueError("Windows artifact-only build lacks protected CI run identity")
        provenance["update_key_sha256"] = hashlib.sha256(env["AGENTLINK_UPDATE_PUBLIC_KEY"].strip().encode()).hexdigest()
        provenance["windows_artifact_ci"] = {
            "run_id": fields["GITHUB_RUN_ID"], "run_attempt": fields["GITHUB_RUN_ATTEMPT"],
            "event": "workflow_dispatch", "ref": "refs/heads/main", "commit": before["head"],
            "version": env["AGENTLINK_WINDOWS_ARTIFACT_VERSION"]}
    if cmd == "macos-candidate":
        fields = {n: env.get(n, "") for n in ("GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT")}
        if any(not value.isascii() or not value.isdecimal() or len(value) > 20 for value in fields.values()):
            raise ValueError("macOS candidate build lacks CI run identity")
        provenance["platform"] = "macos"
        provenance["update_key_sha256"] = hashlib.sha256(env["AGENTLINK_UPDATE_PUBLIC_KEY"].strip().encode()).hexdigest()
        provenance["mac_cert_sha1"] = env["AGENTLINK_LOCAL_HOST_CERT_SHA1"]
        provenance["macos_artifact_ci"] = {
            "run_id": fields["GITHUB_RUN_ID"], "run_attempt": fields["GITHUB_RUN_ATTEMPT"],
            "event": "workflow_dispatch", "ref": "refs/heads/main", "commit": before["head"],
            "version": env["AGENTLINK_MACOS_ARTIFACT_VERSION"]}
    # Include only fixed public provenance fields, never local paths or credentials.
    write_json(out / "build-provenance.json", provenance)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    sub = p.add_subparsers(dest="cmd", required=True)
    sub.add_parser("target")
    check = sub.add_parser("check", help="type-check without linking debug executables")
    check.add_argument("-p", "--package", action="append", default=[],
                       help="restrict to a changed Cargo package; repeat for multiple packages")
    package = sub.add_parser("package")
    package.add_argument("platform", choices=("macos", "macos-candidate", "windows"))
    r = sub.add_parser("run", help="run a build/test in this worktree's isolated environment")
    r.add_argument("command", nargs=argparse.REMAINDER)
    a = p.parse_args()
    if a.cmd == "target":
        print(layout())
    elif a.cmd == "package":
        release(a.platform)
    elif a.cmd == "check":
        packages = [part for package in a.package for part in ("-p", package)]
        sp.run(["cargo", "check", "--locked", "--all-targets",
                *(packages or ["--workspace"])], cwd=ROOT, env=environment(), check=True)
    else:
        if not a.command:
            p.error("expected a command after run")
        if a.command[0] == "cargo" and any(x.startswith(("--target-dir", "--config")) for x in a.command[1:]):
            p.error("overriding Cargo output paths/config is not supported in isolated builds")
        sp.run(a.command, cwd=ROOT, env=environment(), check=True)


if __name__ == "__main__":
    try:
        main()
    except sp.CalledProcessError as exc:
        sys.exit(exc.returncode or 1)
    except (KeyError, ValueError, OSError) as exc:
        sys.exit(f"build isolation: {exc}")
