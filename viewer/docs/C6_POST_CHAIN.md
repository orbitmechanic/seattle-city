# C6 post-chain: water reflections, tone softening, night polish

Branch `canopy-c6` off `canopy-c5` @ `f10bd93` (C5 untagged; sunbreak arc
reverted). Gate A is audit-only: no runtime change.

## Held state (verified before starting)

- `HEAD f10bd93`, branch `canopy-c5`, tags `seattle-c1..c4`, no `seattle-c5`.
- Working tree clean except the three pre-existing untracked captures and
  `viewer/captures/x`.
- `cargo test --release`: 209 passed, 0 failed.

## Pipeline inventory (honest)

- **Forward, not deferred.** `Camera3d::default()` is spawned with no
  `DefaultOpaqueRendererMethod` switch and no `DeferredPrepass` /
  `NormalPrepass`. The tree has no G-buffer to march.
- **Post chain** (`src/main.rs`, camera bundle): `DistanceFog` linear
  5,500-34,000 m; `Tonemapping::TonyMcMapface`; `Bloom` `NATURAL` with
  intensity 0.16; Gaussian `DepthOfField` focal 180 m (native, non-capture).
  DOF is omitted on wasm and for the `capture_mode` env list. **Debt:** the
  list does not include `CANOPY_GAUNTLET`, so the C6 baseline captures carry
  the adapted DOF. Not changed in Gate A.
- **Water** (`src/geology.rs`, "S2 water"): one `Mesh` parsed from
  `assets/terrain/seattle_water.bin`, 15,556 vertices, y 0-224 m (Elliott Bay
  at sea level, Lake Union/Washington near 5 m, small higher water in the
  DEM). `StandardMaterial { base_color: 0.055/0.18/0.26, unlit: true,
  cull_mode: None }`. One draw, no texture, no reflection, no normal map.
- Night ambience: `night_ambient.rs` point-fill pool; storefront/window
  emission in `storefront*.rs` / `facade.rs`.

## Is SSR feasible? No, not as C6

True screen-space reflection needs depth + normals (and ideally roughness)
per pixel. This tree is forward-only with no normal prepass. Adding a
depth+normal prepass and a full-screen ray march is a new pipeline with its
own cost, mismatched against a **flat** water surface. Calling a lesser
screen-space trick "SSR" would be false; we are not doing that.

## Chosen technique: (b) planar / water-plane reflection

A mirror camera renders the scene from the reflected main-camera pose into a
half-resolution colour target; a water extension samples that target in screen
space, mixes it with the existing base colour and a Fresnel/roughness term, and
keeps the fog/tonemap path. The water plane is the **local water level** under
the camera (sea level at the bay, ~5 m at Lake Union/Washington); the DEM
height at a wet camera cell supplies it. The mesh is one surface with several
levels, so far water bodies on a different level are approximated by the
local plane. That is an accepted, named limitation.

Layer split: water on `RenderLayers` layer 1; the main camera sees 0+1; the
mirror camera sees 0 only, so it never renders the water it will shade. The
mirror camera's near plane sits at the water plane, catching only the
above-water city/sky.

**Off state:** `WATER_REFLECT_OFF=1` at startup takes the exact current path -
the same `StandardMaterial` handle and no mirror camera/target/pass. The
off-state adds no work. HUD/F3 row reports `WATER reflect on|off`. Default is
on (the feature); the kill switch is the launch-time escape hatch.

**Budget/risk:** the mirror renders the visible city a second time at half
resolution. If that blows the frame budget at the Gate-B poses, Gate B fails
honestly and we stop at the gate; no silent quality downgrade without a named
verdict.

## Baseline evidence (Gate A)

All 1440x900, window verified per shot, current C5 tree:

| Capture | Pose / weather / clock |
|---|---|
| `c6_baseline_ballard_day.png` | Ballard aerial, clear, 12:00 |
| `c6_baseline_beacon_night.png` | Beacon, clear, 22:00 |
| `c6_baseline_dusk.png` | Seam dusk, 19:15 |
| `c6_baseline_wallingford_slope.png` | V2/Wallingford slope, fair |

