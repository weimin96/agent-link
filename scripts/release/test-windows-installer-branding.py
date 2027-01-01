#!/usr/bin/env python3
"""Cheap branding/installer contract checks; actual shortcut behavior runs in Windows CI."""
import importlib.util
import json
from pathlib import Path
import struct
import unittest

ROOT = Path(__file__).resolve().parents[2]
DESKTOP = ROOT / "apps/desktop"
try:
    from PIL import Image
except ImportError:
    Image = None


class WindowsBranding(unittest.TestCase):
    @unittest.skipIf(Image is None, "Pillow required for developer icon regeneration")
    def test_every_shell_size_retains_logo_rgb_and_has_transparent_corners(self):
        spec = importlib.util.spec_from_file_location("generate_icon", Path(__file__).with_name("generate-windows-icon.py"))
        generator = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(generator)
        with Image.open(DESKTOP / "icons/icon.png") as master, Image.open(DESKTOP / "icons/icon.ico") as actual:
            self.assertEqual(actual.ico.sizes(), {(n,n) for n in generator.SIZES})
            for n in generator.SIZES:
                with self.subTest(size=n):
                    frame = actual.ico.getimage((n,n))
                    self.assertEqual(frame.mode, "RGBA")
                    self.assertEqual(frame.convert("RGB").tobytes(),
                                     master.convert("RGB").resize((n,n), Image.Resampling.LANCZOS).tobytes())
                    alpha = frame.getchannel("A")
                    self.assertEqual([alpha.getpixel(p) for p in ((0,0),(n-1,0),(0,n-1),(n-1,n-1))], [0]*4)
                    self.assertEqual(alpha.getpixel((n//2,n//2)), 255)
                    self.assertGreater(sum(alpha.histogram()[1:255]), 0)
                    self.assertEqual(frame.tobytes(), generator.frame(master,n).tobytes())

    def test_ico_has_seven_writable_32_bit_png_frames(self):
        raw = (DESKTOP / "icons/icon.ico").read_bytes()
        reserved, kind, count = struct.unpack_from("<HHH", raw, 0)
        self.assertEqual((reserved, kind, count), (0, 1, 7))
        dims = []
        offset = 6 + 16 * count
        for i in range(count):
            w,h,_,_,planes,bits,length,start = struct.unpack_from("<BBBBHHII",raw,6+16*i)
            dims.append(w or 256)
            self.assertEqual(w,h)
            self.assertEqual((planes,bits,start),(1,32,offset))
            png=raw[start:start+length]
            self.assertEqual(png[:8],b"\x89PNG\r\n\x1a\n")
            self.assertEqual(png[24:26],bytes([8,6]))  # 8-bit RGBA
            offset+=length
        self.assertEqual(dims,[16,24,32,48,64,128,256])
        self.assertEqual(offset,len(raw))

    def test_product_identity_is_fixed_but_installer_and_links_use_agentlink(self):
        base=json.loads((DESKTOP/"tauri.conf.json").read_text(encoding="utf-8"))
        win=json.loads((DESKTOP/"tauri.windows.conf.json").read_text(encoding="utf-8"))
        self.assertEqual(base["identifier"],"dev.devbridge.desktop")
        self.assertEqual(win["productName"],"DevBridge")
        self.assertIn("icons/icon.ico",base["bundle"]["icon"])
        hook=(DESKTOP/"windows/skill-link-hooks.nsh").read_text(encoding="utf-8")
        self.assertIn('!define MUI_ICON "${TAURIDIR}\\icons\\icon.ico"',hook)
        self.assertIn('!define MUI_UNICON "${TAURIDIR}\\icons\\icon.ico"',hook)
        self.assertIn('!undef MUI_FINISHPAGE_SHOWREADME_FUNCTION',hook)
        self.assertIn('!define MUI_FINISHPAGE_SHOWREADME_FUNCTION AgentLinkCreateDesktopShortcut',hook)
        self.assertIn('StrCpy $AgentLinkSavedNoShortcut $NoShortcutMode',hook)
        self.assertIn('StrCpy $NoShortcutMode $AgentLinkSavedNoShortcut',hook)
        self.assertIn('StrCpy $AgentLinkSavedWixKey $WixUninstallKey',hook)
        self.assertIn('StrCpy $WixUninstallKey $AgentLinkSavedWixKey',hook)
        self.assertIn('WriteRegStr SHCTX "${UNINSTKEY}" "DisplayName" "AgentLink"',hook)

    def test_shortcut_creation_and_cleanup_are_noclobber_and_receipt_bound(self):
        helper=(DESKTOP/"windows/agentlink-shortcuts.nsh").read_text(encoding="utf-8")
        self.assertIn('${IShellLink::GetArguments}',helper)
        self.assertIn('${IShellLink::GetIconLocation}',helper)
        self.assertIn('${IShellLink::GetDescription}',helper)
        self.assertIn('${IShellLink::GetHotkey}',helper)
        self.assertIn('${IfNot} ${FileExists} "${newPath}"',helper)
        self.assertIn('Rename "${oldPath}" "${newPath}"',helper)
        self.assertIn('Rename "$PLUGINSDIR\\AgentLinkShortcut.lnk" "${newPath}"',helper)
        self.assertIn('GetFileTime "${expected}"',helper)
        self.assertIn('$AgentLinkShortcutTimeHigh == ${high}',helper)
        self.assertIn('$AgentLinkShortcutTimeLow == ${low}',helper)
        self.assertIn('${If} ${path} == "${expected}"',helper)
        self.assertIn('!insertmacro IsShortcutTarget "${expected}" "$INSTDIR\\${MAINBINARYNAME}.exe"',helper)
        self.assertNotIn("DeleteRegKey",helper)
        self.assertNotIn("RMDir",helper)
        guard=(DESKTOP/"windows/agentlink-legacy-uninstall-guard.nsh").read_text(encoding="utf-8")
        self.assertIn("!macroundef IsShortcutTarget",guard)
        self.assertIn("Call un.AgentLinkDefaultLegacyTarget",guard)
        self.assertIn("!error",guard)
        smoke=(ROOT/"scripts/release/windows.ps1").read_text(encoding="utf-8")
        self.assertIn("New-AgentLinkShortcutFixture $probe",smoke)
        self.assertIn("Assert-AgentLinkShortcutFixture $shortcutFixture",smoke)
        self.assertIn("Assert-AgentLinkShortcutUninstalled $shortcutFixture",smoke)
        self.assertEqual(smoke.count("Start-Process -FilePath $setup"),3)

    def test_retired_sidecar_cleanup_is_handle_and_install_receipt_bound(self):
        helper=(DESKTOP/"windows/canonical-sidecars.nsh").read_text(encoding="utf-8")
        hook=(DESKTOP/"windows/skill-link-hooks.nsh").read_text(encoding="utf-8")
        self.assertIn("Call AgentLinkRemoveRetiredSidecars",hook)
        self.assertIn('ReadRegStr $0 SHCTX "${MANUPRODUCTKEY}" ""',helper)
        self.assertIn('ReadRegStr $0 SHCTX "${UNINSTKEY}" "MainBinaryName"',helper)
        self.assertIn('StrCmp $0 "${MAINBINARYNAME}.exe" 0 done',helper)
        self.assertIn("GetFinalPathNameByHandleW",helper)
        self.assertIn("GetFileInformationByHandle",helper)
        self.assertIn("StrCmp $2 1 0 done",helper)
        self.assertIn("IntOp $1 $1 & 0x410",helper)
        self.assertIn("RtlCompareMemory",helper)
        self.assertIn("SetFileInformationByHandle",helper)
        self.assertNotIn("RMDir",helper)
        self.assertNotIn("Delete \"",helper)
        smoke=(ROOT/"scripts/release/windows.ps1").read_text(encoding="utf-8")
        self.assertIn("Silent in-place update failed",smoke)
        self.assertIn("New-Item -ItemType HardLink",smoke)
        self.assertIn("Unowned file/link was changed by update",smoke)


if __name__ == "__main__":
    unittest.main()
