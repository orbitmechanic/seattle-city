# C7 Gate A — octahedral-imposter baker spike (no runtime code)

Branch `canopy-c7-octaimposters` off `main` @ `bc61f40` (clean tree). This gate
is offline only: one baker under `tools/bake_octaimposter.py`, one species
(`douglas_fir`, tint 6), captures in `captures/c7_imposter_*`, metrics in
`datasets/seattle/c7_imposter_spike.json`. No `src/` change.

## What was baked

- **Source mesh**: the actual `tree_mesh()` geometry from
  `viewer/src/trees.rs` for species 0, tint 6, **LOD 0** (3 crossed tapered
  card planes, trunk box, horizontal canopy card), mirrored in the script with
  the same coordinates/vertex colors. The canonical tint is 6 of 12; the atlas
  is albedo/light colour only — the species × tint set is not re-baked.
- **Comparison mesh**: the current far tier, LOD 2 (one vertical card + one
  horizontal canopy card, no trunk).
- **Baker**: CPU orthographic rasteriser (2x2 supersampling, z-buffer, hard
  alpha; 22 triangles), shared illustrative sun + ambient for atlas, far card
  and LOD0 truth. Octahedral map with the **vertical pole = tree up**; the
  grid cell centres are inverse-octahedral directions; atlas is COLS x ROWS
  cells, each 256 px (or 128 px). A 16-bit depth atlas is baked too.
- **Atlas layout**: 64 = 8x8 (24 upper-hemisphere cells), 128 = 16x8
  (64 upper), 256 = 16x16 (112 upper). The lower hemisphere is baked but
  unused by ground cameras (~44-50 % waste).
- **Tint**: one canonical tint (6). Runtime applies the tint multiplier; the
  existing quantised shade hooks stay the single shade source.

## Honest quality verdict

**Reads volumetric:** compared with the current far card, the imposter is a
clear win. The far card is a single green plane face-on and a **thin bar**
edge-on (compare rows az 0 and 180 in `c7_imposter_compare_128_256.png`). The
imposter shows the three card planes + trunk + canopy card and tracks the LOD0
truth closely at the tested azimuths/elevations (0/45/90/135/180/270 deg at
18 deg elevation and 30/65 deg). The 45-135 deg rows read as a faceted tree
rather than a flat card; the top-down row shows the horizontal canopy card.

**Reads flat / limits:** the source tree is a faceted card tree, so the
imposter cannot read as a round foliage volume. Face-on it is still a
faceted silhouette with straight card edges; the trunk is a box; the
horizontal card is visible from above. The imposter is an honest far-LOD
projection of the card tree, not a foliage reconstruction.

**Alpha-cutout artifacts:** nearest-view sampling is crisp but pops between
views. The naive 4-view bilinear blend at 128 (16x8) and even at 256 (16x16)
**doubles/ghosts the silhouette** at mid-cell angles and darkens the ghost
fringe (`c7_imposter_blend_128_256.png`, `c7_imposter_blend_256_256.png`).
The 64 layout is worse. The ghosting is from blending different silhouettes
through a hard alpha-test; increasing directions reduces but does not remove
it. Nearest view + a short crossfade, or a silhouette-aware blend, is needed;
the naive 4-view blend is **not** acceptable as the runtime rule.

**Lighting:** the blended imposter is slightly darker than the LOD0 truth
(same cell-neighbour lighting, plus ghost fringes). The bake lighting is an
illustrative sun+ambient shared with the comparison; Gate C must reconcile
the imposter with the card tier's real shading (quantised shade hooks).

**Depth-shift parallax:** the depth-shift test (`c7_imposter_parallax_128_256.png`)
splits/ghosts the silhouette and creates holes at the card edges; the depth
atlas also adds ~50 % memory. At 256 directions the view change per cell is
small enough that the view blend/nearest already covers it. **No-go** for
Gate B; bake and ship the colour atlas only. Keep the depth baker in the tool
for a future decision.

## Memory (colour RGBA8 / BC7; depth 16-bit / BC4), per species

