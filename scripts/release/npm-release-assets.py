"""Public GitHub release verification and stage-only npm OIDC submission."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import urllib.request
import urllib.error
from urllib.parse import quote
from artifact_names import versioned_names

REPO = "weimin96/agent-link"
DESKTOP = ("darwin-aarch64", "windows-x86_64")
LINUX = ("linux-x86_64", "linux-aarch64")
LIMIT = 128 * 1024 * 1024

def require(ok, msg):
    if not ok:
        raise ValueError(msg)

def headless_name(version, platform):
    slug = {"linux-x86_64": "linux-x64", "linux-aarch64": "linux-arm64"}[platform]
    require(re.fullmatch(r"(?:0|[1-9][0-9]{0,8})(?:\.(?:0|[1-9][0-9]{0,8})){2}", version), "invalid release version")
    return "AgentLink-" + version + "-" + slug + ".tar.gz"

def asset_url(version, name):
    return f"https://github.com/{REPO}/releases/download/v{version}/{name}"

def expected_names(version):
    result = {"SHA256SUMS"}
    for platform in DESKTOP:
        installer, updater = versioned_names(version, platform)
        result.update((installer, updater, updater + ".sig"))
    for platform in LINUX:
        name = headless_name(version, platform)
        result.update((name, name + ".sig"))
    return result

def digest(path):
    require(path.is_file() and not path.is_symlink(), "expected regular asset")
    with path.open("rb") as src:
        return hashlib.file_digest(src, "sha256").hexdigest()

def gh(*args, **kwargs):
    return subprocess.check_output(["gh", *args], env={**os.environ, "GH_HOST":"github.com", "GH_PROMPT_DISABLED":"1"}, text=True, **kwargs).strip()

def api(path, **kwargs):
    return json.loads(gh("api", "--hostname", "github.com", f"repos/{REPO}/{path}", **kwargs))

def release_identity(rel, tag, head):
    require(type(rel.get("id")) is int and rel["id"] > 0 and rel.get("tag_name") == tag
            and rel.get("target_commitish") == head and rel.get("draft") is False
            and rel.get("prerelease") is False, "release does not match reviewed public source")

def verify_tag(tag, head):
    require(api("commits/" + tag, timeout=30)["sha"] == head
            and api("compare/" + head + "...main", timeout=30)["status"] in ("identical", "ahead"),
            "release source must be on public main")

def public_version(name, version):
    url = "https://registry.npmjs.org/" + quote(name, safe="@") + "/" + version
    try:
        with urllib.request.urlopen(url, timeout=15) as response:
            require(response.geturl() == url, "unexpected registry redirect")
            return json.load(response)
    except urllib.error.HTTPError as exc:
        if exc.code == 404:
            return None
        raise

def stage_packages(root, version, rows):
    require(os.environ.get("GITHUB_ACTIONS") == "true" and os.environ.get("GITHUB_REPOSITORY") == REPO
            and os.environ.get("GITHUB_WORKFLOW") == "Stage verified AgentLink npm packages"
            and bool(os.environ.get("ACTIONS_ID_TOKEN_REQUEST_URL")) and bool(os.environ.get("ACTIONS_ID_TOKEN_REQUEST_TOKEN")),
            "stage only from the designated GitHub-hosted OIDC workflow")
    require(not os.environ.get("NODE_AUTH_TOKEN") and not os.environ.get("NPM_TOKEN"), "long-lived token is not allowed")
    for row in rows:
        archive = root / row["file"]
        existing = public_version(row["package"], version)
        if existing is not None:
            with archive.open("rb") as f:
                sha = hashlib.file_digest(f, "sha1").hexdigest()
            require(existing.get("name") == row["package"] and existing.get("version") == version
                    and existing.get("dist", {}).get("shasum") == sha,
                    "existing registry bytes differ; do not overwrite")
            print("Already public and verified:", row["package"], flush=True)
            continue
        # The maintainer must approve each pending stage via npm's own 2FA flow.
        subprocess.run(["npm", "stage", "publish", str(archive), "--access", "public",
                        "--ignore-scripts", "--registry=https://registry.npmjs.org"], check=True, timeout=600)
