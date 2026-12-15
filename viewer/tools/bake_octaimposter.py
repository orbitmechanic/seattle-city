#!/usr/bin/env python3
"""C7 Gate A: offline octahedral-imposter baker spike.

Bakes ONE tree species from the same procedural card mesh used by
viewer/src/trees.rs into an octahedral view atlas (colour + 16-bit depth),
then renders isolation comparisons against the current far card and the LOD0
truth. No runtime code; this is the Gate A feasibility spike.

Octahedral map (vertical pole = tree up):
  forward:  s = |dx|+|dy|+|dz|; u = dx/s; w = dz/s;
            if dy < 0: u = (1-|w|) sign(u); w = (1-|u|) sign(w)
  inverse:  nz = 1-|u|-|w|;
            if nz >= 0: (nx,ny)=(u,w) else
              nx=(1-|w|)sign(u); ny=(1-|u|)sign(w)
            dir = normalize((nx, nz, ny))   # nz = vertical

The grid is COLS x ROWS over the octahedral square; each cell is one baked
orthographic view. The runtime (Gate B) will map the camera direction into the
square and blend the 4 nearest cells.

Usage:
  python3 tools/bake_octaimposter.py --dirs 128 --tile 256
  python3 tools/bake_octaimposter.py --all
"""
from __future__ import annotations

import argparse
import json
import math
import time
from pathlib import Path

import numpy as np
from PIL import Image

ROOT = Path(__file__).resolve().parents[1]
CAPTURES = ROOT / "captures"
DATASETS = ROOT / "datasets" / "seattle"

# Keep in sync with viewer/src/trees.rs (species 0, tint 6, LOD 0 source).
SPECIES = 0
SPECIES_NAME = "douglas_fir"
TINT = 6
TINT_COUNT = 12
HALF = 0.55  # orthographic half-extent in tree-height units (height = 1)
SUN = np.array([0.45, 0.75, 0.50], dtype=np.float32)
SUN /= np.linalg.norm(SUN)
AMBIENT = 0.45
SUN_STRENGTH = 0.65
BG = 0.22


def srgb(x: np.ndarray) -> np.ndarray:
    x = np.clip(x, 0.0, 1.0)
    return np.where(x <= 0.0031308, 12.92 * x, 1.055 * np.power(x, 1.0 / 2.4) - 0.055)


def oct_forward(d: np.ndarray) -> tuple[float, float]:
    d = np.asarray(d, dtype=np.float64)
    d = d / np.linalg.norm(d)
    dx, dy, dz = d
    s = abs(dx) + abs(dy) + abs(dz)
    u = dx / s
    w = dz / s
    if dy < 0.0:
        u = (1.0 - abs(w)) * (1.0 if u >= 0 else -1.0)
        w = (1.0 - abs(u)) * (1.0 if w >= 0 else -1.0)
    return float(u), float(w)


def oct_inverse(u: float, w: float) -> np.ndarray:
    nz = 1.0 - abs(u) - abs(w)
    if nz >= 0.0:
        nx, ny = u, w
    else:
        nx = (1.0 - abs(w)) * (1.0 if u >= 0 else -1.0)
        ny = (1.0 - abs(u)) * (1.0 if w >= 0 else -1.0)
    d = np.array([nx, nz, ny], dtype=np.float64)
    return d / np.linalg.norm(d)


def sph_dir(az_deg: float, el_deg: float) -> np.ndarray:
    az = math.radians(az_deg)
    el = math.radians(el_deg)
    return np.array(
        [math.cos(el) * math.cos(az), math.sin(el), math.cos(el) * math.sin(az)],
        dtype=np.float64,
    )


