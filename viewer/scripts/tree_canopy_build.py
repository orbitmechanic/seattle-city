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

CANO v2 layout (little-endian)
------------------------------
    header  24 bytes
        magic "CANO" | u16 version=2 | u16 tile_cm=14000 | u8 cols=16
        u8 stride=5 | u32 tile_count | u32 column_count | u32 header_bytes=24
        u16 reserved=0
    tiles   18 bytes each, sorted by (tile_x, tile_z)
        i32 tile_x | i32 tile_z | u32 first_column | u32 column_count
        u8 sky_ao | u8 glow
    columns 5 bytes each, sorted by (col_z, col_x) inside a tile
        u8 col_x | u8 col_z | u16 height_cm | u8 species

CANO v1 is still accepted by readers: it is identical minus the two shading
bytes per tile, and a v1 tile takes the neutral shading (255, 255).

Shading channels (v2)
---------------------
Both bytes are 0..255 multipliers where 255 is the v1-equivalent no-op.

- `sky_ao` is the tile's openness to skylight, computed from the canopy itself.
  For a 5 x 5 tile neighbourhood (the tile and two rings around it), every
  occupied tile contributes `density * (mean_height_m / 30)` weighted by
  `1 / (1 + (dx^2 + dz^2) / 4)`. `density` is `columns / 256` and the mean
  height is the tallest-per-cell canopy mean. The weighted occlusion is mapped
  linearly: `255 * clamp(1 - occlusion / 2.2, 0, 1)`. Dense tall ridges read
  dark inside; clearings read bright. Deterministic f64 arithmetic only.

- `glow` is how much city light originating under and near the tile survives
  the tile's own canopy. It is the same source of truth `environment.rs` uses
  for camera `city_glow`, specialised per tile: every CityPack neighbourhood
  (level 2) contributes `building_density * 1e6 * height_mass`, with
  `height_mass = clamp(mean_height_m / 32, 0, 2.6)` and the same
  `1 / (1 + (d / 1600)^2)` distance kernel, where `d` is the distance from the
  tile centre to the neighbourhood rectangle (0 inside). The raw field is
  normalised by 60 000, square-rooted to spread the low end, and multiplied by
  the canopy transmission `clamp(1 - 0.9 * min(1, density * mean_height_m /
  15), 0, 1)`. Downtown-adjacent sparse canopy reads high; dense forest and
  water/park-adjacent tiles read near zero. Deterministic f64 arithmetic only.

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
VERSION = 2
TILE_M = 140.0
TILE_CM = 14_000
COLS = 16
CELL_CM = 875  # 8.75 m
COLUMN_STRIDE = 5
HEADER_BYTES = 24
TILE_BYTES = 18
TILE_BYTES_V1 = 16
# Shading bake tuning (see the module docstring for the exact formulas).
AO_RADIUS = 2
AO_REFERENCE = 2.2
GLOW_REFERENCE = 60_000.0
GLOW_KERNEL_M = 1_600.0
GLOW_HEIGHT_REF_M = 32.0
GLOW_HEIGHT_MAX = 2.6
GLOW_CANOPY_REF_M = 15.0
GLOW_CANOPY_BLOCK = 0.9
NEUTRAL_SHADE = 255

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


