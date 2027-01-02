#!/usr/bin/env python3
"""Prepare functional npm packages from the exact verified public release files."""
import argparse, gzip, hashlib, io, json, re, tarfile, tempfile
from pathlib import Path
from artifact_names import versioned_names
import importlib.util
_spec=importlib.util.spec_from_file_location("github_manifest",Path(__file__).with_name("npm-release-assets.py"))
gm=importlib.util.module_from_spec(_spec);_spec.loader.exec_module(gm)

SCOPE="@weimin96"
ROOT=Path(__file__).resolve().parent
DISCLOSURE="""AgentLink is a consent-based remote collaboration application for developers and AI tools. It supports explicitly authorized remote command execution, file transfers, designated network service forwarding, browser/window assistance, CLI and MCP. These capabilities are security-relevant and must be used only on devices and resources where the target owner has granted permission. This package distributes the same public native release as GitHub Releases. No installation lifecycle hook starts remote access. Source: https://github.com/weimin96/agent-link
"""
PLATFORMS={
    "macos-arm64":("darwin","arm64","mac-installer","darwin-aarch64",0),
    "macos-arm64-app":("darwin","arm64","mac-app","darwin-aarch64",1),
    "windows-x64":("win32","x64","windows","windows-x86_64",0),
    "linux-x64":("linux","x64","linux","linux-x86_64",0),
    "linux-arm64":("linux","arm64","linux","linux-aarch64",0),
}

def require(ok,msg):
    if not ok: raise ValueError(msg)

def digest(file):
    return gm.digest(file)

def verify_inventory(assets,version):
    require(assets.is_dir() and not assets.is_symlink(),"regular release directory required")
    require({p.name for p in assets.iterdir()}==gm.expected_names(version),"incomplete or extra release assets")
    sums={}
    for line in (assets/"SHA256SUMS").read_text(encoding="ascii").splitlines():
        match=re.fullmatch(r"([a-f0-9]{64})  ([A-Za-z0-9._-]+)",line)
        require(match and match[2] not in sums,"invalid release checksums")
        sums[match[2]]=match[1]
    require(set(sums)==gm.expected_names(version)-{"SHA256SUMS"},"checksum inventory mismatch")
    for name,sha in sums.items(): require(digest(assets/name)==sha,"release asset differs: "+name)
    return sums

def linux_files(file,version,slug):
    stem="AgentLink-"+version+"-"+slug
    wanted={stem+"/"+p for p in ("LICENSE","agentlink","agentlink-mcp","skills/agentlink/SKILL.md")}
    rows={}
    with tarfile.open(file,"r:gz") as tf:
        for member in tf:
            require(member.isfile() and member.name in wanted and member.name not in rows and member.size<=gm.LIMIT,
                    "unexpected native Linux archive entry")
            with tf.extractfile(member) as src: rows[member.name]=hashlib.file_digest(src,"sha256").hexdigest()
    require(set(rows)==wanted,"incomplete native Linux archive")
    return stem,{name[len(stem)+1:]:sha for name,sha in rows.items()}

def base_package(name,version,desc):
    return {"name":name,"version":version,"description":desc,"license":"MIT",
            "repository":{"type":"git","url":"git+https://github.com/weimin96/agent-link.git"},
            "homepage":"https://dev.wiblog.cn","engines":{"node":">=20"},
            "contentPolicy":{"class":"dual-use"},"main":"launcher.cjs","publishConfig":{"access":"public"},
            "files":["launcher.cjs","artifact.json","payload","DISCLOSURE","LICENSE","THIRD-PARTY-NOTICES","bin"]}

def pack(out,name,entries):
    with out.open("xb") as raw, gzip.GzipFile(fileobj=raw,mode="wb",compresslevel=1,mtime=0,filename="") as zipped, tarfile.open(fileobj=zipped,mode="w",format=tarfile.USTAR_FORMAT) as tf:
        for member,data,mode in entries:
            info=tarfile.TarInfo("package/"+member);info.mode=mode;info.mtime=0
            if isinstance(data,Path):
                require(data.is_file() and not data.is_symlink(),"unsafe package input")
                info.size=data.stat().st_size
                with data.open("rb") as f: tf.addfile(info,f)
            else:
                info.size=len(data);tf.addfile(info,io.BytesIO(data))
    return {"package":name,"file":out.name,"sha256":digest(out),"bytes":out.stat().st_size}

def json_bytes(value): return (json.dumps(value,ensure_ascii=False,indent=2)+"\n").encode()