def build_tree(species: int = SPECIES, lod: int = 0, tint: int = TINT):
    # Mirror of tree_mesh() in viewer/src/trees.rs.
    params = [
        (3, 0.30, True, [0.055, 0.14, 0.065]),
        (3, 0.36, True, [0.045, 0.115, 0.060]),
        (3, 0.85, False, [0.10, 0.22, 0.075]),
        (3, 0.60, False, [0.14, 0.24, 0.09]),
        (3, 0.70, False, [0.20, 0.24, 0.11]),
        (3, 0.80, False, [0.13, 0.23, 0.08]),
    ]
    cards, width, conifer, base_color = params[species]
    cards = {0: cards, 1: 2}.get(lod, 1)
    step = tint / (TINT_COUNT - 1.0)
    tint_scale = 0.55 + 0.40 * step
    green = 0.90 + 0.20 * step
    color = np.array(
        [
            min(max(base_color[0] * tint_scale * 0.90, 0.0), 1.0),
            min(max(base_color[1] * tint_scale * green, 0.0), 1.0),
            min(max(base_color[2] * tint_scale * 0.85, 0.0), 1.0),
        ],
        dtype=np.float32,
    )
    trunk = np.array([0.085, 0.075, 0.060], dtype=np.float32)

    verts: list[np.ndarray] = []
    normals: list[np.ndarray] = []
    colors: list[np.ndarray] = []
    tris: list[tuple[int, int, int]] = []

    def push_quad(a, b, c, d, normal, col):
        base = len(verts)
        for p in (a, b, c, d):
            verts.append(np.asarray(p, dtype=np.float32))
            normals.append(np.asarray(normal, dtype=np.float32))
            colors.append(np.asarray(col, dtype=np.float32))
        tris.extend([(base, base + 1, base + 2), (base, base + 2, base + 3)])

    if lod == 0:
        half = 0.035
        top = 0.42
        corners = [
            np.array([-half, 0.0, -half]),
            np.array([half, 0.0, -half]),
            np.array([half, 0.0, half]),
            np.array([-half, 0.0, half]),
        ]
        for side in range(4):
            a = corners[side]
            b = corners[(side + 1) % 4]
            n = np.array([b[2] - a[2], 0.0, -(b[0] - a[0])], dtype=np.float32)
            n /= max(np.linalg.norm(n), 1e-6)
            push_quad(
                a,
                b,
                np.array([b[0], top, b[2]]),
                np.array([a[0], top, a[2]]),
                n,
                trunk,
            )
    top_y = 1.0 if conifer else 0.92
    bottom_y = 0.16 if conifer else 0.34
    for card in range(cards):
        angle = math.pi * card / cards
        sin, cos = math.sin(angle), math.cos(angle)
        across = np.array([cos, 0.0, sin]) * (width * 0.5)
        mid = np.array([0.0, bottom_y + (top_y - bottom_y) * 0.55, 0.0])
        mid_width = across * 1.15
        top_width = across * (0.02 if conifer else 0.30)
        base = np.array([-across[0], bottom_y, -across[2]])
        base_b = np.array([across[0], bottom_y, across[2]])
        normal = np.array([-sin, 0.35, cos], dtype=np.float32)
        normal /= np.linalg.norm(normal)
        push_quad(
            base,
            base_b,
            mid + np.array([mid_width[0], 0.0, mid_width[2]]),
            mid - np.array([mid_width[0], 0.0, mid_width[2]]),
            normal,
            color,
        )
        push_quad(
            mid - np.array([mid_width[0], 0.0, mid_width[2]]),
            mid + np.array([mid_width[0], 0.0, mid_width[2]]),
            np.array([top_width[0], top_y, top_width[2]]),
            np.array([-top_width[0], top_y, -top_width[2]]),
            normal,
            color,
        )
    top_y_h = top_y * 0.78
    across_h = np.array([width * 0.42, 0.0, width * 0.34])
    push_quad(
        np.array([-across_h[0], top_y_h, -across_h[2]]),
        np.array([across_h[0], top_y_h, -across_h[2]]),
        np.array([across_h[0], top_y_h, across_h[2]]),
        np.array([-across_h[0], top_y_h, across_h[2]]),
        np.array([0.0, 1.0, 0.0]),
        color * 0.9,
    )
    return {
        "verts": np.stack(verts),
        "normals": np.stack(normals),
        "colors": np.stack(colors),
        "tris": np.array(tris, dtype=np.int32),
    }


