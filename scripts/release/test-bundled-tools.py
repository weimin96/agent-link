#!/usr/bin/env python3
"""Desktop package gates; synthetic archives, no live install or IPC."""
import importlib.util
import io
import json
import os
import shutil
import subprocess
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
    def test_empty_session_contract_data(self):
        from session_list_contract import verify_empty_session_list
        verify_empty_session_list({"sessions": [], "ended": []})
        for bad in ([], {"sessions": []}, {"sessions": ["active"], "ended": []},
                    {"sessions": [], "ended": ["ended"]}, {"sessions": [], "ended": [], "unknown": True}):
            with self.assertRaises(ValueError):
                verify_empty_session_list(bad)

    def test_all_builds_include_same_config(self):
        cfg = json.loads((ROOT / "apps/desktop/tauri.bundle-tools.conf.json").read_text(encoding="utf-8"))
        self.assertEqual(cfg["bundle"]["externalBin"], ["sidecars/agentlink", "sidecars/agentlink-mcp"])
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

    def test_canonical_build_release_names_use_agentlink_identity(self):
        cargo=tomllib.loads((ROOT/"apps/desktop/Cargo.toml").read_text(encoding="utf-8"))
        self.assertEqual(cargo["package"]["name"],"agentlink-desktop")
        self.assertEqual(cargo["bin"][0]["name"],tools.DESKTOP_EXE)
        cfg=json.loads((ROOT/"apps/desktop/tauri.conf.json").read_text(encoding="utf-8"))
        self.assertEqual(cfg["productName"]+".app",tools.APP_BUNDLE)
        self.assertEqual(cfg["identifier"],"dev.agentlink.desktop")
        win = json.loads((ROOT/"apps/desktop/tauri.windows.conf.json").read_text(encoding="utf-8"))
        self.assertEqual(win, {"productName": "AgentLink"})
        workflow=(ROOT/".github/workflows/release.yml").read_text(encoding="utf-8")
        for name in ("AGENTLINK_UPDATE_PUBLIC_KEY","AGENTLINK_MAC_CERT_SHA1","-p agentlink-cli","-p agentlink-storage"):
            self.assertIn(name,workflow)
        self.assertNotIn("SCCACHE_DIR: ${{ runner.temp }}",workflow)
        self.assertIn("Join-Path $env:RUNNER_TEMP 'agentlink-rustc-objects'",workflow)
        for name,artifact in (("macos.sh","artifact_names.py"),("macos-candidate.sh","AgentLink.app.candidate.tar.gz"),("windows.ps1","AgentLink-setup.exe")):
            script=(ROOT/"scripts/release"/name).read_text(encoding="utf-8")
            self.assertIn(artifact,script)
            self.assertIn("AGENTLINK_UPDATE_PUBLIC_KEY" if name!="macos.sh" else "AGENTLINK_UPDATE_ENDPOINT",script)
    def test_versioned_distributions_and_exact_fragment_names(self):
        import artifact_names
        self.assertEqual(artifact_names.versioned_names("0.2.2","darwin-aarch64"),
                         ("AgentLink-0.2.2-macos-arm64.dmg","AgentLink-0.2.2-macos-arm64.app.tar.gz"))
        self.assertEqual(artifact_names.versioned_names("0.2.2","windows-x86_64"),
                         ("AgentLink-0.2.2-windows-x64-setup.exe",)*2)
        for version in ("../0.2.2","0.2.02","0.2.2-beta","v0.2.2","0.2.2\n"):
            with self.assertRaises(ValueError):artifact_names.versioned_names(version,"darwin-aarch64")
        feed_spec=importlib.util.spec_from_file_location("update_feed",ROOT/"scripts/release/update-feed.py")
        feed=importlib.util.module_from_spec(feed_spec);feed_spec.loader.exec_module(feed)
        for platform in ("darwin-aarch64","windows-x86_64"):
            updater=artifact_names.versioned_names("0.2.2",platform)[1]
            feed.validate_artifact_layout("0.2.2",platform,updater,updater+".sig",[])
            with self.assertRaises(ValueError):
                feed.validate_artifact_layout("0.2.1",platform,updater,updater+".sig",[])
            with self.assertRaises(ValueError):
                feed.validate_artifact_layout("0.2.2",platform,updater,updater+".sig",["agentlink-cli.zip"])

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
            self.assertEqual({p.name for p in (desktop / "sidecars").iterdir()},
                             {f"{name}-{triple}{suffix}" for name in tools.CANONICAL})
            for tool in tools.CANONICAL:
                staged = desktop / "sidecars" / f"{tool}-{triple}{suffix}"
                original = release / (tool + suffix)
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
            binary_names = (tools.DESKTOP_EXE, *tools.CANONICAL)
            for name in binary_names:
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
            write(binary_names)
            tools.verify_archive(arch, base)
            with tarfile.open(arch, "w:gz") as tf:
                info = tarfile.TarInfo("Wrong.app/Contents/old")
                info.size = 3
                tf.addfile(info, io.BytesIO(b"old"))
            with self.assertRaisesRegex(ValueError, "noncanonical updater bundle root"):
                tools.verify_archive(arch, base)
            write(binary_names,include_skill=False)
            with self.assertRaises(ValueError):
                tools.verify_archive(arch, base)
            write(binary_names)
            skill.write_bytes(b"invalid skill")
            with self.assertRaises(ValueError):
                tools.verify_archive(arch, base)
            skill.write_bytes(tools.SKILL_SOURCE.read_bytes())
            for names, mutate in [(binary_names[:1], False), (binary_names, True),
                                  ([*binary_names, binary_names[0]], False),
                                  ([*binary_names, "agentlink"], False),
                                  ([*binary_names, "agentlink-mcp"], False)]:
                write(names, mutate)
                with self.assertRaises(ValueError):
                    tools.verify_archive(arch, base)

    def test_failed_packaging_keeps_only_reusable_compiler_objects(self):
        workflow=(ROOT/".github/workflows/release.yml").read_text(encoding="utf-8")
        for name in ("Save confirmed compiler-object cache","Save confirmed macOS compiler-object cache","Save Linux compiler objects only"):
            step=workflow.split("name: "+name,1)[1].split("      - name:",1)[0]
            self.assertIn("always() && !cancelled()",step)
            self.assertIn("cache_report.outputs.populated == 'true'",step)
            self.assertIn("path: ${{ env.SCCACHE_DIR }}",step)
        linux=workflow.split("  linux:\n",1)[1]
        self.assertIn("SCCACHE_CACHE_SIZE: '768M'",linux)
        self.assertIn("Restore bounded Linux compiler-object cache",linux)
        self.assertIn("matrix.target",linux)
        self.assertIn("dependency-cache.py Cargo.lock",linux)
        self.assertNotIn("path: target/",linux)

    def test_windows_workflow_is_candidate_only(self):
        workflow = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8")
        self.assertIn("scripts/worktree-build.py package windows", workflow)
        self.assertIn("permissions:\n  contents: read", workflow)
        self.assertNotIn("secrets.", workflow)
        self.assertNotIn("pull_request", workflow)
        self.assertNotIn("push:", workflow)

    def test_macos_cache_contract_is_native_object_only_and_private_data_free(self):
        workflow=(ROOT/".github/workflows/release.yml").read_text(encoding="utf-8")
        mac=workflow.split("  macos:\n",1)[1].split("  linux:\n",1)[0]
        self.assertIn("SCCACHE_CACHE_SIZE: '2G'",mac)
        self.assertIn("SCCACHE_GHA_ENABLED: 'off'",mac)
        self.assertIn('cache_dir="$RUNNER_TEMP/agentlink-rustc-objects"',mac)
        self.assertIn("dependency-cache.py Cargo.lock",mac)
        self.assertIn("xcrun --sdk macosx --show-sdk-build-version",mac)
        self.assertIn("hashFiles('rust-toolchain.toml')",mac)
        self.assertIn("runner.arch",mac)
        self.assertIn("steps.cache_enable.outputs.enabled == 'true'",mac)
        self.assertEqual(mac.count("path: ${{ env.SCCACHE_DIR }}"),3)
        self.assertEqual(mac.count("actions/cache/"),3)
        self.assertNotIn("secrets.",mac)
        self.assertNotIn("pull_request",workflow)
        self.assertLess(mac.index("Save compiler cache checkpoint before desktop build"),
                        mac.index("Build native ARM64 application candidate"))

        spec=importlib.util.spec_from_file_location("dependency_cache",ROOT/"scripts/release/dependency-cache.py")
        key=importlib.util.module_from_spec(spec);spec.loader.exec_module(key)
        with tempfile.TemporaryDirectory() as tmp:
            lock=Path(tmp)/"Cargo.lock"
            def fingerprint(own,dep):
                lock.write_text(f'[[package]]\nname = "agentlink"\nversion = "{own}"\n\n'
                                f'[[package]]\nname = "external"\nversion = "{dep}"\nsource = "registry+https://example.invalid"\n',
                                encoding="utf-8")
                return key.dependency_fingerprint(lock)
            self.assertEqual(fingerprint("0.2.1","1.0.0"),fingerprint("0.2.2","1.0.0"))
            self.assertNotEqual(fingerprint("0.2.1","1.0.0"),fingerprint("0.2.1","1.0.1"))

    @unittest.skipIf(os.name=="nt" or not shutil.which("bash"),"Bash cache helper")
    def test_macos_cache_helper_rejects_unhealthy_unpopulated_or_linked_objects(self):
        script=ROOT/"scripts/release/macos-compiler-cache.sh"
        with tempfile.TemporaryDirectory() as tmp:
            root=Path(tmp).resolve()
            cache=root/"agentlink-rustc-objects";cache.mkdir()
            exe=root/"sccache"
            exe.write_text("""#!/bin/sh
case "$1" in
 --start-server|--zero-stats) exit 0 ;;
 --show-stats)
  printf 'Compile requests %s\\nCache location Local disk: "%s"\\nMax cache size %s\\n' "$REQUESTS" "$LOCATION" "$MAX_SIZE" ;;
 *) exit 2 ;;
esac
""",encoding="utf-8")
            exe.chmod(0o755)
            env_file=root/"env";out=root/"output"
            env={"PATH":os.environ["PATH"],"RUNNER_TEMP":str(root),"SCCACHE_DIR":str(cache),
                 "SCCACHE_GHA_ENABLED":"off","SCCACHE_PATH":str(exe),"GITHUB_ENV":str(env_file),
                 "GITHUB_OUTPUT":str(out),"LOCATION":str(cache),"MAX_SIZE":"2 GiB","REQUESTS":"1",
                 "AGENTLINK_SCCACHE_EXE":str(exe)}
            def run(mode,**overrides):
                env_file.unlink(missing_ok=True);out.unlink(missing_ok=True)
                subprocess.run(["bash",str(script),mode],env={**env,**overrides},capture_output=True,check=True)
                return out.read_text(encoding="utf-8") if out.exists() else ""
            self.assertEqual(run("Enable"),"enabled=true\n")
            self.assertIn("RUSTC_WRAPPER="+str(exe),env_file.read_text(encoding="utf-8"))
            self.assertEqual(run("Enable",LOCATION=str(root)),"")
            self.assertEqual(run("Enable",MAX_SIZE="4 GiB"),"")
            self.assertEqual(run("Enable",SCCACHE_GHA_ENABLED="on"),"")
            self.assertEqual(run("Report"),"")
            (cache/"object").write_bytes(b"synthetic cached compiler object")
            self.assertEqual(run("Report"),"populated=true\n")
            self.assertEqual(run("Report",REQUESTS="0"),"")
            (cache/"link").symlink_to(root)
            self.assertEqual(run("Enable"),"")
            self.assertEqual(run("Report"),"")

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
        with self.assertRaises(ValueError):
            tools.check_version("unknown-cli", "unknown-cli 0.1.5", "0.1.5")
        with self.assertRaises(ValueError):
            tools.check_version("unknown-tool", "unknown-tool 0.1.5", "0.1.5")

    def test_install_gate_requires_exact_macos_executables_and_regular_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in (*tools.CANONICAL, tools.DESKTOP_EXE):
                (root / name).write_bytes(b"synthetic")
            tools.check_installed_layout(root, mac=True)
            unexpected = root / "unexpected"
            unexpected.write_bytes(b"synthetic")
            with self.assertRaises(ValueError):
                tools.check_installed_layout(root, mac=True)
            unexpected.unlink()
            if os.name != "nt":
                (root / "unexpected").symlink_to(root / "absent")
                with self.assertRaises(ValueError):
                    tools.check_installed_layout(root, mac=True)
                (root / "unexpected").unlink()
            for name in (*tools.CANONICAL, tools.DESKTOP_EXE):
                (root / name).rename(root / (name + ".exe"))
            tools.check_installed_layout(root, mac=False)

    def test_release_profile_is_optimized_stripped_and_keeps_unwind(self):
        profile=tomllib.loads((ROOT/"Cargo.toml").read_text(encoding="utf-8"))["profile"]["release"]
        per_package=profile.pop("package")
        self.assertEqual(profile,{"opt-level":3,"lto":"thin","codegen-units":1,
                                  "strip":"symbols","incremental":False})
        self.assertEqual(per_package, {name:{"codegen-units":4} for name in (
            "agentlink-application","agentlink-session-core","agentlink-cli","agentlink-desktop")})

    def test_profile_changes_refresh_cache_without_losing_locked_dependency_fallback(self):
        spec=importlib.util.spec_from_file_location("dependency_cache",ROOT/"scripts/release/dependency-cache.py")
        key=importlib.util.module_from_spec(spec);spec.loader.exec_module(key)
        with tempfile.TemporaryDirectory() as tmp:
            manifest=Path(tmp)/"Cargo.toml"
            def fingerprint(version,units):
                manifest.write_text(f'[workspace.package]\nversion="{version}"\n[profile.release]\nopt-level=3\n[profile.release.package.agentlink-cli]\ncodegen-units={units}\n',encoding="utf-8")
                return key.release_profile_fingerprint(manifest)
            self.assertEqual(fingerprint("0.2.3",4),fingerprint("0.2.4",4))
            self.assertNotEqual(fingerprint("0.2.3",1),fingerprint("0.2.3",4))
        workflow=(ROOT/".github/workflows/release.yml").read_text(encoding="utf-8")
        self.assertEqual(workflow.count("dependency-cache.py --profile Cargo.toml"),3)
        self.assertEqual(workflow.count("${{ steps.cache_key.outputs.compatible_prefix }}"),3)
        for script in ("windows.ps1", "macos-candidate.sh"):
            contents=(ROOT/"scripts/release"/script).read_text(encoding="utf-8")
            self.assertIn("AgentLink build timing: sidecar freshness + staging",contents)
            self.assertIn("AgentLink build timing: Tauri frontend + native compile + bundle",contents)



if __name__ == "__main__":
    unittest.main()