def pack_nodes(path: str) -> list[dict]:
    """CityPack v2 node directory with the fields the shading bake needs."""
    with open(path, "rb") as handle:
        data = handle.read()
    if data[:4] != b"CDPK":
        raise SystemExit("bad citypack magic")
    version, header_bytes, node_count, _buildings, _streets, _chunks = struct.unpack_from(
        "<HIIIII", data, 4
    )
    if version != 2:
        raise SystemExit(f"unsupported citypack version {version}")
    nodes = []
    pos = 26
    for _ in range(node_count):
        level = data[pos]
        buildings = struct.unpack_from("<I", data, pos + 11)[0]
        cx, cz = struct.unpack_from("<ff", data, pos + 19)
        x0, z0, x1, z1 = struct.unpack_from("<ffff", data, pos + 27)
        height_cm = struct.unpack_from("<H", data, pos + 43)[0]
        name_len = data[pos + 50]
        name = data[pos + 51 : pos + 51 + name_len].decode("utf-8", "replace")
        nodes.append(
            {
                "level": level,
                "buildings": buildings,
                "cx": cx,
                "cz": cz,
                "cx_cm": round(cx * 100.0),
                "cz_cm": round(cz * 100.0),
                "x0": x0,
                "z0": z0,
                "x1": x1,
                "z1": z1,
                "mean_height_m": float(np.float32(height_cm) / np.float32(100.0)),
                "name": name,
            }
        )
        pos += 59 + name_len
    if len(nodes) != node_count:
        raise SystemExit("citypack node directory truncated")
    if pos != header_bytes:
        raise SystemExit(f"citypack directory ended at {pos}, header says {header_bytes}")
    return nodes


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
    data: bytes, directory: list[tuple[int, int]], nodes: list[dict]
) -> tuple[dict[tuple[int, int], dict[tuple[int, int], tuple[int, int]]], dict[str, int]]:
    if len(nodes) < len(directory):
        raise SystemExit(
            f"citypack has {len(nodes)} nodes, tree dataset has {len(directory)}"
        )
    tiles: dict[tuple[int, int], dict[tuple[int, int], tuple[int, int]]] = {}
    stats = {"records": 0, "skipped": 0}
    for node_index, (offset, count) in enumerate(directory):
        if count == 0:
            continue
        node = nodes[node_index]
        center_cm_x, center_cm_z = node["cx_cm"], node["cz_cm"]
        center_x, center_z = node["cx"], node["cz"]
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


def round_half_away(value: float) -> int:
    """Round to nearest integer, ties away from zero (f64)."""
    return math.floor(value + 0.5) if value >= 0.0 else math.ceil(value - 0.5)


def tile_stats(
    cells: dict[tuple[int, int], tuple[int, int]] | None,
) -> tuple[float, float]:
    """(canopy density, mean height in metres) for one tile's columns.

    Mean height is summed in the serialised (col_z, col_x) order so the Python
    bake and the Rust parity test can reproduce the same f64 bits.
    """
    if not cells:
        return (0.0, 0.0)
    ordered = sorted(cells.items(), key=lambda item: (item[0][1], item[0][0]))
    density = len(ordered) / 256.0
    mean_height_m = sum(height_cm for (_cell, (height_cm, _species)) in ordered)
    mean_height_m = mean_height_m / len(ordered) / 100.0
    return (density, mean_height_m)


def compute_sky_ao(
    tiles: dict[tuple[int, int], dict[tuple[int, int], tuple[int, int]]],
) -> dict[tuple[int, int], int]:
    """Per-tile skylight openness from the canopy neighbourhood (0..255)."""
    shading: dict[tuple[int, int], int] = {}
    for tile_x, tile_z in sorted(tiles):
        occlusion = 0.0
        for dx in range(-AO_RADIUS, AO_RADIUS + 1):
            for dz in range(-AO_RADIUS, AO_RADIUS + 1):
                density, mean_height_m = tile_stats(tiles.get((tile_x + dx, tile_z + dz)))
                mass = density * (mean_height_m / 30.0)
                weight = 1.0 / (1.0 + (dx * dx + dz * dz) / 4.0)
                occlusion += weight * mass
        openness = min(max(1.0 - occlusion / AO_REFERENCE, 0.0), 1.0)
        shading[(tile_x, tile_z)] = round_half_away(255.0 * openness)
    return shading