def camera_basis(view_dir: np.ndarray):
    vdir = np.asarray(view_dir, dtype=np.float64)
    vdir = vdir / np.linalg.norm(vdir)
    world_up = np.array([0.0, 1.0, 0.0])
    up = world_up - vdir * np.dot(world_up, vdir)
    if np.linalg.norm(up) < 0.12:
        ref = np.array([0.0, 0.0, -1.0])
        up = ref - vdir * np.dot(ref, vdir)
        if np.linalg.norm(up) < 1e-4:
            ref = np.array([1.0, 0.0, 0.0])
            up = ref - vdir * np.dot(ref, vdir)
    up = up / np.linalg.norm(up)
    right = np.cross(up, vdir)
    right = right / np.linalg.norm(right)
    return vdir.astype(np.float32), right.astype(np.float32), up.astype(np.float32)


def render_mesh(mesh, view_dir, tile: int = 256, ss: int = 2):
    """Orthographic render into a tile; returns (rgba float sRGB, depth_norm)."""
    S = tile * ss
    vdir, right, up = camera_basis(view_dir)
    center = np.array([0.0, 0.5, 0.0], dtype=np.float32)
    V = mesh["verts"] - center
    sx = V @ right
    sy = V @ up
    sd = V @ vdir
    px = (sx / HALF + 1.0) * 0.5 * S
    py = (1.0 - (sy / HALF + 1.0) * 0.5) * S

    zbuf = np.full((S, S), -1.0e9, dtype=np.float32)
    col = np.zeros((S, S, 3), dtype=np.float32)
    cov = np.zeros((S, S), dtype=bool)

    for tri in mesh["tris"]:
        i0, i1, i2 = int(tri[0]), int(tri[1]), int(tri[2])
        x0, y0 = px[i0], py[i0]
        x1, y1 = px[i1], py[i1]
        x2, y2 = px[i2], py[i2]
        minx = max(0, int(math.floor(min(x0, x1, x2))))
        maxx = min(S - 1, int(math.ceil(max(x0, x1, x2))))
        miny = max(0, int(math.floor(min(y0, y1, y2))))
        maxy = min(S - 1, int(math.ceil(max(y0, y1, y2))))
        if minx > maxx or miny > maxy:
            continue
        denom = (y1 - y2) * (x0 - x2) + (x2 - x1) * (y0 - y2)
        if abs(denom) < 1e-12:
            continue
        xs = np.arange(minx, maxx + 1, dtype=np.float32) + 0.5
        ys = np.arange(miny, maxy + 1, dtype=np.float32) + 0.5
        X, Y = np.meshgrid(xs, ys)
        w0 = ((y1 - y2) * (X - x2) + (x2 - x1) * (Y - y2)) / denom
        w1 = ((y2 - y0) * (X - x2) + (x0 - x2) * (Y - y2)) / denom
        w2 = 1.0 - w0 - w1
        inside = (w0 >= 0.0) & (w1 >= 0.0) & (w2 >= 0.0)
        if not inside.any():
            continue
        z = w0 * sd[i0] + w1 * sd[i1] + w2 * sd[i2]
        zslice = zbuf[miny : maxy + 1, minx : maxx + 1]
        keep = inside & (z > zslice)
        if not keep.any():
            continue
        n = (
            w0[..., None] * mesh["normals"][i0]
            + w1[..., None] * mesh["normals"][i1]
            + w2[..., None] * mesh["normals"][i2]
        )
        nlen = np.linalg.norm(n, axis=2, keepdims=True)
        n = n / np.maximum(nlen, 1e-6)
        facing = np.sum(n * vdir, axis=2, keepdims=True) < 0.0
        n = np.where(facing, -n, n)
        ndl = np.maximum(np.sum(n * SUN, axis=2), 0.0)[..., None]
        c = (
            w0[..., None] * mesh["colors"][i0]
            + w1[..., None] * mesh["colors"][i1]
            + w2[..., None] * mesh["colors"][i2]
        )
        lit = c * (AMBIENT + SUN_STRENGTH * ndl)
        zslice[keep] = z[keep]
        cslice = col[miny : maxy + 1, minx : maxx + 1]
        cslice[keep] = lit[keep]
        covslice = cov[miny : maxy + 1, minx : maxx + 1]
        covslice[keep] = True

    cov4 = cov.reshape(tile, ss, tile, ss).astype(np.float32)
    alpha = cov4.mean(axis=(1, 3))
    col4 = col.reshape(tile, ss, tile, ss, 3) * cov4[..., None]
    denom = np.maximum(cov4.sum(axis=(1, 3)), 1.0)
    rgb_lin = col4.sum(axis=(1, 3)) / denom[..., None]
    depth4 = np.where(cov4 > 0, np.full_like(cov4, -1.0e9), -1.0e9)
    # nearest covered depth per pixel (max sd)
    sd4 = np.where(cov, np.broadcast_to(zbuf, (S, S)), -1.0e9)
    # re-render depth cleanly from zbuf (which holds the nearest sd)
    sd4 = zbuf.reshape(tile, ss, tile, ss)
    depth = sd4.max(axis=(1, 3))
    depth_norm = np.clip((HALF - depth) / (2.0 * HALF), 0.0, 1.0)
    depth_norm = np.where(alpha > 0.0, depth_norm, 1.0)
    rgb = srgb(rgb_lin)
    rgba = np.zeros((tile, tile, 4), dtype=np.float32)
    rgba[..., :3] = np.where(alpha[..., None] > 0.0, rgb, 0.0)
    rgba[..., 3] = alpha
    return rgba, depth_norm.astype(np.float32)