def stage(assets,output,version,license,notices):
    sums=verify_inventory(assets,version);output.mkdir(parents=True,exist_ok=False)
    launcher=ROOT/"npm-launcher.cjs";common=[("launcher.cjs",launcher,0o755),("LICENSE",license,0o644),("THIRD-PARTY-NOTICES",notices,0o644),("DISCLOSURE",DISCLOSURE.encode(),0o644)]
    records=[]
    for slug,(os_name,cpu,kind,platform,index) in PLATFORMS.items():
        filename=(versioned_names(version,platform)[index] if platform in gm.DESKTOP else gm.headless_name(version,platform))
        payload=assets/filename
        require(0<payload.stat().st_size<=gm.LIMIT,"oversize native payload")
        name=SCOPE+"/agentlink-"+slug
        manifest={"version":version,"os":os_name,"cpu":cpu,"kind":kind,"filename":filename,"bytes":payload.stat().st_size,"sha256":sums[filename]}
        if kind=="linux":manifest["stem"],manifest["files"]=linux_files(payload,version,slug)
        package=base_package(name,version,"AgentLink "+slug+" native distribution; explicit user-controlled installation")
        package.update({"os":[os_name],"cpu":[cpu],"bin":{"agentlink-"+slug:"launcher.cjs"}})
        readme=("# "+name+"\n\nExact AgentLink "+version+" release. Run --verify or --path to inspect the artifact; use @weimin96/agentlink for platform-selected installation.\n").encode()
        entries=common+[("package.json",json_bytes(package),0o644),("artifact.json",json_bytes(manifest),0o644),("README.md",readme,0o644),("payload/"+filename,payload,0o644)]
        records.append(pack(output/("agentlink-"+slug+"-"+version+".tgz"),name,entries))
    # The root's only dependencies are exact same-version platform packages.
    package=base_package(SCOPE+"/agentlink",version,"AgentLink authorized remote collaboration CLI and native installer")
    package["optionalDependencies"]={SCOPE+"/agentlink-"+slug:version for slug in PLATFORMS if slug!="macos-arm64-app"}
    package["bin"]={command:"bin/"+command+".cjs" for command in ("agentlink","agentlink-mcp","agentlink-install")}
    entries=common+[("package.json",json_bytes(package),0o644),("artifact.json",json_bytes({"kind":"launcher","version":version}),0o644),
                    ("README.md",b"# AgentLink\n\nLinux: agentlink and agentlink-mcp. macOS/Windows: agentlink-install opens the native installer. No postinstall scripts.\n",0o644)]
    for command in package["bin"]:
        entry=("#!/usr/bin/env node\ntry{require('../launcher.cjs').main(process.argv.slice(2),"+json.dumps(command)+");}catch(e){console.error('AgentLink: '+e.message);process.exitCode=1;}\n").encode()
        entries.append(("bin/"+command+".cjs",entry,0o755))
    records.append(pack(output/("agentlink-"+version+".tgz"),package["name"],entries))
    (output/"npm-inventory.json").write_bytes(json_bytes({"version":version,"packages":records}))
    return records

def from_release(version,head,output,license,notices):
    """Backfill an already published GitHub release without new native builds."""
    gm.expected_names(version) # validate stable numeric version before accessing GitHub
    require(re.fullmatch(r"[a-f0-9]{40}",head or ""),"exact reviewed public release SHA required")
    gh=gm
    tag="v"+version
    rel=gh.api("releases/tags/"+tag,timeout=30)
    gh.release_identity(rel,tag,head);gh.verify_tag(tag,head)
    require(not rel["draft"] and not rel["prerelease"],"only an official published release may be mirrored")
    expected={}
    for asset in rel["assets"]:
        name=asset["name"];raw=asset.get("digest") or ""
        require(name in gm.expected_names(version) and name not in expected and asset["state"]=="uploaded"
                and 0<asset["size"]<=gm.LIMIT and re.fullmatch(r"sha256:[a-f0-9]{64}",raw)
                and asset["browser_download_url"]==gm.asset_url(version,name),"invalid GitHub native inventory")
        expected[name]=(asset["size"],raw[7:])
    require(set(expected)==gm.expected_names(version),"missing public release assets")
    with tempfile.TemporaryDirectory(prefix="agentlink-npm-backfill-") as tmp:
        assets=Path(tmp)/"assets";assets.mkdir()
        gh.gh("release","download",tag,"--repo",gh.REPO,"--dir",str(assets),"--pattern","*",timeout=1200)
        require({p.name for p in assets.iterdir()}==set(expected),"unexpected downloaded assets")
        for name,(size,sha) in expected.items():
            require((assets/name).stat().st_size==size and digest(assets/name)==sha,"public release asset differs")
        return stage(assets,output,version,license,notices)