def compute_glow(
    tiles: dict[tuple[int, int], dict[tuple[int, int], tuple[int, int]]],
    nodes: list[dict],
) -> dict[tuple[int, int], int]:
    """Per-tile city-light retention under the canopy (0..255)."""
    sources: list[tuple[float, float, float, float, float, float]] = []
    for node in nodes:
        if node["level"] != 2:
            continue
        x0, z0, x1, z1 = node["x0"], node["z0"], node["x1"], node["z1"]
        area = max((x1 - x0) * (z1 - z0), 1.0)
        density = node["buildings"] / area
        height_mass = min(max(node["mean_height_m"] / GLOW_HEIGHT_REF_M, 0.0), GLOW_HEIGHT_MAX)
        sources.append((x0, z0, x1, z1, density, height_mass))
    shading: dict[tuple[int, int], int] = {}
    kernel_scale = GLOW_KERNEL_M * GLOW_KERNEL_M
    for tile_x, tile_z in sorted(tiles):
        centre_x = tile_x * TILE_M + TILE_M * 0.5
        centre_z = tile_z * TILE_M + TILE_M * 0.5
        raw = 0.0
        for x0, z0, x1, z1, density, height_mass in sources:
            dx = max(x0 - centre_x, 0.0, centre_x - x1)
            dz = max(z0 - centre_z, 0.0, centre_z - z1)
            kernel = 1.0 / (1.0 + (dx * dx + dz * dz) / kernel_scale)
            raw += density * 1.0e6 * height_mass * kernel
        density, mean_height_m = tile_stats(tiles[(tile_x, tile_z)])
        block = min(1.0, density * (mean_height_m / GLOW_CANOPY_REF_M))
        transmission = max(0.0, 1.0 - GLOW_CANOPY_BLOCK * block)
        normalised = min(max(raw / GLOW_REFERENCE, 0.0), 1.0)
        shading[(tile_x, tile_z)] = round_half_away(
            255.0 * math.sqrt(normalised) * transmission
        )
    return shading


def serialize(
    tiles: dict[tuple[int, int], dict[tuple[int, int], tuple[int, int]]],
    sky_ao: dict[tuple[int, int], int],
    glow: dict[tuple[int, int], int],
) -> bytes:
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
        out += struct.pack(
            "<iiIIBB",
            tile_x,
            tile_z,
            first,
            len(ordered),
            sky_ao[(tile_x, tile_z)],
            glow[(tile_x, tile_z)],
        )
        first += len(ordered)
    out += body
    return bytes(out)


def parse_canopy(
    data: bytes,
) -> tuple[
    dict[tuple[int, int], dict[tuple[int, int], tuple[int, int]]],
    dict[tuple[int, int], tuple[int, int]],
    dict,
]:
    if len(data) < HEADER_BYTES or data[:4] != MAGIC:
        raise SystemExit("bad canopy magic")
    version, tile_cm, cols, stride, tile_count, column_count, header_bytes, _res = struct.unpack_from(
        "<HHBBIIIH", data, 4
    )
    if version not in (1, 2) or tile_cm != TILE_CM or cols != COLS or stride != COLUMN_STRIDE:
        raise SystemExit("unsupported canopy layout")
    if header_bytes != HEADER_BYTES:
        raise SystemExit("unexpected canopy header size")
    tile_bytes = TILE_BYTES if version == 2 else TILE_BYTES_V1
    expect = HEADER_BYTES + tile_count * tile_bytes + column_count * COLUMN_STRIDE
    if len(data) != expect:
        raise SystemExit(f"canopy size {len(data)} != expected {expect}")
    tiles: dict[tuple[int, int], dict[tuple[int, int], tuple[int, int]]] = {}
    shading: dict[tuple[int, int], tuple[int, int]] = {}
    at = header_bytes
    for _ in range(tile_count):
        tile_x, tile_z, first, count = struct.unpack_from("<iiII", data, at)
        if version == 2:
            sky_ao, glow = struct.unpack_from("<BB", data, at + 16)
        else:
            sky_ao, glow = NEUTRAL_SHADE, NEUTRAL_SHADE
        at += tile_bytes
        cells = {}
        base = HEADER_BYTES + tile_count * tile_bytes + first * COLUMN_STRIDE
        for index in range(count):
            col_x, col_z, height_cm, species = struct.unpack_from(
                "<BBHB", data, base + index * COLUMN_STRIDE
            )
            cells[(col_x, col_z)] = (height_cm, species)
        tiles[(tile_x, tile_z)] = cells
        shading[(tile_x, tile_z)] = (sky_ao, glow)
    meta = {
        "version": version,
        "tiles": tile_count,
        "columns": column_count,
        "header_bytes": header_bytes,
        "tile_bytes": tile_bytes,
        "column_bytes": COLUMN_STRIDE,
        "neutral_shade": NEUTRAL_SHADE if version == 1 else None,
    }
    return tiles, shading, meta


def histogram(values: list[int]) -> dict[str, int]:
    buckets = [(1, 8), (9, 16), (17, 32), (33, 64), (65, 128), (129, 256)]
    out: dict[str, int] = {}
    for low, high in buckets:
        count = sum(1 for value in values if low <= value <= high)
        out[f"{low}-{high}"] = count
    return out


