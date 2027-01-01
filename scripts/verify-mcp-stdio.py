#!/usr/bin/env python3
"""No network, identity, or real session: check the native release MCP executable."""
import argparse
import json
import os
import pathlib
import subprocess
import tempfile

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("binary", type=pathlib.Path)
args = parser.parse_args()
binary = args.binary.resolve(strict=True)
with tempfile.TemporaryDirectory(prefix="db-mcp-") as tmp:
    endpoint = pathlib.Path(tmp) / "absent.sock"
    requests = [
        {"id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"release-smoke","version":"1"}}},
        {"method":"notifications/initialized"},
        {"id":2,"method":"tools/list"},
        {"id":3,"method":"ping"},
    ]
    stdin = "".join(json.dumps({"jsonrpc":"2.0",**r})+"\n" for r in requests)
    # The native entrypoint must not discover or initialize the owner's
    # default profile even if argument parsing changes in a later release.
    env = dict(os.environ, HOME=tmp, CFFIXED_USER_HOME=tmp)
    env.pop("AGENTLINK_TEST_IDENTITY", None)
    env.pop("DEVBRIDGE_TEST_IDENTITY", None)  # legacy debug environment
    if os.name == "nt":
        for key in ("APPDATA", "LOCALAPPDATA"):
            path = pathlib.Path(tmp) / key
            path.mkdir()
            env[key] = str(path)
        env["USERPROFILE"] = tmp
    p = subprocess.run([str(binary),"--socket",str(endpoint)], env=env, input=stdin, capture_output=True, text=True, encoding="utf-8", timeout=10, check=True)
    messages = [json.loads(line) for line in p.stdout.splitlines()]
    by_id = {r["id"]:r["result"] for r in messages}
    assert len(messages) == 3 and set(by_id) == {1,2,3}
    assert by_id[1]["protocolVersion"] == "2025-11-25"
    expected_name = "devbridge-mcp" if binary.stem == "devbridge-mcp" else "agentlink"
    assert binary.stem in {"agentlink-mcp", "devbridge-mcp"}
    assert by_id[1]["serverInfo"]["name"] == expected_name
    names = {t["name"] for t in by_id[2]["tools"]}
    assert {"session.inspect","task.observe","evidence.inspect","browser.document"} <= names
    assert not {"shell","exec","terminal.run","session.connect"} & names
    assert by_id[3] == {} and not endpoint.exists()
print("PASS native MCP stdio handshake and tool discovery (no daemon or network)")