def layout(dirs: int):
    return {64: (8, 8), 128: (16, 8), 256: (16, 16)}[dirs]


def bake_atlas(mesh, dirs: int, tile: int, ss: int = 2, log=True):
    cols, rows = layout(dirs)
    atlas = np.zeros((rows * tile, cols * tile, 4), dtype=np.float32)
    depth = np.ones((rows * tile, cols * tile), dtype=np.float32)
    upper = 0
    t0 = time.time()
    for row in range(rows):
        for col in range(cols):
            u = (col + 0.5) / cols * 2.0 - 1.0
            w = (row + 0.5) / rows * 2.0 - 1.0
            d = oct_inverse(u, w)
            if d[1] > 0.0:
                upper += 1
            rgba, dn = render_mesh(mesh, d, tile=tile, ss=ss)
            atlas[row * tile : (row + 1) * tile, col * tile : (col + 1) * tile] = rgba
            depth[row * tile : (row + 1) * tile, col * tile : (col + 1) * tile] = dn
        if log and row % 4 == 0:
            print(f"  atlas {dirs} {cols}x{rows}: row {row + 1}/{rows} ({time.time() - t0:.1f}s)", flush=True)
    return atlas, depth, cols, rows, upper


def sample_tile(img: np.ndarray, u: float, v: float, wrap: bool = False) -> np.ndarray:
    h, w = img.shape[:2]
    if wrap:
        u = u % 1.0
        v = v % 1.0
    x = np.clip(u * (w - 1), 0.0, w - 1.0)
    y = np.clip(v * (h - 1), 0.0, h - 1.0)
    x0 = int(math.floor(x))
    y0 = int(math.floor(y))
    x1 = min(x0 + 1, w - 1)
    y1 = min(y0 + 1, h - 1)
    fx = x - x0
    fy = y - y0
    a = img[y0, x0] * (1 - fx) * (1 - fy) + img[y0, x1] * fx * (1 - fy)
    b = img[y1, x0] * (1 - fx) * fy + img[y1, x1] * fx * fy
    return a + b


