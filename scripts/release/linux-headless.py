#!/usr/bin/env python3
"""Create a verified Linux headless candidate, never a desktop or published release."""
from argparse import ArgumentParser
import hashlib
import json
import os
from pathlib import Path
import platform
import re
import struct
import subprocess
import tarfile
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[2]
ARCHES = {"x86_64": ("x64", 62), "aarch64": ("arm64", 183)}
SKILL = ROOT / "apps/desktop/resources/skills/agentlink/SKILL.md"
EMPTY = hashlib.sha256(b"").hexdigest()

def require(condition, message):
    if not condition:
        raise ValueError(message)

def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()

def verify_elf(path, arch):
    require(path.is_file() and not path.is_symlink(), "expected a regular executable")
    with path.open("rb") as f:
        header = f.read(64)
        require(len(header) == 64 and header[:6] == b"\x7fELF\x02\x01", "expected ELF64 little-endian")
        require(struct.unpack_from("<H", header, 18)[0] == ARCHES[arch][1], "wrong Linux ELF architecture")
        phoff = struct.unpack_from("<Q", header, 32)[0]
        entsize, count = struct.unpack_from("<HH", header, 54)
        require(entsize == 56 and 0 < count <= 1024 and phoff + entsize * count <= path.stat().st_size, "invalid ELF program headers")
        f.seek(phoff)
        for _ in range(count):
            require(struct.unpack_from("<I", f.read(entsize))[0] != 3, "dynamically linked candidate is not a portable musl binary")

def archive(binary_dir, output, version, arch):
    require(re.fullmatch(r"(?:0|[1-9][0-9]{0,8})\.(?:0|[1-9][0-9]{0,8})\.(?:0|[1-9][0-9]{0,8})", version), "invalid stable version")
    stem = f"AgentLink-{version}-linux-{ARCHES[arch][0]}"
    files = [(binary_dir / "agentlink", "agentlink", 0o755),
             (binary_dir / "agentlink-mcp", "agentlink-mcp", 0o755),
             (SKILL, "skills/agentlink/SKILL.md", 0o644),
             (ROOT / "LICENSE", "LICENSE", 0o644)]
    for src, name, mode in files:
        require(src.is_file() and not src.is_symlink(), f"missing candidate member {name}")
        if mode == 0o755:
            verify_elf(src, arch)
    if (ROOT / "NOTICE").is_file():
        files.append((ROOT / "NOTICE", "NOTICE", 0o644))
    package = output / (stem + ".tar.gz")
    with tarfile.open(package, "x:gz", format=tarfile.USTAR_FORMAT) as tf:
        for src, name, mode in files:
            info = tf.gettarinfo(str(src), arcname=stem + "/" + name)
            require(info.isfile(), "unsupported package member")
            info.uid = info.gid = info.mtime = 0
            info.uname = info.gname = ""
            info.mode = mode
            with src.open("rb") as f:
                tf.addfile(info, f)
    return package, [stem+"/"+name for _,name,_ in files]

def main():
    p = ArgumentParser(description=__doc__)
    p.add_argument("--version", required=True)
    p.add_argument("--arch", choices=ARCHES, required=True)
    p.add_argument("--source", required=True)
    p.add_argument("--output", type=Path, required=True)
    args=p.parse_args()
    version=tomllib.loads((ROOT/"Cargo.toml").read_text())["workspace"]["package"]["version"]
    require(version==args.version and platform.system()=="Linux" and platform.machine()==args.arch, "wrong native target/version")
    git = lambda *a: subprocess.check_output(["git",*a],cwd=ROOT,text=True).strip()
    require(os.environ.get("GITHUB_ACTIONS")=="true" and os.environ.get("GITHUB_EVENT_NAME")=="workflow_dispatch" and os.environ.get("GITHUB_REF")=="refs/heads/main" and os.environ.get("GITHUB_SHA")==args.source and git("rev-parse","HEAD")==args.source and not git("status","--porcelain"),"requires exact clean main workflow dispatch")
    triple=args.arch+"-unknown-linux-musl"
    bins=ROOT/"target"/triple/"release"
    require(not args.output.exists(),"candidate output already exists")
    args.output.mkdir(parents=True)
    package,names=archive(bins,args.output,version,args.arch)
    # Verify the exact bytes and execute only the native, freshly extracted tools.
    with tempfile.TemporaryDirectory(prefix="agentlink-headless-") as td:
        with tarfile.open(package,"r:gz") as tf:
            require(tf.getnames()==names and all(m.isfile() for m in tf.getmembers()),"unexpected archive structure")
            tf.extractall(td,filter="data")
        base=Path(td)/package.name.removesuffix(".tar.gz")
        for tool in ("agentlink","agentlink-mcp"):
            actual=base/tool
            require(digest(actual)==digest(bins/tool),"archive bytes changed")
            stdout=subprocess.check_output([str(actual),"--version"],text=True,timeout=15)
            require(re.search(r"\b"+re.escape(version)+r"\b",stdout) is not None,"bundled tool version mismatch")
    require(not git("status","--porcelain"),"source changed during packaging")
    key=os.environ.get("AGENTLINK_UPDATE_PUBLIC_KEY","").strip()
    require(key,"missing public update verification key")
    receipt={"schema":1,"platform":"linux-"+args.arch,"git_head":args.source,
      "linux_artifact_ci":{"run_id":os.environ["GITHUB_RUN_ID"],"run_attempt":os.environ["GITHUB_RUN_ATTEMPT"],"event":"workflow_dispatch","ref":"refs/heads/main","commit":args.source,"version":version},
      "build_input_delta_sha256":EMPTY,"update_key_sha256":hashlib.sha256(key.encode()).hexdigest(),"sha256":{package.name:digest(package)}}
    (args.output/"build-provenance.json").write_text(json.dumps(receipt,indent=2)+"\n")
    print("LINUX_HEADLESS_CANDIDATE_VERIFIED",package.name,receipt["sha256"][package.name])

if __name__=="__main__": main()
