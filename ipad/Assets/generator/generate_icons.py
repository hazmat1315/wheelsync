#!/usr/bin/env python3
"""Draws the Wheelsync app icon and writes the AppIcon asset catalog.

Standard library only. Every size is drawn from the same shapes at its own resolution, with
analytic anti-aliasing, so small icons stay sharp. Output is deterministic.

    python3 ipad/Assets/generator/generate_icons.py
"""

import json
import math
import struct
import zlib
from pathlib import Path

CATALOG = Path(__file__).resolve().parents[2] / "Wheelsync" / "Assets.xcassets"

# (idiom, points, scales). Debug builds also run on iPhone, so its sizes are here too.
SLOTS = [
    ("iphone", 20, (2, 3)),
    ("iphone", 29, (2, 3)),
    ("iphone", 40, (2, 3)),
    ("iphone", 60, (2, 3)),
    ("ipad", 20, (1, 2)),
    ("ipad", 29, (1, 2)),
    ("ipad", 40, (1, 2)),
    ("ipad", 76, (2,)),
    ("ipad", 83.5, (2,)),
    ("ios-marketing", 1024, (1,)),
]

# Colours match Views/Theme.swift. All geometry is in a unit square, y down.
CYAN = (0.10, 0.78, 0.96)
ORANGE = (1.00, 0.45, 0.28)
TOP = (0.115, 0.125, 0.155)
BOTTOM = (0.030, 0.033, 0.042)
RECORD = (0.050, 0.053, 0.064)
GROOVE = (0.125, 0.135, 0.160)
WHITE = (0.96, 0.97, 0.98)

RADIUS = 0.285
# (centre x, centre y, accent, marker angle in degrees). The second deck overlaps the first.
PLATTERS = [
    (0.355, 0.355, CYAN, -135),
    (0.645, 0.645, ORANGE, -45),
]


def mix(under, over, alpha):
    return tuple(u + (o - u) * alpha for u, o in zip(under, over))


def pixel(x, y, px):
    """Colour at a point; `px` is the width of one pixel in the same units."""

    def inside(distance):
        # Coverage of a shape whose signed distance to this point is `distance`.
        return min(max(0.5 - distance / px, 0.0), 1.0)

    colour = mix(TOP, BOTTOM, y)
    for cx, cy, accent, marker in PLATTERS:
        dx, dy = x - cx, y - cy
        r = math.hypot(dx, dy)
        if r > RADIUS + 0.03 + px:
            continue
        # A dark gap separates the platters where they overlap.
        colour = mix(colour, BOTTOM, inside(r - RADIUS - 0.022))
        colour = mix(colour, accent, inside(r - RADIUS))
        colour = mix(colour, RECORD, inside(r - RADIUS + 0.040))
        for groove in (0.205, 0.168):
            # Fades out on small icons, where a hairline would only be noise.
            strength = min(1.0, 0.012 / px)
            colour = mix(colour, GROOVE, strength * inside(abs(r - groove) - 0.004))
        # Position marker: a capsule from the label out to the rim.
        ux, uy = math.cos(math.radians(marker)), math.sin(math.radians(marker))
        along = min(max(dx * ux + dy * uy, 0.150), 0.205)
        colour = mix(colour, WHITE, inside(math.hypot(dx - along * ux, dy - along * uy) - 0.016))
        colour = mix(colour, accent, inside(r - 0.092))
        colour = mix(colour, RECORD, inside(r - 0.024))
    return colour


def png(size):
    """Opaque 8-bit RGB: App Store icons must not have an alpha channel."""
    raw = bytearray()
    for row in range(size):
        raw.append(0)
        for column in range(size):
            colour = pixel((column + 0.5) / size, (row + 0.5) / size, 1 / size)
            raw.extend(int(min(max(c, 0.0), 1.0) * 255 + 0.5) for c in colour)

    def chunk(kind, data):
        checksum = zlib.crc32(kind + data)
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", checksum)

    header = struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"sRGB", b"\x00")
        + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        + chunk(b"IEND", b"")
    )


def write_json(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n")


def main():
    icons = CATALOG / "AppIcon.appiconset"
    icons.mkdir(parents=True, exist_ok=True)
    for old in icons.glob("*.png"):
        old.unlink()
    info = {"author": "xcode", "version": 1}
    images = []
    sizes = set()
    for idiom, points, scales in SLOTS:
        for scale in scales:
            size = round(points * scale)
            sizes.add(size)
            images.append(
                {
                    "filename": f"icon-{size}.png",
                    "idiom": idiom,
                    "scale": f"{scale}x",
                    "size": f"{points}x{points}",
                }
            )
    for size in sorted(sizes):
        (icons / f"icon-{size}.png").write_bytes(png(size))
    write_json(icons / "Contents.json", {"images": images, "info": info})
    write_json(CATALOG / "Contents.json", {"info": info})
    print(f"Wrote {len(sizes)} icons to {icons}")


if __name__ == "__main__":
    main()
