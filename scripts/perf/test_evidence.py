"""Isolated performance evidence regression checks; no production app or network."""
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import common

sys.path.insert(0, str(Path(__file__).resolve().parent / "compare"))
import compare
sys.path.insert(0, str(Path(__file__).resolve().parent / "scenarios"))
import run as scenarios


class BuildIdentityTests(unittest.TestCase):
    def test_receipt_binds_clean_source_and_exact_binaries(self):
        with tempfile.TemporaryDirectory() as temp:
            repo = Path(temp) / "repo"
            repo.mkdir()
            subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
            (repo / "frontend").mkdir()
            for name, value in (("Cargo.lock", "lock"), ("Cargo.toml", "[profile.release]"), ("frontend/pnpm-lock.yaml", "lock")):
                (repo / name).write_text(value)
            subprocess.run(["git", "add", "."], cwd=repo, check=True)
            subprocess.run(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "commit", "-qm", "fixture"], cwd=repo, check=True)
            app = Path(temp) / "AgentLink.app"
            binaries = app / "Contents" / "MacOS"
            binaries.mkdir(parents=True)
            for name in ("agentlink-desktop", "agentlink", "agentlink-mcp"):
                (binaries / name).write_bytes(name.encode())
            self.assertEqual(common.verify_build_receipt(repo, app)["status"], "unverified")
            before = common.git_info(repo)
            receipt = common.write_build_receipt(repo, app, before, {"fixture": True})
            self.assertTrue(receipt["exact_clean_source"])
            self.assertEqual(common.verify_build_receipt(repo, app)["status"], "verified")
            (binaries / "agentlink-mcp").write_bytes(b"changed")
            self.assertEqual(common.verify_build_receipt(repo, app)["status"], "unverified")
            (binaries / "agentlink-mcp").write_bytes(b"agentlink-mcp")
            (repo / "Cargo.lock").write_text("changed lock")
            self.assertEqual(common.verify_build_receipt(repo, app)["status"], "unverified")
            self.assertFalse(common.write_build_receipt(repo, app, before, {})["exact_clean_source"])

    def test_linked_wiui_generated_bytes_are_measured_even_when_git_is_clean(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp); repo = root / "client"; package = root / "ui"
            link = repo / "frontend/node_modules/@weimin96/wiui"
            link.parent.mkdir(parents=True)
            (package / "dist").mkdir(parents=True)
            (package / "styles").mkdir()
            (package / "package.json").write_text("{}")
            (package / "styles.css").write_text("/*fixture*/")
            (package / "dist/index.js").write_text("export const v = 1")
            link.symlink_to(package, target_is_directory=True)
            before = common.wiui_build_input(repo)
            self.assertTrue(before["files_complete"])
            (package / "dist/index.js").write_text("export const v = 2")
            self.assertNotEqual(before["package_files_sha256"], common.wiui_build_input(repo)["package_files_sha256"])

    def test_frontend_evidence_uses_the_actual_entry_bytes(self):
        with tempfile.TemporaryDirectory() as temp:
            repo = Path(temp)
            dist = repo / "frontend" / "dist"
            (dist / "assets").mkdir(parents=True)
            (dist / "index.html").write_text('<script src="/theme-init.js"></script><script src="/assets/main.js" crossorigin type="module"></script>')
            (dist / "theme-init.js").write_bytes(b"bootstrap")
            (dist / "assets" / "main.js").write_bytes(b"x" * 2500)
            result = common.frontend_dist_evidence(repo)
            self.assertEqual(result["entry_js_vite_kb"], 2.5)
            self.assertEqual(result["entry_js_sha256"], common.sha256_file(dist / "assets" / "main.js"))

    def test_cleanup_signals_only_the_spawned_process_group(self):
        args = [sys.executable, "-c", "import time; time.sleep(60)"]
        a = subprocess.Popen(args, start_new_session=True)
        b = subprocess.Popen(args, start_new_session=True)
        try:
            scenarios.stop_owned_process(a)
            self.assertIsNotNone(a.poll())
            self.assertIsNone(b.poll())
        finally:
            scenarios.stop_owned_process(a)
            scenarios.stop_owned_process(b)


