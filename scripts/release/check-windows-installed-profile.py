#!/usr/bin/env python3
"""Exercise the Windows native candidate with the real default NSIS directory shape.

The actual installed payload is copied into an isolated LocalAppData/AgentLink.
Only this temporary owner's HOME, USERPROFILE, APPDATA and LOCALAPPDATA are used.
No owner credentials, GUI automation, external services, or OS profile changes.
"""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
from session_list_contract import verify_empty_session_list
import importlib.util
_owner_spec=importlib.util.spec_from_file_location("windows_fixture_owner",Path(__file__).with_name("windows-fixture-owner.py"))
_owner=importlib.util.module_from_spec(_owner_spec);_owner_spec.loader.exec_module(_owner)

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("installed", type=Path)
args = parser.parse_args()
installed = args.installed.resolve(strict=True)
assert os.name == "nt", "native Windows profile acceptance only"

with _owner.fixture_owner() as owner_sid, tempfile.TemporaryDirectory(prefix="agentlink-profile-", dir=os.environ["RUNNER_TEMP"]) as tmp:
    root = Path(tmp).resolve()
    _owner.protect_fixture(root,owner_sid)
    home = root / "Home"
    local = home / "AppData" / "Local"
    roaming = home / "AppData" / "Roaming"
    local.mkdir(parents=True)
    roaming.mkdir()
    _owner.model_localappdata_inheritance(root, local, owner_sid)
    env = dict(os.environ, HOME=str(home), USERPROFILE=str(home),
               LOCALAPPDATA=str(local), APPDATA=str(roaming))
    env.pop("AGENTLINK_TEST_IDENTITY", None)
    default = local / "AgentLink"
    # Copy every installed file, rather than selectively copying executables;
    # a real added installer resource must stay compatible with discovery.
    shutil.copytree(installed, default, symlinks=True)
    cli = default / "agentlink.exe"
    core = default / "agentlink-desktop.exe"
    assert core.is_file(), "missing actual desktop executable"

    def query(*arguments, timeout=180):
        run = subprocess.run([str(cli), "--json", *arguments], env=env,
                             text=True, encoding="utf-8", capture_output=True,
                             timeout=timeout, check=False)
        result = json.loads(run.stdout)
        if run.returncode or result.get("ok") is not True:
            error=result.get("error") or {}
            raise RuntimeError(f"isolated native fixture failed (exit {run.returncode}): {error.get('code','unknown')} {error.get('message','')}")
        return result["data"]

    # An older release can leave a zero-byte coordination file with inherited
    # LocalAppData RX ACEs before creating any identity. Exercise it using the
    # same native ACL model as real Windows, then require successful first
    # launch and persistence across reinstall. No private file is adopted.
    old_lock = local / ".agentlink-profile-init-v1.lock"
    old_lock.touch()
    assert old_lock.stat().st_size == 0
    original = query("identity", "init", "--profile", "installed-profile-check")
    assert old_lock.stat().st_size == 0
    assert original["device_id"] and original["fingerprint"]
    assert query("identity", "show", "--profile", "installed-profile-check") == original
    runtime = local / "AgentLink-data"
    vault = local / "AgentLink-credentials-v2"
    assert (runtime / ".devbridge-profile-v1").is_file()
    assert (vault / "credentials.sqlite3").is_file()
    for directory in (default,):
        assert not (directory / ".devbridge-profile-v1").exists()
        assert not (directory / "ipc").exists()

    # The installed desktop binary is the normal local shared-core entry
    # point. Verify a real authenticated local IPC session, not just --version.
    child = subprocess.Popen([str(core), "--shared-core-daemon"], env=env,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        deadline = time.monotonic() + 180
        while not (runtime / "ipc/core.sock.history.sqlite").is_file():
            if child.poll() is not None:
                out, err = child.communicate()
                raise RuntimeError(f"installed isolated core startup failed (exit {child.returncode}): {err.decode('utf-8', errors='replace')[-2000:]}")
            if time.monotonic() >= deadline:
                raise RuntimeError("isolated core readiness timeout")
            time.sleep(.25)
        sessions = query("session", "list")
        verify_empty_session_list(sessions)
        query("daemon", "--stop-idle")
        assert child.wait(timeout=60) == 0, "installed core did not stop cleanly"
    finally:
        if child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()

    # Emulate removal and reinstall of *only* the NSIS payload. No private
    # directory is moved or removed. Identity and workspace must persist.
    workspace = home / ".agentlink" / "workspace"
    workspace.mkdir(exist_ok=True)
    sentinel = workspace / "keep.txt"
    sentinel.write_text("fixture workspace", encoding="utf-8")
    default.rename(local / "removed-payload")
    shutil.copytree(installed, default, symlinks=True)
    assert query("identity", "show", "--profile", "installed-profile-check") == original
    assert sentinel.read_text(encoding="utf-8") == "fixture workspace"
    assert runtime.is_dir() and vault.is_dir()
    print("PASS: actual Windows payload at default install path, native encrypted identity/IPC and reinstall")