def byte_histogram(values: list[int]) -> dict[str, int]:
    """16-wide histogram over the 0..255 shading range."""
    out: dict[str, int] = {}
    for low in range(0, 256, 16):
        high = low + 15
        out[f"{low}-{high}"] = sum(1 for value in values if low <= value <= high)
    return out


def channel_report(
    shading: dict[tuple[int, int], int], index: int, definition: str
) -> dict:
    values = [value[index] for value in shading.values()]
    ordered = sorted(values)
    low = [(key, value[index]) for key, value in shading.items()]
    low.sort(key=lambda item: (item[1], item[0]))
    return {
        "definition": definition,
        "min": ordered[0] if ordered else 0,
        "p10": ordered[len(ordered) // 10] if ordered else 0,
        "p50": ordered[len(ordered) // 2] if ordered else 0,
        "p90": ordered[(len(ordered) * 9) // 10] if ordered else 0,
        "max": ordered[-1] if ordered else 0,
        "histogram": byte_histogram(values),
        "darkest_tiles": [
            {"tile_x": key[0], "tile_z": key[1], "value": value} for key, value in low[:8]
        ],
        "brightest_tiles": [
            {"tile_x": key[0], "tile_z": key[1], "value": value}
            for key, value in reversed(low[-8:])
        ],
    }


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
    nodes = pack_nodes(args.pack)
    data, directory, total = load_trees(args.trees)
    tiles, stats = aggregate(data, directory, nodes)
    sky_ao = compute_sky_ao(tiles)
    glow = compute_glow(tiles, nodes)
    blob = serialize(tiles, sky_ao, glow)
    shading = {key: (sky_ao[key], glow[key]) for key in tiles}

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
            "nodes": len(nodes),
            "neighbourhoods": sum(1 for node in nodes if node["level"] == 2),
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
            "shading_bytes": len(tiles) * (TILE_BYTES - TILE_BYTES_V1),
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
        "shading": {
            "neutral": NEUTRAL_SHADE,
            "neutral_rule": "v1 tiles decode as (255, 255), which is the v1-equivalent no-op",
            "sky_ao": channel_report(
                shading,
                0,
                "canopy skylight openness: 255 = open/no darkening, low = dense tall "
                "neighbourhood; 5x5 tile occlusion, weight 1/(1+(dx^2+dz^2)/4), "
                "mass = density*(mean_height_m/30), mapped 255*clamp(1-occ/2.2,0,1)",
            ),
            "glow": channel_report(
                shading,
                1,
                "city-light retention under the canopy: 255 = unattenuated (v1-equivalent), "
                "low = dense canopy / no city; CityPack level-2 neighbourhoods, "
                "density*1e6*clamp(mean_height_m/32,0,2.6)*1/(1+(d/1600)^2), "
                "normalised by 60000, sqrt, times clamp(1-0.9*min(1,density*mean_height_m/15),0,1)",
            ),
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
        "version": output["version"],
        "tiles": output["tiles"],
        "columns": output["columns"],
        "tile_m": TILE_M,
        "cols": COLS,
        "channels": ["sky_ao", "glow"],
        "neutral_shade": NEUTRAL_SHADE,
        "keyed_by": "world tile (140 m) / 16x16 column grid, precomputed from seattle_trees.bin; v2 adds per-tile sky_ao + glow",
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
            parsed, parsed_shading, parsed_meta = parse_canopy(on_disk)
            check_nodes = pack_nodes(args.pack)
            fresh, _stats = aggregate(*load_trees(args.trees)[0:2], check_nodes)
            fresh_ao = compute_sky_ao(fresh)
            fresh_glow = compute_glow(fresh, check_nodes)
            missing = set(fresh) - set(parsed)
            extra = set(parsed) - set(fresh)
            differing = sum(1 for key in fresh if parsed.get(key) != fresh[key])
            differing_shade = sum(
                1
                for key in fresh
                if parsed_shading.get(key) != (fresh_ao[key], fresh_glow[key])
            )
            raise SystemExit(
                f"--check: bin differs (on-disk v{parsed_meta['version']}, "
                f"missing={len(missing)} extra={len(extra)} tiles={differing} "
                f"shading={differing_shade})"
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