Honest verdict: the water is a flat blue plane with no reflection; the clear
day is a hard, saturated look; Beacon night highlights are bright but not yet
measured for clipping (Gate D). These are baselines, not verdicts on C6.

## Baseline paired perf (same session, `CANOPY_GAUNTLET=pair`)

| Measure | C4 A1 | C4 A2 | C5 B1 | C5 B2 | C5-C4 |
|---|---:|---:|---:|---:|---:|
| ballard day | 19.0 | 19.0 | 16.7 | 16.9 | **-2.2** |
| ballard night | 18.0 | 17.9 | 15.9 | 15.8 | **-2.1** |
| wallingford day | 16.8 | 16.8 | 15.5 | 15.5 | **-1.3** |
| wallingford night | 16.1 | 16.3 | 14.9 | 14.8 | **-1.35** |

The within-binary spread is 0.0-0.2 fps; the C5-C4 gap is 1.3-2.2 fps and
consistent at every measure. That gap is the standing baseline, not a C6
regression: the C5 dormant cloud-shadow material extension is still a real
cost on this host even with the coverage sample gated off. C6 must be measured
against C4 and must not widen this beyond the historical spread.
(`datasets/seattle/c6_baseline.json`.)

## Gate B plan (if this verdict is approved)

1. Add `WaterReflectionPlugin` (native only): mirror camera + half-res target,
   layer split, off switch, HUD row.
2. Replace the water material with an `ExtendedMaterial<StandardMaterial, _>`
   water shader; sample the reflection in screen space, Fresnel/roughness mix,
   keep fog/tonemap.
3. Capture bay + lake, day/dusk/night, on/off; verdict on "skyline smear reads
   as reflection" and tune before advancing.
4. Paired A/B of the on/off path; if the second scene view blows the budget,
   write the failure and stop.

## Deferred debt

- Gauntlet frames currently include the adapted DOF (capture-mode list does not
  name `CANOPY_GAUNTLET`). Fix only with a dedicated gate if the evidence
  frames need a DOF-free reference.
- Multiple water levels: one local reflection plane; far lakes approximate.
- Water has no ripple normal map; the reflection will read as a smooth mirror
  unless the shader adds a small distortion term.

## Gate B — water reflection first light (implemented, held)

**What shipped.** `water_reflection.rs` + `water_reflection.wesl`. The S2 water
is hidden and replaced by a layer-1 overlay using an
`ExtendedMaterial<StandardMaterial, WaterExtension>`; a mirror camera on layer
0 renders the city/sky into a 1/4-window target (360x225 at 1440x900) from the
reflected main-camera pose, with the near plane at the local water level
(0 in the bay, ~5 at Lake Union). The water samples that target in screen space
with a small ripple offset, mixes by Fresnel, and keeps the StandardMaterial
fog/tonemap path. The mirror refreshes every 8th frame; far 4,000 m. HUD:
`WATER reflect on (planar)`.

**Off state.** `WATER_REFLECT_OFF=1` inserts a disabled resource and returns:
no mirror camera, no target, no overlay, no layer change, no pass. The original
`StandardMaterial` water is the exact C5 path. The off measures are 20.2 / 19.7
fps at the bay/lake day poses, with p99 67 / 65 ms.

**Visual verdict (honest).**
- Bay day (`c6_water_bay_day_on/off`): the skyline is legible in the water as
  inverted vertical shapes; the city reflection reads as water, not chrome or
  mud. The water is pale/sky-mirrored; the off frame is the old dark blue.
  **Pass, with the skyline sitting at the left edge of this pose.**
- Bay night: the city lights smear into the water; the strongest, most
  convincing frame. **Pass.**
- Lake day/night: the shoreline and trees reflect; no skyline is visible and the
  effect is weaker than the bay. **Weak pass**; the lake pose is a shoreline
  reflection, not a skyline shot.
- Dusk: between the two; see the pair.

**Perf (same binary, sequential on/off; 5 s measures).**