def sample_grid(img: np.ndarray, ug: np.ndarray, vg: np.ndarray) -> np.ndarray:
    h, w = img.shape[:2]
    x = np.clip(ug * (w - 1), 0.0, w - 1.0)
    y = np.clip(vg * (h - 1), 0.0, h - 1.0)
    x0 = np.floor(x).astype(np.int32)
    y0 = np.floor(y).astype(np.int32)
    x1 = np.minimum(x0 + 1, w - 1)
    y1 = np.minimum(y0 + 1, h - 1)
    fx = (x - x0)[..., None] if img.ndim == 3 else (x - x0)
    fy = (y - y0)[..., None] if img.ndim == 3 else (y - y0)
    a = img[y0, x0] * (1 - fx) * (1 - fy) + img[y0, x1] * fx * (1 - fy)
    b = img[y1, x0] * (1 - fx) * fy + img[y1, x1] * fx * fy
    return a + b


def sample_imposter(atlas, depth, view_dir, cols, rows, tile, blend=True, parallax=None):
    u, w = oct_forward(np.asarray(view_dir, dtype=np.float32))
    g = np.array([(u + 1.0) * 0.5 * cols, (w + 1.0) * 0.5 * rows], dtype=np.float64)
    cx = g[0] - 0.5
    cy = g[1] - 0.5
    yy, xx = np.mgrid[0:tile, 0:tile].astype(np.float32)
    ug = xx / (tile - 1.0)
    vg = yy / (tile - 1.0)
    if blend:
        x0 = int(math.floor(cx))
        y0 = int(math.floor(cy))
        fx = cx - x0
        fy = cy - y0
        out = np.zeros((tile, tile, 4), dtype=np.float32)
        dep = np.zeros((tile, tile), dtype=np.float32)
        for dy, wy in ((0, 1 - fy), (1, fy)):
            for dx, wx in ((0, 1 - fx), (1, fx)):
                c = min(max(x0 + dx, 0), cols - 1)
                r = min(max(y0 + dy, 0), rows - 1)
                weight = wx * wy
                if weight <= 1e-6:
                    continue
                cell = atlas[r * tile : (r + 1) * tile, c * tile : (c + 1) * tile]
                dcell = depth[r * tile : (r + 1) * tile, c * tile : (c + 1) * tile]
                out += weight * sample_grid(cell, ug, vg)
                dep += weight * sample_grid(dcell, ug, vg)
        return out, dep
    else:
        c = min(max(int(round(cx)), 0), cols - 1)
        r = min(max(int(round(cy)), 0), rows - 1)
        cell = atlas[r * tile : (r + 1) * tile, c * tile : (c + 1) * tile]
        dcell = depth[r * tile : (r + 1) * tile, c * tile : (c + 1) * tile]
        return sample_grid(cell, ug, vg), sample_grid(dcell, ug, vg)


def img_bilinear(img: np.ndarray, u: float, v: float) -> np.ndarray:
    h, w = img.shape[:2]
    x = np.clip(u * (w - 1), 0.0, w - 1.0)
    y = np.clip(v * (h - 1), 0.0, h - 1.0)
    x0 = int(math.floor(x))
    y0 = int(math.floor(y))
    x1 = min(x0 + 1, w - 1)
    y1 = min(y0 + 1, h - 1)
    fx = x - x0
    fy = y - y0
    a = img[y0, x0] * (1 - fx) * (1 - fy) + img[y0, x1] * fx * (1 - fy)
    b = img[y1, x0] * (1 - fx) * fy + img[y1, x1] * fx * fy
    return a + b


