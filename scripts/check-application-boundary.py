"""Check the actual resolved production graph, not source paths or comments.

Run after normal dependency setup. No downloads, compiled artifacts or CI dispatch.
"""
import subprocess
import sys

def graph(depth=None):
    command = ["cargo", "tree", "--locked", "--offline", "-p", "devbridge-application",
               "--no-default-features", "-e", "normal", "--prefix", "none", "--format", "{p}"]
    if depth is not None:
        command += ["--depth", str(depth)]
    return {line.split()[0] for line in subprocess.check_output(command, text=True).splitlines() if line.strip()}

def main():
    root = {"devbridge-application", "devbridge-domain"}
    extras = graph(1) ^ root
    concrete = {"reqwest", "webrtc", "rusqlite", "libsqlite3-sys", "tokio", "dom_query",
                "tempfile", "tauri", "if-addrs", "portable-pty", "keyring"}
    nodes = graph()
    forbidden = (nodes & concrete) | {pkg for pkg in nodes if pkg.startswith("devbridge-") and pkg not in root}
    if extras or forbidden:
        sys.exit(f"application core dependency violation: direct={sorted(extras)}, transitive={sorted(forbidden)}")
    default = subprocess.check_output(["cargo","tree","--locked","--offline","-p",
        "devbridge-application","-e","normal,features","--prefix","none","--format","{p}"],text=True)
    if 'devbridge-transport feature "rtc-local-fixtures"' in default:
        sys.exit("loopback RTC test fixture in native product graph")
    # The native composition is included at crate root to preserve the public API.
    # Cargo's formatter alone does not traverse include! files.
    subprocess.run(["rustfmt", "--edition", "2021", "--check", "crates/application/src/native.rs"],check=True)
    print("Application core: domain only; no runtime, network or storage adapters.")

if __name__ == "__main__":
    main()
