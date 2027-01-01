"""Rebuild the offline, Noto Sans SC-derived AgentLink UI face.

Requires the pinned upstream TTF and Python fonttools[woff]. No font download
or subsetting is required to build/run the desktop application.
"""
import argparse
import hashlib
import unicodedata
from pathlib import Path

from fontTools import subset
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont

SOURCE_SHA256 = "a3041811a78c361b1de50f953c805e0244951c21c5bd412f7232ef0d899af0da"
FRONTEND = Path(__file__).resolve().parents[1]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="Official NotoSansSC[wght].ttf")
    parser.add_argument(
        "--output", type=Path, default=FRONTEND / "public/fonts/agentlink-sans-sc.woff2"
    )
    args = parser.parse_args()
    if hashlib.sha256(args.source.read_bytes()).hexdigest() != SOURCE_SHA256:
        raise SystemExit("The source font differs from the pinned upstream revision.")

    font = TTFont(args.source, recalcTimestamp=False)
    chars = (
        set(range(0x20, 0x0250))
        | set(range(0x2000, 0x2070))
        | set(range(0x20A0, 0x20D0))
        | set(range(0x2100, 0x2200))
        | set(range(0x3000, 0x3040))
        | set(range(0xFF00, 0xFFEF))
        | {0xFFFD}
    )
    # Standard GB2312 repertoire covers common simplified Chinese names and text.
    for lead in range(0xA1, 0xF8):
        for trail in range(0xA1, 0xFF):
            try:
                chars.add(ord(bytes([lead, trail]).decode("gb2312")))
            except UnicodeDecodeError:
                pass

    # Also cover every current product-source Han character, including ones
    # outside GB2312. Tests and preview fixtures are not part of the UI.
    product_sources = [
        path for path in (FRONTEND / "src").rglob("*")
        if path.suffix in (".ts", ".tsx", ".css") and ".test." not in path.name
    ]
    used = {
        ord(char)
        for path in product_sources
        for char in path.read_text(encoding="utf-8")
        if ord(char) >= 0x20
    }
    chars.update(used)

    options = subset.Options()
    options.flavor = "woff2"
    options.layout_features = ["*"]
    options.name_IDs = ["*"]
    options.name_legacy = True
    sub = subset.Subsetter(options=options)
    sub.populate(unicodes=chars)
    sub.subset(font)
    # Subset before instancing to preserve the variable-glyph table's keys.
    font = instantiateVariableFont(font, {"wght": (400, 400, 600)}, inplace=True)
    font.recalcTimestamp = False

    # Distinct family name for the modified derivative. Preserve all original
    # copyright/license entries and never use the upstream reserved name Source.
    names = font["name"]
    replacements = {
        1: "AgentLink Sans SC",
        3: "AgentLinkSansSC-NotoSansSC-UI-Subset",
        4: "AgentLink Sans SC Regular",
        6: "AgentLinkSansSC-Regular",
        16: "AgentLink Sans SC",
        21: "AgentLink Sans SC",
        25: "AgentLinkSansSC",
    }
    for record in list(names.names):
        if record.nameID in replacements:
            names.setName(
                replacements[record.nameID], record.nameID, record.platformID,
                record.platEncID, record.langID,
            )
    font.flavor = "woff2"
    args.output.parent.mkdir(parents=True, exist_ok=True)
    font.save(args.output)

    checked = TTFont(args.output)
    cmap = checked.getBestCmap()
    missing = {
        code for code in used if code not in cmap
        and unicodedata.name(chr(code), "").startswith("CJK UNIFIED IDEOGRAPH")
    }
    if missing:
        raise SystemExit(f"Missing UI Han codepoints: {sorted(missing)}")
    print(f"{args.output}: {args.output.stat().st_size:,} bytes; {len(cmap):,} Unicode mappings")
    print(f"SHA-256 {hashlib.sha256(args.output.read_bytes()).hexdigest()}")


if __name__ == "__main__":
    main()