| Config | Atlas px | Upper cells | RGBA8 | BC7 | Depth16 | BC4 | 6 species BC7+BC4 |
|---|---:|---:|---:|---:|---:|---:|---:|
| 64 @ 256 | 2048x2048 | 24/64 | 16.78 MB | 4.19 MB | 8.39 MB | 4.19 MB | 50.3 MB |
| 128 @ 256 (16x8) | 4096x2048 | 64/128 | 33.55 MB | 8.39 MB | 16.78 MB | 8.39 MB | 100.7 MB |
| 256 @ 256 (16x16) | 4096x4096 | 112/256 | 67.11 MB | 16.78 MB | 33.55 MB | 16.78 MB | 201.3 MB |
| 128 @ 128 | 2048x1024 | 64/128 | 8.39 MB | 2.10 MB | 4.19 MB | 2.10 MB | 25.2 MB |

(Depth is dropped by the no-go, so the recommended colour-only budget is half
the last column. A hemisphere crop would roughly halve all rows again; the
full octahedron is baked for simplicity in Gate A.)

## Recommendations / go-no-go

| Decision | Recommendation |
|---|---|
| Direction count | **256 (16x16)** as the Gate-B target: the 128 16x8 blend still ghosts severely; 64 is not viable for blending. If the runtime uses nearest+crossfade instead of a 4-view blend, 128 (16x8) is a fallback; 64 no. |
| Atlas resolution | **128x128 tiles** at 256 directions (2048²): the 128 tile upscaled is soft but the tree is still 2.7x its 43 px far-tier on-screen height; 256 tiles only if memory allows (4x). |
| Depth-shift parallax | **No-go.** Splits/ghosts, +50 % memory; leave the depth atlas out of Gate B. |
| Runtime blend | Naive 4-view blend is conditionally **no**; use 256 directions + nearest/silhouette-aware blend (or a short crossfade). |
| Final swap threshold | Current far boundary is 180 m; at 1440x900, 70 deg vFOV, a 12 m tree is **43 px** tall there (12 * 450/tan 35 / 180). Swap to imposter at **≤43 px** (hysteresis back to mid at ~47 px, `LOD_TICK_SECS` 0.3). Note: this checkout's `trees.rs` uses distance LOD (`LOD_NEAR_M` 80, `LOD_MID_M` 180), not `lod_for_footprint`/`LOD_*_PX`; Gate B must either add the pixel metric or map the distance boundary explicitly — do not rename it silently. |
| Overall | **Go** to Gate B with 256 dirs / 16x16, 128 px tiles, colour-only atlas, nearest/silhouette-aware blend; no depth parallax. The far-card replacement is a clear visual win; the blend ghosting and lighting continuity are the two risks for Gate B/C. |

## Captures (viewer/captures/)

- `c7_imposter_compare_128_256.png` — rows: angles; columns: far card, imposter (128, 16x8, 4-view blend), LOD0 truth. 1440-scale tiles 256.
- `c7_imposter_blend_128_256.png` / `c7_imposter_blend_256_256.png` — nearest vs blend vs truth at mid-cell angles; shows the ghosting.
- `c7_imposter_dirs_compare_256.png` — 64 / 128 / 256 (all 4-view blend) vs truth, two angles.
- `c7_imposter_res_compare_256.png` — 128 px tiles vs 256 px tiles (128 dirs) vs truth.
- `c7_imposter_parallax_128_256.png` — nearest no-shift vs depth-shift vs truth; the no-go evidence.
- `c7_imposter_atlas_{64,128,256}_{256,128}.png`, `c7_imposter_depth_*` — baked atlases and 16-bit depth atlases; previews too.

## Caveats

- Only species 0 is baked; the other 5 species and 12 tints are Gate B.
- The comparison lighting is illustrative and shared; it is not the game's
  sun/sky/cloud-shadow pipeline. Gate C owns the brightness continuity.
- The current tree ladder is distance-based; the footprint-pixel threshold is
  a Gate-B implementation item, not present in this checkout.
- The LOD2 far card is the comparison baseline; the imposter is baked from
  LOD0, which is why it carries the trunk and three planes the far card lacks.