def composite(rgba: np.ndarray, cutout: bool = True, bg: float = BG) -> np.ndarray:
    a = rgba[..., 3]
    rgb = rgba[..., :3]
    if cutout:
        mask = (a >= 0.5).astype(np.float32)[..., None]
        return rgb * mask + bg * (1.0 - mask)
    return rgb * a[..., None] + bg * (1.0 - a[..., None])


def save_rgb(img: np.ndarray, path: Path):
    arr = np.clip(img * 255.0 + 0.5, 0, 255).astype(np.uint8)
    Image.fromarray(arr, "RGB").save(path)


def save_rgba(img: np.ndarray, path: Path):
    arr = np.clip(img * 255.0 + 0.5, 0, 255).astype(np.uint8)
    Image.fromarray(arr, "RGBA").save(path)


def sheet(rows: list[list[np.ndarray]], path: Path, gap: int = 4):
    th, tw = rows[0][0].shape[:2]
    cols = len(rows[0])
    H = len(rows) * th + (len(rows) + 1) * gap
    W = cols * tw + (cols + 1) * gap
    out = np.full((H, W, 3), BG, dtype=np.float32)
    for r, row in enumerate(rows):
        for c, tile in enumerate(row):
            y = gap + r * (th + gap)
            x = gap + c * (tw + gap)
            out[y : y + th, x : x + tw] = tile
    save_rgb(out, path)


