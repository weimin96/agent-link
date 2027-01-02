"""Functional npm fixtures: exact bytes, platform selection, no publish/install side effects."""
import hashlib, importlib.util, io, json, os, pathlib, subprocess, sys, tarfile, tempfile, unittest
from unittest import mock
ROOT=pathlib.Path(__file__).resolve().parent
sys.path.insert(0,str(ROOT))
spec=importlib.util.spec_from_file_location("dist",ROOT/"npm-distribution.py")
dist=importlib.util.module_from_spec(spec);spec.loader.exec_module(dist)
VERSION="0.2.3"

def fixture(root):
    assets=root/"assets";assets.mkdir()
    for name in dist.gm.expected_names(VERSION)-{"SHA256SUMS"}:
        file=assets/name
        if name.endswith("linux-x64.tar.gz") or name.endswith("linux-arm64.tar.gz"):
            stem=name[:-7]
            with tarfile.open(file,"w:gz") as tf:
                for item,data in {"LICENSE":b"test license","agentlink":b"#!/bin/sh\necho cli-fixture\n","agentlink-mcp":b"#!/bin/sh\necho mcp-fixture\n","skills/agentlink/SKILL.md":b"fixture skill"}.items():
                    ti=tarfile.TarInfo(stem+"/"+item);ti.size=len(data);ti.mode=0o755 if item.startswith("agentlink") else 0o644
                    tf.addfile(ti,io.BytesIO(data))
        else:file.write_bytes(("synthetic "+name).encode())
    (assets/"SHA256SUMS").write_text("".join(dist.digest(p)+"  "+p.name+"\n" for p in sorted(assets.iterdir())))
    license=root/"LICENSE";license.write_text("fixture license")
    notices=root/"THIRD-PARTY-NOTICES";notices.write_text("fixture notices")
    return assets,license,notices

class Distribution(unittest.TestCase):
    def test_same_release_bytes_and_functional_package(self):
        with tempfile.TemporaryDirectory() as d:
            root=pathlib.Path(d);assets,license,notices=fixture(root);out=root/"npm"
            rows=dist.stage(assets,out,VERSION,license,notices)
            self.assertEqual(len(rows),6)
            self.assertEqual(rows,dist.verify_packages(out,VERSION))
            for row in rows[:-1]:
                with tarfile.open(out/row["file"],"r:gz") as tf:
                    meta=json.load(tf.extractfile("package/artifact.json"))
                    self.assertEqual(tf.extractfile("package/payload/"+meta["filename"]).read(),(assets/meta["filename"]).read_bytes())
                    pkg=json.load(tf.extractfile("package/package.json"))
                    self.assertEqual(pkg["contentPolicy"],{"class":"dual-use"})
                    self.assertIn("permission",tf.extractfile("package/DISCLOSURE").read().decode())
                    self.assertNotIn("scripts",pkg)
            with tarfile.open(out/rows[-1]["file"],"r:gz") as tf:
                pkg=json.load(tf.extractfile("package/package.json"))
                self.assertEqual(set(pkg["bin"]),{"agentlink","agentlink-mcp","agentlink-install"})
                self.assertEqual(len(pkg["optionalDependencies"]),4)
            # Actual npm CLI installation of the native package into a private temp dir.
            platform={"darwin":"macos-arm64","linux":"linux-"+("arm64" if os.uname().machine in ("aarch64","arm64") else "x64")}.get(sys.platform)
            if platform and (sys.platform!="darwin" or os.uname().machine=="arm64"):
                file=out/("agentlink-"+platform+"-"+VERSION+".tgz");prefix=root/"install";prefix.mkdir()
                e={**os.environ,"npm_config_cache":str(root/"cache"),"npm_config_update_notifier":"false","npm_config_audit":"false","npm_config_fund":"false"}
                subprocess.run(["npm","install","--offline","--ignore-scripts","--no-audit","--no-fund","--prefix",str(prefix),str(file),str(out/rows[-1]["file"])],env=e,check=True,capture_output=True,timeout=30)
                module=prefix/"node_modules/@weimin96"/("agentlink-"+platform)/"launcher.cjs"
                result=subprocess.check_output(["node","-e","console.log(require(process.argv[1]).payloadPath())",str(module)],text=True).strip()
                self.assertTrue(pathlib.Path(result).is_file())
                meta=prefix/"node_modules/@weimin96/agentlink/bin/agentlink.cjs"
                self.assertEqual(subprocess.check_output(["node",str(meta),"--verify"],text=True).strip(),"SHA-256 verified")
                if sys.platform=="linux":
                    env={**e,"HOME":str(root/"home")};(root/"home").mkdir()
                    self.assertEqual(subprocess.check_output(["node",str(module)],text=True,env=env).strip(),"cli-fixture")
                    self.assertEqual(subprocess.check_output(["node","-e","require(process.argv[1]).run('mcp',[])",str(module)],text=True,env=env).strip(),"mcp-fixture")
    def test_reject_asset_change_and_staged_package_mutation(self):
        with tempfile.TemporaryDirectory() as d:
            root=pathlib.Path(d);assets,license,notices=fixture(root)
            out=root/"npm";rows=dist.stage(assets,out,VERSION,license,notices)
            with (out/rows[0]["file"]).open("ab") as f:f.write(b"tampered")
            with self.assertRaises(ValueError):dist.verify_packages(out,VERSION)
            target=assets/dist.gm.headless_name(VERSION,"linux-x86_64")
            with target.open("ab") as f:f.write(b"tampered")
            with self.assertRaises(ValueError):dist.stage(assets,root/"bad",VERSION,license,notices)
    def test_oidc_submission_is_stage_only_and_ordered(self):
        with tempfile.TemporaryDirectory() as d:
            root=pathlib.Path(d);assets,license,notices=fixture(root);out=root/"npm"
            rows=dist.stage(assets,out,VERSION,license,notices)
            with mock.patch.dict(os.environ, {}, clear=True), mock.patch.object(dist.gm.subprocess,"run") as call:
                with self.assertRaises(ValueError):dist.gm.stage_packages(out,VERSION,rows)
                call.assert_not_called()
            env={"GITHUB_ACTIONS":"true","GITHUB_REPOSITORY":"weimin96/agent-link","GITHUB_WORKFLOW":"Stage verified AgentLink npm packages","ACTIONS_ID_TOKEN_REQUEST_URL":"fixture","ACTIONS_ID_TOKEN_REQUEST_TOKEN":"fixture"}
            with mock.patch.dict(os.environ,env,clear=True), mock.patch.object(dist.gm,"public_version",return_value=None), mock.patch.object(dist.gm.subprocess,"run") as call:
                dist.gm.stage_packages(out,VERSION,rows)
                self.assertEqual(call.call_count,6)
                self.assertEqual([c.args[0][3] for c in call.call_args_list],[str(out/r["file"]) for r in rows])
                self.assertTrue(all(c.args[0][:3]==["npm","stage","publish"] for c in call.call_args_list))
            with mock.patch.dict(os.environ,env,clear=True), mock.patch.object(dist.gm,"public_version",return_value={"name":rows[0]["package"],"version":VERSION,"dist":{"shasum":"bad"}}), mock.patch.object(dist.gm.subprocess,"run") as call:
                with self.assertRaises(ValueError):dist.gm.stage_packages(out,VERSION,rows)
                call.assert_not_called()
if __name__=="__main__":unittest.main()
