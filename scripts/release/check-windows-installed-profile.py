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

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("installed", type=Path)
args = parser.parse_args()
installed = args.installed.resolve(strict=True)
assert os.name == "nt", "native Windows profile acceptance only"

with tempfile.TemporaryDirectory(prefix="agentlink-profile-", dir=os.environ["RUNNER_TEMP"]) as tmp:
    root = Path(tmp).resolve()
    home = root / "Home"
    local = home / "AppData" / "Local"
    roaming = home / "AppData" / "Roaming"
    local.mkdir(parents=True)
    roaming.mkdir()
    env = dict(os.environ, HOME=str(home), USERPROFILE=str(home),
               LOCALAPPDATA=str(local), APPDATA=str(roaming))
    env.pop("AGENTLINK_TEST_IDENTITY", None)
    env.pop("DEVBRIDGE_TEST_IDENTITY", None)
    default = local / "AgentLink"
    legacy_install = local / "DevBridge"
    # Copy every installed file, rather than selectively copying executables;
    # a real added installer resource must stay compatible with discovery.
    shutil.copytree(installed, default, symlinks=True)
    shutil.copytree(installed, legacy_install, symlinks=True)
    cli = default / "agentlink.exe"
    core = next((default / name for name in ("agentlink-desktop.exe", "devbridge-desktop.exe")
                 if (default / name).is_file()), None)
    assert core is not None, "missing actual desktop executable"

    def query(*arguments, timeout=180):
        run = subprocess.run([str(cli), "--json", *arguments], env=env,
                             text=True, encoding="utf-8", capture_output=True,
                             timeout=timeout, check=True)
        result = json.loads(run.stdout)
        assert result["ok"] is True
        return result["data"]

    original = query("identity", "init", "--profile", "installed-profile-check")
    assert original["device_id"] and original["fingerprint"]
    assert query("identity", "show", "--profile", "installed-profile-check") == original
    runtime = local / "AgentLink-data"
    vault = local / "AgentLink-credentials-v2"
    assert (runtime / ".devbridge-profile-v1").is_file()
    assert (vault / "credentials.sqlite3").is_file()
    for directory in (default, legacy_install):
        assert not (directory / ".devbridge-profile-v1").exists()
        assert not (directory / "ipc").exists()

    # The installed desktop binary is the normal local shared-core entry
    # point. Verify a real authenticated local IPC session, not just --version.
    child = subprocess.Popen([str(core), "--shared-core-daemon"], env=env,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        deadline = time.monotonic() + 180
        while not (runtime / "ipc/core.sock.history.sqlite").is_file():
            assert child.poll() is None, "installed core startup failed"
            if time.monotonic() >= deadline:
                raise RuntimeError("isolated core readiness timeout")
            time.sleep(.25)
        sessions = query("session", "list")
        assert sessions in ([], {"sessions": []}), "expected an isolated empty session list"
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
