import importlib.util
import pathlib
import struct
import tempfile
import unittest
import tarfile

p=pathlib.Path(__file__).with_name("linux-headless.py")
spec=importlib.util.spec_from_file_location("linux_headless",p)
m=importlib.util.module_from_spec(spec);spec.loader.exec_module(m)

def fake_elf(path,arch,interpreter=False):
    header=bytearray(64);header[:6]=b"\x7fELF\x02\x01"
    struct.pack_into("<H",header,18,m.ARCHES[arch][1])
    struct.pack_into("<Q",header,32,64)
    struct.pack_into("<HH",header,54,56,1)
    segment=bytearray(56);struct.pack_into("<I",segment,0,3 if interpreter else 1)
    path.write_bytes(header+segment)

class TestHeadless(unittest.TestCase):
    def test_exact_members_and_architecture(self):
        with tempfile.TemporaryDirectory() as d:
            root=pathlib.Path(d);out=root/"out";out.mkdir()
            for t in ("agentlink","agentlink-mcp"):fake_elf(root/t,"aarch64")
            pkg,names=m.archive(root,out,"0.2.2","aarch64")
            self.assertEqual(pkg.name,"AgentLink-0.2.2-linux-arm64.tar.gz")
            with tarfile.open(pkg) as f:
                self.assertEqual(f.getnames(),names)
                self.assertTrue(all(x.isfile() for x in f.getmembers()))
                self.assertIn("AgentLink-0.2.2-linux-arm64/skills/agentlink/SKILL.md",names)
            with self.assertRaises(ValueError):m.verify_elf(root/"agentlink","x86_64")
            fake_elf(root/"agentlink","aarch64",True)
            with self.assertRaises(ValueError):m.verify_elf(root/"agentlink","aarch64")
if __name__=="__main__":unittest.main()
