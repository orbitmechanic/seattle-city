#!/usr/bin/env python3
"""Seattle far-canopy proxies: precompute the aggregated CANO voxel canopy.

The viewer streams real trees out to `UNLOAD_M` (1050 m). Beyond that the PNW
residential hillsides go bald. This script does the grunt work once, offline:
it aggregates `seattle_trees.bin` into 140 m tiles (16 x 16 cells, 8.75 m) and
writes `seattle_canopy.bin`, a sparse tile directory of occupied columns plus
one `u8 col_x, u8 col_z, u16 height_cm, u8 species` record per column.

The runtime (`viewer/src/tree_canopy.rs`) only decodes this file and spawns one
static cuboid per column; it never re-scans the tree dataset per frame or per
tile build.

Aggregation rules
-----------------
- Coordinates are integer centimetres: CityPack node centre (rounded to cm)
  plus the record's decimetre offset. This makes the tile/cell split exact and
  parity-testable (no float boundary ambiguity).
- A column keeps the tallest record in its cell; on a height tie the first
  record in dataset order wins.
- Species applies the same >=85% conifer re-weight as the near-field spawn
  path in `trees.rs`: `hash01_pos(z, x) < 0.85` picks douglas_fir (0) 60% /
  western_red_cedar (1) 40% by a second position hash, otherwise the record's
  own species with broadleaf/ornamental clamped to >= 2.

CANO v1 layout (little-endian)
------------------------------
    header  24 bytes
        magic "CANO" | u16 version=1 | u16 tile_cm=14000 | u8 cols=16
        u8 stride=5 | u32 tile_count | u32 column_count | u32 header_bytes=24
        u16 reserved=0
    tiles   16 bytes each, sorted by (tile_x, tile_z)
        i32 tile_x | i32 tile_z | u32 first_column | u32 column_count
    columns 5 bytes each, sorted by (col_z, col_x) inside a tile
        u8 col_x | u8 col_z | u16 height_cm | u8 species

Outputs
-------
- assets/datasets/seattle_canopy.bin
- datasets/seattle/canopy_report.json (counts, hashes, histogram)
- datasets/seattle/manifest.json (derived.canopy + counts)

Run:
    python3 scripts/tree_canopy_build.py
    python3 scripts/tree_canopy_build.py --check     # verify existing bin
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import struct
import time
from datetime import datetime, timezone

import numpy as np

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TREE_BIN = os.path.join(ROOT, "assets/datasets/seattle_trees.bin")
PACK = os.path.join(ROOT, "assets/datasets/seattle.citypack")
CANOPY_BIN = os.path.join(ROOT, "assets/datasets/seattle_canopy.bin")
REPORT = os.path.join(ROOT, "datasets/seattle/canopy_report.json")
MANIFEST = os.path.join(ROOT, "datasets/seattle/manifest.json")

MAGIC = b"CANO"
VERSION = 1
TILE_M = 140.0
TILE_CM = 14_000
COLS = 16
CELL_CM = 875  # 8.75 m
COLUMN_STRIDE = 5
HEADER_BYTES = 24
TILE_BYTES = 16

SPECIES = [
    "douglas_fir",
    "western_red_cedar",
    "bigleaf_maple",
    "pacific_madrone",
    "cherry",
    "london_plane",
]
CONIFER = {0, 1}


def log(*args: object) -> None:
    print(*args, flush=True)


def sha256(path: str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def f32(value: object) -> np.float32:
    return np.float32(value)


def _round_away(value: np.float32) -> int:
    """Rust f32::round: nearest integer, ties away from zero."""
    v = float(value)
    return math.floor(v + 0.5) if v >= 0.0 else math.ceil(v - 0.5)


def hash01_pos(x: float, z: float) -> float:
    """Bit-exact port of trees.rs::hash01_pos (f32 inputs)."""
    x = f32(x)
    z = f32(z)
    ix = _round_away(f32(x * f32(10.0))) & 0xFFFFFFFF
    iz = _round_away(f32(z * f32(10.0))) & 0xFFFFFFFF
    value = (ix * 0x9E37_79B9) & 0xFFFFFFFF
    value ^= ((iz << 13) | (iz >> 19)) & 0xFFFFFFFF
    value &= 0xFFFFFFFF
    value ^= value >> 16
    value = (value * 0x7FEB_352D) & 0xFFFFFFFF
    value ^= value >> 15
    return (value & 0x00FF_FFFF) / 16_777_216.0


def canopy_species(x: float, z: float, record_species: int) -> int:
    """The near-field evergreen re-weight, applied per record."""
    roll = hash01_pos(z, x)
    if roll < 0.85:
        return 0 if hash01_pos(f32(f32(x) + f32(13.0)), f32(f32(z) - f32(7.0))) < 0.6 else 1
    return max(record_species, 2)


def pack_centers_cm(path: str) -> list[tuple[int, int, float, float]]:
    """CityPack v2 node centres: (cm_x, cm_z, f32_x, f32_z) per node."""
    with open(path, "rb") as handle:
        data = handle.read()
    if data[:4] != b"CDPK":
        raise SystemExit("bad citypack magic")
    version, header_bytes, node_count, _buildings, _streets, _chunks = struct.unpack_from(
        "<HIIIII", data, 4
    )
    if version != 2:
        raise SystemExit(f"unsupported citypack version {version}")
    centers = []
    pos = 26
    for _ in range(node_count):
        cx, cz = struct.unpack_from("<ff", data, pos + 19)
        centers.append((round(cx * 100.0), round(cz * 100.0), cx, cz))
        pos += 50
        name_len = data[pos]
        pos += 1 + name_len + 8
    if len(centers) != node_count:
        raise SystemExit("citypack node directory truncated")
    return centers


def load_trees(path: str) -> tuple[bytes, list[tuple[int, int]], int]:
    with open(path, "rb") as handle:
        data = handle.read()
    if len(data) < 18 or data[:4] != b"TRES":
        raise SystemExit("bad tree dataset magic")
    version, node_count, total = struct.unpack_from("<HII", data, 4)
    if version != 1:
        raise SystemExit(f"unsupported tree dataset version {version}")
    need = 18 + node_count * 8
    if len(data) < need:
        raise SystemExit("tree dataset directory truncated")
    directory = [struct.unpack_from("<II", data, 18 + index * 8) for index in range(node_count)]
    counted = sum(count for _offset, count in directory)
    if counted != total:
        log(f"WARN: directory counts {counted} != header total {total}")
    return data, directory, total


def aggregate(
    data: bytes, directory: list[tuple[int, int]], centers: list[tuple[int, int, float, float]]
) -> tuple[dict[tuple[int, int], dict[tuple[int, int], tuple[int, int]]], dict[str, int]]:
    if len(centers) < len(directory):
        raise SystemExit(
            f"citypack has {len(centers)} nodes, tree dataset has {len(directory)}"
        )
    tiles: dict[tuple[int, int], dict[tuple[int, int], tuple[int, int]]] = {}
    stats = {"records": 0, "skipped": 0}
    for node_index, (offset, count) in enumerate(directory):
        if count == 0:
            continue
        center_cm_x, center_cm_z, center_x, center_z = centers[node_index]
        at = offset
        for _ in range(count):
            if at + 10 > len(data):
                stats["skipped"] += 1
                break
            qx, qz, height_cm, record_species = struct.unpack_from("<hhHB", data, at)
            at += 10
            x_cm = center_cm_x + qx * 10
            z_cm = center_cm_z + qz * 10
            tile_x = x_cm // TILE_CM
            tile_z = z_cm // TILE_CM
            col_x = (x_cm - tile_x * TILE_CM) // CELL_CM
            col_z = (z_cm - tile_z * TILE_CM) // CELL_CM
            if not (0 <= col_x < COLS and 0 <= col_z < COLS):
                raise SystemExit(f"cell out of range: {col_x},{col_z} at {x_cm},{z_cm}")
            # The hash runs on the same f32 record coordinates the near-field
            # spawn path sees, so the palette agrees tree-for-tree.
            x = f32(f32(center_x) + f32(f32(qx) * f32(0.1)))
            z = f32(f32(center_z) + f32(f32(qz) * f32(0.1)))
            species = canopy_species(x, z, record_species)
            cell = (col_x, col_z)
            cell_map = tiles.setdefault((tile_x, tile_z), {})
            existing = cell_map.get(cell)
            if existing is None or height_cm > existing[0]:
                cell_map[cell] = (height_cm, species)
            stats["records"] += 1
    return tiles, stats


def serialize(tiles: dict[tuple[int, int], dict[tuple[int, int], tuple[int, int]]]) -> bytes:
    keys = sorted(tiles)
    columns = 0
    for key in keys:
        columns += len(tiles[key])
    header = MAGIC + struct.pack(
        "<HHBBIIIH", VERSION, TILE_CM, COLS, COLUMN_STRIDE, len(keys), columns, HEADER_BYTES, 0
    )
    assert len(header) == HEADER_BYTES
    out = bytearray(header)
    first = 0
    body = bytearray()
    for tile_x, tile_z in keys:
        cells = tiles[(tile_x, tile_z)]
        ordered = sorted(cells.items(), key=lambda item: (item[0][1], item[0][0]))
        for (col_x, col_z), (height_cm, species) in ordered:
            body += struct.pack("<BBHB", col_x, col_z, height_cm, species)
        out += struct.pack("<iiII", tile_x, tile_z, first, len(ordered))
        first += len(ordered)
    out += body
    return bytes(out)


def parse_canopy(data: bytes) -> tuple[dict[tuple[int, int], dict[tuple[int, int], tuple[int, int]]], dict]:
    if len(data) < HEADER_BYTES or data[:4] != MAGIC:
        raise SystemExit("bad canopy magic")
    version, tile_cm, cols, stride, tile_count, column_count, header_bytes, _res = struct.unpack_from(
        "<HHBBIIIH", data, 4
    )
    if version != VERSION or tile_cm != TILE_CM or cols != COLS or stride != COLUMN_STRIDE:
        raise SystemExit("unsupported canopy layout")
    if header_bytes != HEADER_BYTES:
        raise SystemExit("unexpected canopy header size")
    expect = HEADER_BYTES + tile_count * TILE_BYTES + column_count * COLUMN_STRIDE
    if len(data) != expect:
        raise SystemExit(f"canopy size {len(data)} != expected {expect}")
    tiles: dict[tuple[int, int], dict[tuple[int, int], tuple[int, int]]] = {}
    at = header_bytes
    for _ in range(tile_count):
        tile_x, tile_z, first, count = struct.unpack_from("<iiII", data, at)
        at += TILE_BYTES
        cells = {}
        base = HEADER_BYTES + tile_count * TILE_BYTES + first * COLUMN_STRIDE
        for index in range(count):
            col_x, col_z, height_cm, species = struct.unpack_from(
                "<BBHB", data, base + index * COLUMN_STRIDE
            )
            cells[(col_x, col_z)] = (height_cm, species)
        tiles[(tile_x, tile_z)] = cells
    meta = {
        "tiles": tile_count,
        "columns": column_count,
        "header_bytes": header_bytes,
        "tile_bytes": TILE_BYTES,
        "column_bytes": COLUMN_STRIDE,
    }
    return tiles, meta


def histogram(values: list[int]) -> dict[str, int]:
    buckets = [(1, 8), (9, 16), (17, 32), (33, 64), (65, 128), (129, 256)]
    out: dict[str, int] = {}
    for low, high in buckets:
        count = sum(1 for value in values if low <= value <= high)
        out[f"{low}-{high}"] = count
    return out


def percentiles(values: list[int]) -> dict[str, float | int]:
    if not values:
        return {"min": 0, "p50": 0, "p95": 0, "max": 0}
    ordered = sorted(values)
    def pick(p: float) -> int:
        return ordered[min(len(ordered) - 1, int(round((len(ordered) - 1) * p)))]
    return {
        "min": ordered[0],
        "p50": pick(0.50),
        "p95": pick(0.95),
        "max": ordered[-1],
    }


def build(args: argparse.Namespace) -> tuple[bytes, dict]:
    started = time.time()
    centers = pack_centers_cm(args.pack)
    data, directory, total = load_trees(args.trees)
    tiles, stats = aggregate(data, directory, centers)
    blob = serialize(tiles)

    columns = sum(len(cells) for cells in tiles.values())
    species_counts = [0] * len(SPECIES)
    heights: list[int] = []
    per_tile: list[int] = []
    for cells in tiles.values():
        per_tile.append(len(cells))
        for height_cm, species in cells.values():
            species_counts[species] += 1
            heights.append(height_cm)
    conifer = sum(species_counts[0:2])
    report = {
        "generated_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "input": {
            "path": os.path.relpath(args.trees, ROOT),
            "sha256": sha256(args.trees),
            "bytes": os.path.getsize(args.trees),
            "trees": total,
            "nodes": len(directory),
            "nonempty_nodes": sum(1 for _offset, count in directory if count),
        },
        "pack": {
            "path": os.path.relpath(args.pack, ROOT),
            "sha256": sha256(args.pack),
            "nodes": len(centers),
        },
        "output": {
            "path": os.path.relpath(args.out, ROOT),
            "sha256": hashlib.sha256(blob).hexdigest(),
            "bytes": len(blob),
            "magic": "CANO",
            "version": VERSION,
            "header_bytes": HEADER_BYTES,
            "tile_bytes": TILE_BYTES,
            "column_bytes": COLUMN_STRIDE,
            "tiles": len(tiles),
            "columns": columns,
        },
        "grid": {
            "tile_m": TILE_M,
            "tile_cm": TILE_CM,
            "cols": COLS,
            "cell_m": TILE_CM / 100.0 / COLS,
            "cell_cm": CELL_CM,
        },
        "aggregation": {
            "records": stats["records"],
            "skipped": stats["skipped"],
            "columns": columns,
            "compression": round(columns / stats["records"], 4) if stats["records"] else 0.0,
            "tie_rule": "strictly taller replaces; ties keep the first record in dataset order",
            "species_rule": "hash01_pos(z,x) < 0.85 -> fir 60% / cedar 40%; else record species (>=2)",
        },
        "species": {
            **{key: species_counts[index] for index, key in enumerate(SPECIES)},
            "conifer_pct": round(100.0 * conifer / columns, 2) if columns else 0.0,
        },
        "heights_cm": percentiles(heights),
        "tiles": {
            "count": len(tiles),
            "columns_min": min(per_tile) if per_tile else 0,
            "columns_max": max(per_tile) if per_tile else 0,
            "columns_mean": round(sum(per_tile) / len(per_tile), 3) if per_tile else 0.0,
            "occupancy_histogram": histogram(per_tile),
        },
        "seconds": round(time.time() - started, 2),
    }
    return blob, report


def update_manifest(report: dict) -> None:
    with open(MANIFEST) as handle:
        manifest = json.load(handle)
    output = report["output"]
    manifest.setdefault("derived", {})["canopy"] = {
        "path": output["path"],
        "report": os.path.relpath(REPORT, ROOT),
        "sha256": output["sha256"],
        "tiles": output["tiles"],
        "columns": output["columns"],
        "tile_m": TILE_M,
        "cols": COLS,
        "keyed_by": "world tile (140 m) / 16x16 column grid, precomputed from seattle_trees.bin",
    }
    counts = manifest.setdefault("counts", {})
    counts["seattle_canopy_tiles"] = output["tiles"]
    counts["seattle_canopy_columns"] = output["columns"]
    with open(MANIFEST, "w") as handle:
        json.dump(manifest, handle, indent=2)
        handle.write("\n")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--trees", default=TREE_BIN)
    parser.add_argument("--pack", default=PACK)
    parser.add_argument("--out", default=CANOPY_BIN)
    parser.add_argument("--report", default=REPORT)
    parser.add_argument("--manifest", default=MANIFEST)
    parser.add_argument("--check", action="store_true", help="verify the existing bin instead of writing")
    parser.add_argument("--no-manifest", action="store_true")
    args = parser.parse_args()

    blob, report = build(args)
    if args.check:
        if not os.path.exists(args.out):
            raise SystemExit(f"--check: missing {args.out}")
        on_disk = open(args.out, "rb").read()
        if on_disk != blob:
            parsed, _meta = parse_canopy(on_disk)
            fresh, _stats = aggregate(
                *load_trees(args.trees)[0:2], pack_centers_cm(args.pack)
            )
            missing = set(fresh) - set(parsed)
            extra = set(parsed) - set(fresh)
            differing = sum(1 for key in fresh if parsed.get(key) != fresh[key])
            raise SystemExit(
                f"--check: bin differs (missing={len(missing)} extra={len(extra)} tiles={differing})"
            )
        log(f"check: {os.path.relpath(args.out, ROOT)} matches {report['output']['sha256']}")
        return

    with open(args.out, "wb") as handle:
        handle.write(blob)
    with open(args.report, "w") as handle:
        json.dump(report, handle, indent=2)
        handle.write("\n")
    if not args.no_manifest:
        update_manifest(report)

    log(
        "canopy: {trees} trees -> {tiles} tiles / {columns} columns, {bytes} bytes "
        "({compression:.1f}% of records), conifer {conifer:.1f}%".format(
            trees=report["input"]["trees"],
            tiles=report["output"]["tiles"],
            columns=report["output"]["columns"],
            bytes=report["output"]["bytes"],
            compression=100.0 * report["aggregation"]["compression"],
            conifer=report["species"]["conifer_pct"],
        )
    )
    log(f"wrote {os.path.relpath(args.out, ROOT)} sha256 {report['output']['sha256']}")


if __name__ == "__main__":
    main()