| Pose | on fps | off fps | on p99 | off p99 |
|---|---:|---:|---:|---:|
| bay day | 18.1 | 20.2 | 101 ms | 67 ms |
| lake day | 17.7 | 19.7 | 94 ms | 65 ms |

The average delta is **-2.1 / -2.0 fps**, at the top of the historical C4-C5
spread (1.3-2.2). The p99 adds **+34 / +29 ms** every 8th frame: a periodic
mirror hitch. The untuned half-res every-frame mirror was `-6.1 fps` at both
poses (13.5/12.9 vs 19.6/19.0) and was rejected.

**Named debt.** The p99 hitch is real; the mirror is a second scene view. If
the 30 ms spike is unacceptable, the fallback is material-only (no mirror) or
stop the lane. Do not hide the hitch in the average.

**Decision.** Gate B is implemented and legible at the bay, weak at the lake,
with a named p99 debt. Hold for human review before C6.C; no C/D/E changes in
this checkpoint. Raw numbers: `datasets/seattle/c6_water_ab.json`.

## Gate B.1 — mirror tuning result (failed; water lane closed)

The accepted reflection could not be brought into the success envelope.

| Shape | Bay on/off fps | Lake on/off fps | Bay on/off p99 | Lake on/off p99 |
|---|---:|---:|---:|---:|
| half-res every frame | 13.5 / 19.6 | 12.9 / 19.0 | 83.8 / 77.7 | 88.5 / 63.0 |
| quarter every 8 | 18.1 / 20.2 | 17.7 / 19.7 | 101 / 67 | 94 / 65 |
| quarter every 4 | 16.2 / — | 16.0 / — | 98 / — | 105 / — |
| three bands | 10.5 / 21.0 | 9.4 / 19.9 | 106 / 58 | 124 / 72 |
| material-only sheen | 19.9 / 23.3 | 19.1 / 21.3 | 64.7 / 58.7 | 63.7 / 71.3 |

The band split was worse: the sub-view camera carries more overhead than the
full mirror on this host. The coverage gate works (overland is zero; the 5%
ray-plane probe is honest), but the bay/lake are exactly where the mirror is
needed. The material-only sheen fixed the p99 but its full-PBR fill costs
2-3 fps average, which fails the same framerate protection.

**Decision: the mirror is reverted; the material-only sheen is not shipped; the
C5 plain water remains.** The water lane is closed at B.1. The 12
`c6_b1_sheen_*` captures are the tested reduction, not a shipped feature.
Raw numbers: `datasets/seattle/c6_water_b1.json`. C6.C may proceed without a
water change only after the human accepts this B.1 result; B.2 (C5 dorm repair)
is the next checkpoint.

## Gate B.2 — C5 dorm-cost repair (blocked, not claimed)

The C5 closing report's "dormant path costs zero" claim is wrong on this host.
The baseline A/B measured C5 at -1.3 to -2.2 fps vs C4 at all four poses with
`CLOUD_SHADOWS` off. The mechanism is the `ExtendedMaterial<StandardMaterial,
CloudShadowMaterial>` wrapper on the consumers: `params.w=0` skips the coverage
sample, but the custom fragment pipeline and extension bind group remain.

The repair candidate is a material-level shader early-out:
`CloudShadowExtension::fragment_shader()` returns `ShaderRef::Default` when
`CLOUD_SHADOWS` is off, so the consumer pipeline uses the base StandardMaterial
fragment; `CLOUD_SHADOWS=1` keeps `shaders/cloud_shadow.wesl`. It compiles and
the 209 tests pass, but it was **not committed**: the same-session A/B at
18:43-18:52 hit host stalls (A1 ballard_night 8.7 fps / p99 250 ms; B2 all
5-6 fps / p99 250 ms; A2 wallingford 13.6/13.8 vs A1 17.0/14.7). The numbers
cannot separate the repair from the host. No C4-exact plain-material rewrite was
done; no CLOUD_SHADOWS=1 capture was taken.

**Status: blocked.** Re-run the repair A/B on a cool host; then determine
whether the shader early-out is enough or the plain material path is required.
`datasets/seattle/c6_dorm_repair.json` records the stalled attempt honestly.
