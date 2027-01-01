#!/usr/bin/env python3
"""Regenerate the committed Windows ICO from the existing desktop logo (Pillow)."""
import io
import struct
from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parents[2]
SIZES = (16, 24, 32, 48, 64, 128, 256)


def frame(master, size):
    # macOS masks the square logo automatically; Windows displays its actual
    # alpha channel. Apply a single outer mask, not a second inset logo or
    # colored matte. Retain the original resampled RGB at every pixel.
    rgb = master.convert("RGB").resize((size, size), Image.Resampling.LANCZOS)
    scale = 8
    width = size * scale
    mask = Image.new("L", (width, width), 0)
    ImageDraw.Draw(mask).rounded_rectangle(
        (0, 0, width - 1, width - 1), radius=round(width * 0.21), fill=255)
    rgb.putalpha(mask.resize((size, size), Image.Resampling.BOX))
    return rgb


def build_icon(master):
    if master.width != master.height or master.width < max(SIZES):
        raise ValueError("expected the square high-resolution desktop logo")
    # Store a separately resampled 32-bit PNG for every shell/installer size.
    # Do not rely on ICO encoders to discard the antialiased alpha channel.
    blobs = []
    for size in SIZES:
        png = io.BytesIO()
        frame(master, size).save(png, format="PNG", compress_level=9)
        blobs.append(png.getvalue())
    header = struct.pack("<HHH", 0, 1, len(SIZES))
    entries = bytearray()
    offset = len(header) + 16 * len(SIZES)
    for size, blob in zip(SIZES, blobs):
        dim = size if size < 256 else 0
        entries += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(blob), offset)
        offset += len(blob)
    return header + entries + b"".join(blobs)


if __name__ == "__main__":
    folder = ROOT / "apps/desktop/icons"
    with Image.open(folder / "icon.png") as master:
        (folder / "icon.ico").write_bytes(build_icon(master))