def render_against(mesh, view_dir, tile, ss=2):
    rgba, _ = render_mesh(mesh, view_dir, tile=tile, ss=ss)
    return composite(rgba, cutout=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dirs", type=int, default=128)
    ap.add_argument("--tile", type=int, default=256)
    ap.add_argument("--ss", type=int, default=2)
    ap.add_argument("--all", action="store_true", help="bake 64/128/256 at tile and 128 at tile/2, plus all sheets")
    args = ap.parse_args()
    CAPTURES.mkdir(parents=True, exist_ok=True)
    DATASETS.mkdir(parents=True, exist_ok=True)
    lod0 = build_tree(lod=0)
    lod2 = build_tree(lod=2)
    report = {
        "gate": "C7.A",
        "species": SPECIES_NAME,
        "species_index": SPECIES,
        "tint": TINT,
        "source_mesh": "LOD0 (3 crossed cards + trunk + horizontal canopy card)",
        "compare_far": "LOD2 (1 vertical card + horizontal canopy card)",
        "lighting": {"sun": SUN.tolist(), "ambient": AMBIENT, "sun_strength": SUN_STRENGTH},
        "ortho_half_extent": HALF,
        "runs": {},
        "files": [],
    }

    configs = [(args.dirs, args.tile)]
    if args.all:
        configs = [(64, args.tile), (128, args.tile), (256, args.tile), (128, max(args.tile // 2, 64))]

    baked = {}
    for dirs, tile in configs:
        print(f"baking dirs={dirs} tile={tile} ss={args.ss}", flush=True)
        t0 = time.time()
        atlas, depth, cols, rows, upper = bake_atlas(lod0, dirs, tile, ss=args.ss)
        secs = time.time() - t0
        key = (dirs, tile)
        baked[key] = (atlas, depth, cols, rows)
        W, H = cols * tile, rows * tile
        color_path = CAPTURES / f"c7_imposter_atlas_{dirs}_{tile}.png"
        depth_path = CAPTURES / f"c7_imposter_depth_{dirs}_{tile}.png"
        save_rgba(atlas, color_path)
        save_rgb(np.repeat(depth[..., None], 3, axis=2), CAPTURES / f"c7_imposter_depth_{dirs}_{tile}_preview.png")
        d16 = np.clip(depth * 65535.0 + 0.5, 0, 65535).astype(np.uint16)
        Image.fromarray(d16).save(depth_path)
        rgba_bytes = W * H * 4
        depth_bytes = W * H * 2
        report["runs"][f"{dirs}@{tile}"] = {
            "dirs": dirs,
            "cols": cols,
            "rows": rows,
            "tile": tile,
            "atlas_px": [W, H],
            "upper_hemisphere_cells": upper,
            "lower_hemisphere_cells": dirs - upper,
            "bake_seconds": round(secs, 2),
            "rgba_bytes": rgba_bytes,
            "bc7_bytes": W * H,
            "depth16_bytes": depth_bytes,
            "depth_bc4_bytes": W * H,
            "rgba_mb": round(rgba_bytes / 1e6, 2),
            "bc7_mb": round(W * H / 1e6, 2),
            "depth16_mb": round(depth_bytes / 1e6, 2),
            "files": [str(color_path.relative_to(ROOT)), str(depth_path.relative_to(ROOT))],
        }
        report["files"].extend([str(color_path.relative_to(ROOT)), str(depth_path.relative_to(ROOT))])

    primary = (args.dirs, args.tile) if not args.all else (128, args.tile)
    atlas, depth, cols, rows = baked[primary]
    tile = primary[1]

    # Primary comparison sheet: far card vs imposter (blend) vs LOD0 truth.
    angles = [
        (0, 18), (45, 18), (90, 18), (135, 18),
        (180, 18), (270, 18), (30, 65),
    ]
    rows_img = []
    for az, el in angles:
        d = sph_dir(az, el)
        far = render_against(lod2, d, tile, ss=2)
        truth = render_against(lod0, d, tile, ss=2)
        imp_rgba, _ = sample_imposter(atlas, depth, d, cols, rows, tile, blend=True)
        imp = composite(imp_rgba, cutout=True)
        rows_img.append([far, imp, truth])
    cmp_path = CAPTURES / f"c7_imposter_compare_{primary[0]}_{tile}.png"
    sheet(rows_img, cmp_path)
    report["files"].append(str(cmp_path.relative_to(ROOT)))

    # Nearest vs 4-cell blend at angles between cells.
    if args.all:
        rows_img = []
        for az, el in [(20, 22), (110, 30), (250, 12)]:
            d = sph_dir(az, el)
            truth = render_against(lod0, d, tile, ss=2)
            near, _ = sample_imposter(atlas, depth, d, cols, rows, tile, blend=False)
            blend, _ = sample_imposter(atlas, depth, d, cols, rows, tile, blend=True)
            rows_img.append([composite(near, True), composite(blend, True), truth])
        p = CAPTURES / f"c7_imposter_blend_{primary[0]}_{tile}.png"
        sheet(rows_img, p)
        report["files"].append(str(p.relative_to(ROOT)))

        # Same nearest-vs-blend check at 256 directions, to judge whether the
        # blend ghosting is a 128-layout problem or a general one.
        if (256, tile) in baked:
            a2, d2, c2, r2 = baked[(256, tile)]
            rows_256 = []
            for az, el in [(20, 22), (110, 30), (250, 12)]:
                d = sph_dir(az, el)
                truth = render_against(lod0, d, tile, ss=2)
                near, _ = sample_imposter(a2, d2, d, c2, r2, tile, blend=False)
                blend, _ = sample_imposter(a2, d2, d, c2, r2, tile, blend=True)
                rows_256.append([composite(near, True), composite(blend, True), truth])
            p = CAPTURES / f"c7_imposter_blend_256_{tile}.png"
            sheet(rows_256, p)
            report["files"].append(str(p.relative_to(ROOT)))

        # Direction-count compare at two angles.
        rows_img = []
        for az, el in [(45, 18), (135, 18)]:
            d = sph_dir(az, el)
            cols_row = []
            for dirs in (64, 128, 256):
                a2, d2, c2, r2 = baked[(dirs, tile)]
                rgba, _ = sample_imposter(a2, d2, d, c2, r2, tile, blend=True)
                cols_row.append(composite(rgba, True))
            cols_row.append(render_against(lod0, d, tile, ss=2))
            rows_img.append(cols_row)
        p = CAPTURES / f"c7_imposter_dirs_compare_{tile}.png"
        sheet(rows_img, p)
        report["files"].append(str(p.relative_to(ROOT)))

        # Resolution compare (tile 128 vs tile 256 for 128 dirs).
        if (128, tile // 2) in baked:
            rows_img = []
            for az, el in [(45, 18), (135, 18)]:
                d = sph_dir(az, el)
                a_lo, d_lo, c_lo, r_lo = baked[(128, tile // 2)]
                rgba_lo, _ = sample_imposter(a_lo, d_lo, d, c_lo, r_lo, tile // 2, blend=True)
                lo = composite(rgba_lo, True)
                lo = np.asarray(Image.fromarray(np.clip(lo * 255, 0, 255).astype(np.uint8)).resize((tile, tile), Image.BILINEAR)) / 255.0
                rgba_hi, _ = sample_imposter(atlas, depth, d, cols, rows, tile, blend=True)
                hi = composite(rgba_hi, True)
                rows_img.append([lo, hi, render_against(lod0, d, tile, ss=2)])
            p = CAPTURES / f"c7_imposter_res_compare_{tile}.png"
            sheet(rows_img, p)
            report["files"].append(str(p.relative_to(ROOT)))

        # Parallax test: nearest baked view, no-shift vs depth-shift.
        rows_img = []
        for az, el in [(20, 22), (110, 30)]:
            test = sph_dir(az, el)
            u, w = oct_forward(test)
            cx = ((u + 1) * 0.5) * cols - 0.5
            cy = ((w + 1) * 0.5) * rows - 0.5
            c = min(max(int(round(cx)), 0), cols - 1)
            r = min(max(int(round(cy)), 0), rows - 1)
            cell_dir = oct_inverse((c + 0.5) / cols * 2 - 1, (r + 0.5) / rows * 2 - 1)
            vdir, right, up = camera_basis(test)
            delta = np.asarray(cell_dir, dtype=np.float32) - vdir
            off = np.array([np.dot(delta, right), np.dot(delta, up)], dtype=np.float32)
            cell = atlas[r * tile : (r + 1) * tile, c * tile : (c + 1) * tile]
            dcell = depth[r * tile : (r + 1) * tile, c * tile : (c + 1) * tile]
            yy, xx = np.mgrid[0:tile, 0:tile].astype(np.float32)
            uvs = xx / (tile - 1.0)
            vvs = yy / (tile - 1.0)
            no_shift = sample_grid(cell, uvs, vvs)
            dep = sample_grid(dcell, uvs, vvs)
            depth_term = (0.5 - dep)
            su = np.clip(uvs - off[0] * depth_term * 1.4, 0.0, 1.0)
            sv = np.clip(vvs - off[1] * depth_term * 1.4, 0.0, 1.0)
            shifted = sample_grid(cell, su, sv)
            truth = render_against(lod0, test, tile, ss=2)
            rows_img.append([composite(no_shift, True), composite(shifted, True), truth])
        p = CAPTURES / f"c7_imposter_parallax_{primary[0]}_{tile}.png"
        sheet(rows_img, p)
        report["files"].append(str(p.relative_to(ROOT)))

    report["captures_dir"] = "viewer/captures"
    report["angles_compare"] = angles
    report["notes"] = (
        "Gate A spike only; no runtime code. The baker mirrors tree_mesh() from "
        "viewer/src/trees.rs (species 0, tint 6, LOD0 source; LOD2 far card). "
        "Lighting is an illustrative sun+ambient shared by atlas, card and truth; "
        "Gate C must reconcile with the game lighting."
    )
    json_path = DATASETS / "c7_imposter_spike.json"
    json_path.write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report["runs"], indent=2))
    print("wrote", json_path)


if __name__ == "__main__":
    main()