def verify_packages(root,version):
    gm.expected_names(version)
    require(root.is_dir() and not root.is_symlink(),"regular npm package directory required")
    inventory=json.loads((root/"npm-inventory.json").read_text())
    require(inventory["version"]==version,"wrong staged npm version")
    names=[SCOPE+"/agentlink-"+slug for slug in PLATFORMS]+[SCOPE+"/agentlink"]
    rows=inventory["packages"];require([r["package"] for r in rows]==names,"wrong npm package inventory or order")
    expected={"npm-inventory.json"}
    for row,name in zip(rows,names):
        filename=name.split("/")[1]+"-"+version+".tgz"
        require(row["file"]==filename,"wrong package filename")
        file=root/filename;expected.add(filename)
        require(file.stat().st_size==row["bytes"] and digest(file)==row["sha256"],"staged npm package differs")
        with tarfile.open(file,"r:gz") as tf:
            entries=tf.getmembers()
            require(all(e.isfile() and e.name.startswith("package/") and ".." not in Path(e.name).parts for e in entries)
                    and len({e.name for e in entries})==len(entries),"unexpected npm package entries")
            members={e.name for e in entries}
            pkg=json.load(tf.extractfile("package/package.json"))
            meta=json.load(tf.extractfile("package/artifact.json"))
            common={"package/launcher.cjs","package/LICENSE","package/THIRD-PARTY-NOTICES","package/DISCLOSURE","package/package.json","package/artifact.json","package/README.md"}
            if name==SCOPE+"/agentlink":
                expected_bins={"agentlink","agentlink-mcp","agentlink-install"}
                require(meta=={"kind":"launcher","version":version} and set(pkg["bin"])==expected_bins
                        and pkg["optionalDependencies"]=={SCOPE+"/agentlink-"+slug:version for slug in PLATFORMS if slug!="macos-arm64-app"}
                        and members==common|{"package/bin/"+b+".cjs" for b in expected_bins},"invalid npm launcher")
            else:
                slug=name.split("/")[1].removeprefix("agentlink-")
                os_name,cpu,kind,platform,index=PLATFORMS[slug]
                wanted=versioned_names(version,platform)[index] if platform in gm.DESKTOP else gm.headless_name(version,platform)
                member="package/payload/"+wanted
                require(meta["filename"]==wanted and meta["version"]==version and meta["kind"]==kind
                        and meta["os"]==os_name and meta["cpu"]==cpu and pkg["os"]==[os_name] and pkg["cpu"]==[cpu]
                        and members==common|{member} and 0<meta["bytes"]<=gm.LIMIT
                        and tf.getmember(member).size==meta["bytes"],"wrong platform payload")
                with tf.extractfile(member) as src:
                    require(hashlib.file_digest(src,"sha256").hexdigest()==meta["sha256"],"npm payload checksum mismatch")
            require(pkg["name"]==name and pkg["version"]==version and pkg["contentPolicy"]=={"class":"dual-use"}
                    and "scripts" not in pkg and "package/DISCLOSURE" in {e.name for e in entries},"invalid npm package metadata")
    require({p.name for p in root.iterdir()}==expected,"unexpected npm artifact directory")
    return rows

if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--assets",type=Path);p.add_argument("--output",type=Path);p.add_argument("--version",required=True)
    p.add_argument("--license",type=Path);p.add_argument("--notices",type=Path)
    p.add_argument("--verify-packages",type=Path);p.add_argument("--oidc-stage",type=Path)
    p.add_argument("--from-release",action="store_true");p.add_argument("--head")
    a=p.parse_args()
    if a.oidc_stage:
        gm.stage_packages(a.oidc_stage,a.version,verify_packages(a.oidc_stage,a.version))
    elif a.verify_packages:
        rows=verify_packages(a.verify_packages,a.version)
        print("VERIFIED_NPM_PACKAGES",len(rows))
    elif a.from_release:
        require(all((a.output,a.license,a.notices,a.head)),"missing reviewed release or notices")
        print(json.dumps(from_release(a.version,a.head,a.output,a.license,a.notices),indent=2))
    else:
        require(all((a.assets,a.output,a.license,a.notices)),"missing verified native artifacts or notices")
        print(json.dumps(stage(a.assets,a.output,a.version,a.license,a.notices),indent=2))
