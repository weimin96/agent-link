#!/usr/bin/env python3
"""Desktop package gates; synthetic archives, no live install or IPC."""
import importlib.util
import io
import json
import os
from pathlib import Path
import tarfile
import tempfile
import unittest
import tomllib
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("bundled_tools", ROOT / "scripts/release/bundled-tools.py")
tools = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tools)


class BundleTests(unittest.TestCase):
    def test_all_builds_include_same_config(self):
        cfg = json.loads((ROOT / "apps/desktop/tauri.bundle-tools.conf.json").read_text(encoding="utf-8"))
        self.assertEqual(cfg["bundle"]["externalBin"], ["sidecars/agentlink", "sidecars/agentlink-mcp", "sidecars/devbridge", "sidecars/devbridge-mcp"])
        main = json.loads((ROOT / "apps/desktop/tauri.conf.json").read_text(encoding="utf-8"))
        self.assertEqual(main["bundle"]["resources"]["resources/skills/agentlink/SKILL.md"], "skills/agentlink/SKILL.md")
        self.assertTrue(tools.SKILL_SOURCE.is_file())
        nsis = main["bundle"]["windows"]["nsis"]
        self.assertEqual(nsis["installMode"], "currentUser")
        hook = (ROOT / "apps/desktop" / nsis["installerHooks"]).read_text(encoding="utf-8")
        self.assertIn("NSIS_HOOK_PREUNINSTALL", hook)
        self.assertIn("$UpdateMode <> 1", hook)
        self.assertIn("$PassiveMode <> 1", hook)
        self.assertIn("--remove-agentlink-skill-link", hook)
        self.assertNotIn("RMDir", hook)
        for name in ["macos.sh", "windows.ps1"]:
            script = (ROOT / "scripts/release" / name).read_text(encoding="utf-8")
            with self.subTest(name=name):
                self.assertIn("tauri.bundle-tools.conf.json", script)
                self.assertIn("bundled-tools.py stage", script)

    def test_canonical_build_release_names_preserve_installed_identity(self):
        cargo=tomllib.loads((ROOT/"apps/desktop/Cargo.toml").read_text(encoding="utf-8"))
        self.assertEqual(cargo["package"]["name"],"agentlink-desktop")
        self.assertEqual(cargo["bin"][0]["name"],tools.LEGACY_DESKTOP_EXE)
        cfg=json.loads((ROOT/"apps/desktop/tauri.conf.json").read_text(encoding="utf-8"))
        self.assertEqual(cfg["productName"]+".app",tools.APP_BUNDLE)
        self.assertEqual(cfg["identifier"],"dev.devbridge.desktop")
        # Tauri automatically overlays the per-platform config on Windows.
        # Its existing NSIS product/registry/install directory must not change.
        win = json.loads((ROOT/"apps/desktop/tauri.windows.conf.json").read_text(encoding="utf-8"))
        self.assertEqual(win, {"productName": "DevBridge"})
        workflow=(ROOT/".github/workflows/release.yml").read_text(encoding="utf-8")
        for name in ("AGENTLINK_UPDATE_PUBLIC_KEY","AGENTLINK_MAC_CERT_SHA1","-p agentlink-cli","-p agentlink-storage"):
            self.assertIn(name,workflow)
        self.assertNotIn("DEVBRIDGE_",workflow)
        self.assertNotIn("SCCACHE_DIR: ${{ runner.temp }}",workflow)
        self.assertIn("Join-Path $env:RUNNER_TEMP 'devbridge-rustc-objects'",workflow)
        for name,artifact in (("macos.sh","AgentLink.dmg"),("macos-candidate.sh","AgentLink.app.candidate.tar.gz"),("windows.ps1","AgentLink-setup.exe")):
            script=(ROOT/"scripts/release"/name).read_text(encoding="utf-8")
            self.assertIn(artifact,script)
            self.assertIn("AGENTLINK_UPDATE_PUBLIC_KEY" if name!="macos.sh" else "AGENTLINK_UPDATE_ENDPOINT",script)
            self.assertNotIn("DEVBRIDGE_",script)
    def test_stage_reads_utf8_configuration_and_preserves_all_native_bytes(self):
        # Exercise the actual stage routine against the tracked Tauri config,
        # including its Chinese shortDescription, and a local synthetic x64 PE.
        # CI can run this with -W error::EncodingWarning even when its host
        # locale happens to be UTF-8.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            desktop = root / "apps" / "desktop"
            desktop.mkdir(parents=True)
            source = (ROOT / "apps/desktop/tauri.conf.json").read_bytes()
            self.assertTrue(any(b > 127 for b in source))
            (desktop / "tauri.conf.json").write_bytes(source)
            version = json.loads(source)["version"]
            target = root / "target"
            release = target / "release"
            release.mkdir(parents=True)
            triple = "x86_64-pc-windows-msvc"
            suffix = ".exe" if os.name == "nt" else ""
            header = b"MZ" + bytes(58) + (64).to_bytes(4, "little") + b"PE\0\0d\x86"
            for tool in tools.CANONICAL:
                (release / (tool + suffix)).write_bytes(header + tool.encode("ascii"))

            with patch.object(tools, "ROOT", root), patch.object(tools, "DESKTOP", desktop), \
                    patch.object(tools.subprocess, "check_output",
                                 side_effect=[str(target) + "\n", "host: " + triple + "\n"]) as output, \
                    patch.object(tools, "check_pair") as check_pair:
                tools.stage()
                check_pair.assert_called_once_with(release, version, tools.CANONICAL)
                self.assertEqual(output.call_args_list[0].kwargs["encoding"], "utf-8")
                self.assertEqual(output.call_args_list[0].kwargs["env"]["PYTHONIOENCODING"], "utf-8")
                self.assertEqual(output.call_args_list[1].kwargs["encoding"], "utf-8")
            for tool in tools.NAMES:
                staged = desktop / "sidecars" / f"{tool}-{triple}{suffix}"
                original = release / (tools.ALIASES.get(tool, tool) + suffix)
                self.assertEqual(staged.read_bytes(), original.read_bytes())

    def test_update_feed_reads_utf8_source_version(self):
        feed_spec = importlib.util.spec_from_file_location(
            "update_feed", ROOT / "scripts/release/update-feed.py")
        feed = importlib.util.module_from_spec(feed_spec)
        feed_spec.loader.exec_module(feed)
        version = json.loads((ROOT / "apps/desktop/tauri.conf.json").read_bytes())["version"]
        with patch.dict(os.environ, {"AGENTLINK_LOCAL_INTERNAL_RELEASE": "1",
                                     "AGENTLINK_LOCAL_RELEASE_VERSION": version}, clear=True):
            self.assertEqual(feed.validated_version(), version)

    def test_archive_requires_actual_both_members_and_matching_bytes(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp) / "AgentLink.app/Contents/MacOS"
            base.mkdir(parents=True)
            skill = base.parent / "Resources" / tools.SKILL_PATH
            skill.parent.mkdir(parents=True)
            skill.write_bytes(tools.SKILL_SOURCE.read_bytes())
            arch = Path(tmp) / "AgentLink.app.tar.gz"
            for name in tools.NAMES:
                (base / name).write_bytes(name.encode())
            def write(names, mutate=False, include_skill=True):
                with tarfile.open(arch, "w:gz") as tf:
                    for name in names:
                        blob = (b"wrong" if mutate else name.encode())
                        info = tarfile.TarInfo("AgentLink.app/Contents/MacOS/" + name)
                        info.size = len(blob)
                        info.mode = 0o755
                        tf.addfile(info, io.BytesIO(blob))
                    if include_skill:
                        blob = skill.read_bytes()
                        info = tarfile.TarInfo("AgentLink.app/Contents/Resources/" + tools.SKILL_PATH.as_posix())
                        info.size = len(blob)
                        info.mode = 0o644
                        tf.addfile(info, io.BytesIO(blob))
            write(tools.NAMES)
            tools.verify_archive(arch, base)
            with tarfile.open(arch, "w:gz") as tf:
                info = tarfile.TarInfo("DevBridge.app/Contents/old")
                info.size = 3
                tf.addfile(info, io.BytesIO(b"old"))
            with self.assertRaisesRegex(ValueError, "noncanonical updater bundle root"):
                tools.verify_archive(arch, base)
            write(tools.NAMES,include_skill=False)
            with self.assertRaises(ValueError):
                tools.verify_archive(arch, base)
            write(tools.NAMES)
            skill.write_bytes(b"invalid skill")
            with self.assertRaises(ValueError):
                tools.verify_archive(arch, base)
            skill.write_bytes(tools.SKILL_SOURCE.read_bytes())
            for names, mutate in [(tools.NAMES[:1], False), (tools.NAMES, True),
                                  ([*tools.NAMES, tools.NAMES[0]], False)]:
                write(names, mutate)
                with self.assertRaises(ValueError):
                    tools.verify_archive(arch, base)

    def test_windows_workflow_is_candidate_only(self):
        workflow = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
        self.assertIn("scripts/worktree-build.py package windows", workflow)
        self.assertIn("permissions:\n  contents: read", workflow)
        self.assertNotIn("secrets.", workflow)
        self.assertNotIn("pull_request", workflow)
        self.assertNotIn("push:", workflow)

    def test_win_x64_arch_rejects_wrong_or_truncated_machine(self):
        with tempfile.TemporaryDirectory() as tmp:
            binary = Path(tmp) / "tool.exe"
            for machine in [b"PE\0\0d\x86", b"PE\0\0L\x01", b"PE", b""]:
                binary.write_bytes(b"MZ" + bytes(58) + (64).to_bytes(4, "little") + machine)
                if machine == b"PE\0\0d\x86":
                    tools.check_arch(binary, "x86_64-pc-windows-msvc")
                else:
                    with self.assertRaises(ValueError):
                        tools.check_arch(binary, "x86_64-pc-windows-msvc")

    def test_rejects_wrong_version(self):
        with self.assertRaises(ValueError):
            tools.check_version("agentlink", "agentlink 0.1.4", "0.1.5")
        with self.assertRaises(ValueError):
            tools.check_version("agentlink-mcp", "agentlink-mcp 0.1.5-other", "0.1.5")
        tools.check_version("agentlink-mcp", "agentlink-mcp 0.1.5", "0.1.5")
        tools.check_version("devbridge-mcp", "devbridge-cli 0.1.5", "0.1.5")
        tools.check_version("devbridge", "devbridge 0.1.5", "0.1.5")


if __name__ == "__main__":
    unittest.main()
