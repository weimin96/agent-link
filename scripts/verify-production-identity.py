#!/usr/bin/env python3
"""Verify a production CLI binary rejects the dev identity flag and direct IPC.

Uses an isolated local Unix socket, no actual credentials, remote endpoints,
or persistent user settings. A native Windows named-pipe equivalent belongs
to the Windows acceptance suite.
"""
import argparse
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("cli", type=Path)
args = parser.parse_args()
cli = str(args.cli.resolve(strict=True))
for command in ("host", "connect"):
    result = subprocess.run([cli, command, "--help"], capture_output=True, text=True, encoding="utf-8", timeout=5)
    assert result.returncode == 0, result.stderr
    assert "--ephemeral-test-identity" not in result.stdout, command
    result = subprocess.run([cli, command, "--ephemeral-test-identity"], capture_output=True, text=True, encoding="utf-8", timeout=5)
    assert result.returncode != 0 and "unexpected argument" in result.stderr, result.stderr
assert os.name == "posix", "Unix IPC fixture only"
with tempfile.TemporaryDirectory(prefix="db-id-", dir="/tmp") as tmp:
    directory = Path(tmp).resolve()
    endpoint = directory / "core.sock"
    proc = subprocess.Popen([cli, "daemon", "--socket", str(endpoint)], stdin=subprocess.DEVNULL,
                            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    def request(body):
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
            client.settimeout(4)
            client.connect(str(endpoint))
            client.sendall(json.dumps(body).encode() + b"\n")
            with client.makefile("rb") as stream:
                return json.loads(stream.readline())
    try:
        for _ in range(100):
            if proc.poll() is not None:
                raise RuntimeError(proc.stderr.read().decode("utf-8"))
            if endpoint.exists():
                break
            time.sleep(0.05)
        connect = {"op":"connect_to_device","target_device_id":"98a4e339-d4fd-4781-a8c0-e27dcda5edb4","relay_url":"http://127.0.0.1:9","policy":"offline",
                   "preference":"auto","alias":"fixture","profile":"fixture",
                   "ephemeral_test":True,"invite_code":"ABCD-EF01-2345",
                   "requested_capabilities":["diagnostics"]}
        # Missing credential is malformed, not proof that a valid fixture request is denied.
        result = request(connect)
        assert result["type"] == "err" and result["code"] == "INVALID_ARGUMENT", result
        for credential in ({"kind":"cli"}, {"kind":"desktop", "device_id":"12345678-1234-4234-8234-123456789abc"}):
            result = request({**connect, "credential": credential})
            assert result["type"] == "err" and result["code"] == "PERMISSION_DENIED", result
            assert "test identity unavailable" in result["message"], result
        request({"op":"shutdown"})
        assert proc.wait(timeout=5) == 0
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=5)
print("PASS production host/connect reject development flags; raw same-user daemon IPC rejects fixture identity before network/credential access")
