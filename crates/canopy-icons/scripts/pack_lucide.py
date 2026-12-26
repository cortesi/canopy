#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# dependencies = []
# ///
"""Pack a pinned Lucide SVG release into a deflate-compressed binary asset.

Binary format (all little-endian u32 lengths, UTF-8 strings):
    magic:        b"CICO" (4 bytes)
    version:      u32 = 1
    icon_count:   u32
    alias_count:  u32
    icons:        icon_count * (name_len: u32, name: [u8], inner_len: u32, inner: [u8])
    aliases:      alias_count * (alias_len: u32, alias: [u8], target_len: u32, target: [u8])
"""

from __future__ import annotations

import argparse
import io
import json
import re
import struct
import tarfile
import urllib.request
import zlib
from pathlib import Path

DEFAULT_VERSION = "1.96.0"
SVG_RE = re.compile(
    r"^\s*<svg\b([^>]*)>(.*)</svg>\s*$",
    re.DOTALL,
)
WHITESPACE_BETWEEN_TAGS_RE = re.compile(r">\s+<")


def pack_tarball(tar_bytes: bytes, version: str, out_dir: Path) -> None:
    icons: dict[str, str] = {}
    aliases: dict[str, str] = {}
    license_bytes: bytes | None = None

    with tarfile.open(fileobj=io.BytesIO(tar_bytes), mode="r:gz") as tf:
        for member in tf.getmembers():
            if not member.isfile():
                continue
            parts = member.name.split("/", 1)
            if len(parts) != 2:
                continue
            rel = parts[1]
            if rel == "LICENSE":
                f = tf.extractfile(member)
                if f is not None:
                    license_bytes = f.read()
            elif rel.startswith("icons/") and rel.endswith(".svg") and rel.count("/") == 1:
                name = rel[len("icons/") : -len(".svg")]
                f = tf.extractfile(member)
                if f is None:
                    continue
                raw = f.read().decode("utf-8")
                match = SVG_RE.match(raw)
                if not match:
                    raise ValueError(f"unexpected SVG wrapper in {rel}")
                attrs, inner = match.group(1), match.group(2)
                if 'viewBox="0 0 24 24"' not in attrs:
                    raise ValueError(f"unexpected viewBox in {rel}: {attrs}")
                inner = WHITESPACE_BETWEEN_TAGS_RE.sub("><", inner.strip())
                icons[name] = inner
            elif rel.startswith("icons/") and rel.endswith(".json") and rel.count("/") == 1:
                name = rel[len("icons/") : -len(".json")]
                f = tf.extractfile(member)
                if f is None:
                    continue
                meta = json.loads(f.read().decode("utf-8"))
                for entry in meta.get("aliases", []):
                    alias_name = entry["name"] if isinstance(entry, dict) else entry
                    if isinstance(alias_name, str) and alias_name and alias_name != name:
                        aliases.setdefault(alias_name, name)

    if not icons:
        raise RuntimeError("no Lucide SVG icons found in tarball")
    if license_bytes is None:
        raise RuntimeError("LICENSE file not found in Lucide tarball")

    # Keep only aliases that resolve to an existing icon and do not shadow a canonical icon.
    clean_aliases = {
        alias: target
        for alias, target in aliases.items()
        if target in icons and alias not in icons
    }

    sorted_icons = sorted(icons.items())
    sorted_aliases = sorted(clean_aliases.items())

    payload = bytearray()
    payload.extend(b"CICO")
    payload.extend(struct.pack("<III", 1, len(sorted_icons), len(sorted_aliases)))
    for name, inner in sorted_icons:
        nb = name.encode("utf-8")
        ib = inner.encode("utf-8")
        payload.extend(struct.pack("<I", len(nb)))
        payload.extend(nb)
        payload.extend(struct.pack("<I", len(ib)))
        payload.extend(ib)
    for alias, target in sorted_aliases:
        ab = alias.encode("utf-8")
        tb = target.encode("utf-8")
        payload.extend(struct.pack("<I", len(ab)))
        payload.extend(ab)
        payload.extend(struct.pack("<I", len(tb)))
        payload.extend(tb)

    compressor = zlib.compressobj(level=9, wbits=-15)
    compressed = compressor.compress(bytes(payload)) + compressor.flush()

    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "lucide.bin.deflate").write_bytes(compressed)
    (out_dir / "LUCIDE_LICENSE").write_bytes(license_bytes)
    (out_dir / "LUCIDE_VERSION").write_text(
        f"version = {version}\n"
        f"icons = {len(sorted_icons)}\n"
        f"aliases = {len(sorted_aliases)}\n"
        f"uncompressed_bytes = {len(payload)}\n"
        f"compressed_bytes = {len(compressed)}\n",
        encoding="utf-8",
    )
    print(
        f"Packed Lucide {version}: {len(sorted_icons)} icons, "
        f"{len(sorted_aliases)} aliases, {len(payload)} -> {len(compressed)} bytes"
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", default=DEFAULT_VERSION, help="Lucide release tag")
    parser.add_argument("--tarball", type=Path, help="Optional local .tar.gz path")
    parser.add_argument(
        "--out",
        type=Path,
        default=Path(__file__).resolve().parent.parent / "assets",
        help="Output assets directory",
    )
    args = parser.parse_args()

    if args.tarball:
        tar_bytes = args.tarball.read_bytes()
    else:
        url = f"https://api.github.com/repos/lucide-icons/lucide/tarball/{args.version}"
        req = urllib.request.Request(url, headers={"User-Agent": "canopy-icons-packer"})
        with urllib.request.urlopen(req, timeout=60) as resp:
            tar_bytes = resp.read()

    pack_tarball(tar_bytes, args.version, args.out)


if __name__ == "__main__":
    main()