class WindowsBuildReceiptTests(unittest.TestCase):
    def fixture(self, root):
        repo = root / "repo"
        repo.mkdir()
        subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
        (repo / "frontend" / "assets").mkdir(parents=True)
        for name, value in (("Cargo.lock", "lock"), ("Cargo.toml", "[profile.release]"),
                            ("frontend/pnpm-lock.yaml", "lock")):
            (repo / name).write_text(value)
        (repo / "frontend" / "index.html").write_text('<script src="/assets/main.js" type="module"></script>')
        (repo / "frontend" / "assets" / "main.js").write_bytes(b"dist-v1")
        (repo / ".gitignore").write_text("frontend/dist/\n")
        subprocess.run(["git", "add", "."], cwd=repo, check=True)
        subprocess.run(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                        "commit", "-qm", "fixture"], cwd=repo, check=True)
        dist = repo / "frontend" / "dist"
        (dist / "assets").mkdir(parents=True)
        (dist / "index.html").write_text('<script src="/assets/index-abc.js" type="module"></script>')
        (dist / "assets" / "index-abc.js").write_bytes(b"built-frontend")
        candidate = root / "candidate"
        candidate.mkdir()
        for name in common.WINDOWS_BINARIES:
            (candidate / name).write_bytes(name.encode())
        return repo, candidate

    @staticmethod
    def profile():
        return {"rustc": "rustc fixture", "cargo": "cargo fixture", "rust_target": "x86_64-pc-windows-msvc",
                "node": "v22", "pnpm": "10", "cargo_profile_release": {}, "msvc": {}}

    def test_windows_receipt_binds_source_three_executables_and_frontend(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            repo, candidate = self.fixture(root)
            self.assertEqual(common.verify_windows_build_receipt(repo, candidate)["status"], "unverified")
            before = common.git_info(repo)
            receipt = common.write_windows_build_receipt(repo, candidate, before, self.profile())
            self.assertTrue(receipt["exact_clean_source"])
            result = common.verify_windows_build_receipt(repo, candidate)
            self.assertEqual(result["status"], "verified")
            self.assertEqual(set(result["binary_sha256"]), set(common.WINDOWS_BINARIES))
            # Tampered binary bytes are rejected and restored bytes verify again.
            (candidate / "agentlink-mcp.exe").write_bytes(b"changed")
            self.assertEqual(common.verify_windows_build_receipt(repo, candidate)["status"], "unverified")
            (candidate / "agentlink-mcp.exe").write_bytes(b"agentlink-mcp.exe")
            self.assertEqual(common.verify_windows_build_receipt(repo, candidate)["status"], "verified")
            # A regenerated frontend dist no longer matches the recorded build input.
            (repo / "frontend" / "dist" / "assets" / "index-abc.js").write_bytes(b"different-frontend")
            frontend_result = common.verify_windows_build_receipt(repo, candidate)
            self.assertEqual(frontend_result["status"], "unverified")
            self.assertFalse(frontend_result["checks"]["frontend_exact"])
            self.assertTrue(frontend_result["checks"]["source_stable"])
            (repo / "frontend" / "dist" / "assets" / "index-abc.js").write_bytes(b"built-frontend")
            # Tracked source changes after the build invalidate the receipt.
            (repo / "Cargo.lock").write_text("changed lock")
            self.assertEqual(common.verify_windows_build_receipt(repo, candidate)["status"], "unverified")
            self.assertFalse(common.write_windows_build_receipt(repo, candidate, before, self.profile())["exact_clean_source"])

    def test_windows_receipt_cli_and_mismatched_directory(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            repo, candidate = self.fixture(root)
            before = common.git_info(repo)
            common.write_windows_build_receipt(repo, candidate, before, self.profile())
            script = Path(__file__).resolve().parent / "windows" / "verify-receipt.py"
            proc = subprocess.run([sys.executable, str(script), "--repo", str(repo), "--directory", str(candidate)],
                                  capture_output=True, text=True, check=True)
            verified = json.loads(proc.stdout)
            self.assertEqual(verified["status"], "verified")
            self.assertEqual(verified["receipt_sha256"], common.sha256_file(candidate / "build-receipt.json"))
            copied = root / "copied"
            copied.mkdir()
            for name in (*common.WINDOWS_BINARIES, "build-receipt.json"):
                (copied / name).write_bytes((candidate / name).read_bytes())
            mismatched = common.verify_windows_build_receipt(repo, copied)
            self.assertEqual(mismatched["status"], "unverified")
            self.assertFalse(mismatched["checks"]["executed_directory"])
            with self.assertRaises(ValueError):
                common.write_windows_build_receipt(repo, candidate, before, self.profile(), candidate_kind="official-signed")


class StrictEvidenceTests(unittest.TestCase):
    def setUp(self):
        self.manifest = compare.load_manifest()

    def payload(self, rows, verified=True):
        return {"metadata": {"platform": "Windows", "build_identity": {
            "status": "verified" if verified else "unverified",
            "binary_sha256": {name: "a" * 64 for name in ("agentlink-desktop.exe", "agentlink.exe", "agentlink-mcp.exe")},
            "verified_before_run": verified,
            "verified_after_run": verified,
            "receipt_sha256": "b" * 64,
        }}, "results": rows}

    def test_windows_build_identity_requires_before_after_receipt(self):
        row = {"scenario": "P03", "status": "measured", "core_cpu_average": .01, "cpu_average": .02,
               "window_hidden_fraction": .95, "sampled_intervals": 10, "native_visibility_samples": 10,
               "observations": {"state_ipc_per_min": 0, "hide_request_posted": True}}
        payload = self.payload([row])
        self.assertEqual(compare.strict_evidence(payload, self.manifest, ["P03"])["status"], "PASS")
        for field, value in (("verified_before_run", False), ("verified_after_run", False),
                             ("receipt_sha256", None), ("receipt_sha256", "b" * 63)):
            broken = json.loads(json.dumps(payload))
            broken["metadata"]["build_identity"][field] = value
            strict = compare.strict_evidence(broken, self.manifest, ["P03"])
            self.assertEqual(strict["status"], "INCONCLUSIVE", field)
            self.assertEqual(strict["scopes"][0]["status"], "INCONCLUSIVE")

    def test_missing_partial_and_false_visibility_cannot_pass(self):
        self.assertEqual(compare.strict_evidence(self.payload([]), self.manifest, ["P03"])["scopes"][-1]["status"], "NOT_EXECUTED")
        row = {"scenario": "P03", "status": "measured", "core_cpu_average": .01, "cpu_average": .02,
               "window_hidden_fraction": .2, "sampled_intervals": 10, "native_visibility_samples": 10, "observations": {"state_ipc_per_min": 0, "hide_request_posted": True}}
        self.assertEqual(compare.strict_evidence(self.payload([row]), self.manifest, ["P03"])["status"], "INCONCLUSIVE")
        row["window_hidden_fraction"] = .95
        row["status"] = "partial"
        self.assertEqual(compare.strict_evidence(self.payload([row]), self.manifest, ["P03"])["status"], "INCONCLUSIVE")
        row["status"] = "measured"
        self.assertEqual(compare.strict_evidence(self.payload([row]), self.manifest, ["P03"])["status"], "PASS")
        self.assertEqual(compare.strict_evidence(self.payload([row], verified=False), self.manifest, ["P03"])["status"], "INCONCLUSIVE")
        row["cpu_average"] = 5
        self.assertEqual(compare.strict_evidence(self.payload([row]), self.manifest, ["P03"])["status"], "FAIL")

    def test_p05_requires_all_three_counter_rates(self):
        row = {"scenario": "P05", "status": "measured", "daemon_absent_probes_per_min": 1,
               "unexpected_managed_processes": 0, "observations": {"foreground_shared_tauri_ipc_per_min": 0, "daemon_absence_verified": True, "app_ready": True, "foreground": {"window_visible_fraction": .95}, "background": {"window_hidden_fraction": .95}}}
        self.assertEqual(compare.strict_evidence(self.payload([row]), self.manifest, ["P05"])["status"], "INCONCLUSIVE")
        row["observations"]["background_discovery_probes_per_min"] = 1
        self.assertEqual(compare.strict_evidence(self.payload([row]), self.manifest, ["P05"])["status"], "PASS")
        row["observations"]["background_discovery_probes_per_min"] = 9
        self.assertEqual(compare.strict_evidence(self.payload([row]), self.manifest, ["P05"])["status"], "FAIL")

    def test_windows_foreground_visibility_must_be_proven(self):
        row = {"scenario": "P02", "status": "measured", "core_cpu_average": .1,
               "unexpected_managed_processes": 0, "observations": {"app_ready": True}}
        self.assertEqual(compare.strict_evidence(self.payload([row]), self.manifest, ["P02"])["status"], "INCONCLUSIVE")
        row["window_visible_fraction"] = .55
        self.assertEqual(compare.strict_evidence(self.payload([row]), self.manifest, ["P02"])["status"], "INCONCLUSIVE")
        row["window_visible_fraction"] = .95
        self.assertEqual(compare.strict_evidence(self.payload([row]), self.manifest, ["P02"])["status"], "PASS")

    def test_windows_cold_start_requires_all_three_runs_and_worst_gate(self):
        row = {"scenario": "P01", "status": "measured",
               "observations": {"cold_start_ms_mean": 2000, "cold_start_ms_values": [2000, 2500]}}
        self.assertEqual(compare.strict_evidence(self.payload([row]), self.manifest, ["P01"])["status"], "INCONCLUSIVE")
        row["observations"]["cold_start_ms_values"].append(2000)
        self.assertEqual(compare.strict_evidence(self.payload([row]), self.manifest, ["P01"])["status"], "PASS")
        row["observations"]["cold_start_ms_values"][2] = 131000
        self.assertEqual(compare.strict_evidence(self.payload([row]), self.manifest, ["P01"])["status"], "FAIL")

    def test_windows_utf8_bom_and_unimplemented_scenario(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "results.json"
            data = self.payload([{"scenario":"P09","status":"measured"}])
            path.write_text(json.dumps(data), encoding="utf-8-sig")
            self.assertEqual(compare.load_payload(path), data)
            self.assertEqual(compare.strict_evidence(data, self.manifest, ["P09"])["status"], "INCONCLUSIVE")


if __name__ == "__main__":
    unittest.main()
