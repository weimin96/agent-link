#!/usr/bin/env python3
"""Desktop package gates; synthetic archives, no live install or IPC."""
import importlib.util
import io
import json
from pathlib import Path
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("bundled_tools", ROOT / "scripts/release/bundled-tools.py")
tools = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tools)


class BundleTests(unittest.TestCase):
    def test_all_builds_include_same_config(self):
        cfg = json.loads((ROOT / "apps/desktop/tauri.bundle-tools.conf.json").read_text())
        self.assertEqual(cfg["bundle"]["externalBin"], ["sidecars/agentlink", "sidecars/agentlink-mcp", "sidecars/devbridge", "sidecars/devbridge-mcp"])
        main = json.loads((ROOT / "apps/desktop/tauri.conf.json").read_text())
        self.assertEqual(main["bundle"]["resources"]["resources/skills/agentlink/SKILL.md"], "skills/agentlink/SKILL.md")
        self.assertTrue(tools.SKILL_SOURCE.is_file())
        nsis = main["bundle"]["windows"]["nsis"]
        self.assertEqual(nsis["installMode"], "currentUser")
        hook = (ROOT / "apps/desktop" / nsis["installerHooks"]).read_text()
        self.assertIn("NSIS_HOOK_PREUNINSTALL", hook)
        self.assertIn("$UpdateMode <> 1", hook)
        self.assertIn("$PassiveMode <> 1", hook)
        self.assertIn("--remove-agentlink-skill-link", hook)
        self.assertNotIn("RMDir", hook)
        for name in ["macos.sh", "windows.ps1"]:
            script = (ROOT / "scripts/release" / name).read_text()
            with self.subTest(name=name):
                self.assertIn("tauri.bundle-tools.conf.json", script)
                self.assertIn("bundled-tools.py stage", script)

    def test_archive_requires_actual_both_members_and_matching_bytes(self):
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp) / "DevBridge.app/Contents/MacOS"
            base.mkdir(parents=True)
            skill = base.parent / "Resources" / tools.SKILL_PATH
            skill.parent.mkdir(parents=True)
            skill.write_bytes(tools.SKILL_SOURCE.read_bytes())
            arch = Path(tmp) / "DevBridge.app.tar.gz"
            for name in tools.NAMES:
                (base / name).write_bytes(name.encode())
            def write(names, mutate=False, include_skill=True):
                with tarfile.open(arch, "w:gz") as tf:
                    for name in names:
                        blob = (b"wrong" if mutate else name.encode())
                        info = tarfile.TarInfo("DevBridge.app/Contents/MacOS/" + name)
                        info.size = len(blob)
                        info.mode = 0o755
                        tf.addfile(info, io.BytesIO(blob))
                    if include_skill:
                        blob = skill.read_bytes()
                        info = tarfile.TarInfo("DevBridge.app/Contents/Resources/" + tools.SKILL_PATH.as_posix())
                        info.size = len(blob)
                        info.mode = 0o644
                        tf.addfile(info, io.BytesIO(blob))
            write(tools.NAMES)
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
        workflow = (ROOT / ".github/workflows/release.yml").read_text()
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
