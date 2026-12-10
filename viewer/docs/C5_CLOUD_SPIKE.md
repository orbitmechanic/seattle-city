# C5 spike — projected world-space cloud shadows

Read-only decision package. No runtime code changed, no assets regenerated, no
tag. Branch `canopy-c5-spike` off `seattle-c4`; only this document is committed.

Startup: HEAD `15a12086f3580b39852375d92dc048c669aea035`; `seattle-c4`
annotated tag `492cdda0d161e7e36eeecfbb20bd15457149a54e` → commit `15a1208`;
upstream `origin/canopy-c5-spike`; three pre-existing untracked captures left
untouched.

C4 rot check: C4 added the additive night emissive on the canopy
(`viewer/src/tree_canopy.rs:501-552`) and flipped footprint LOD
(`viewer/src/trees.rs:337`). The weather fields, cloud decks, city material,
terrain/road materials and the StandardMaterial consumers cited below are
unchanged. The canopy is still `StandardMaterial` (no cloud-shadow hook); the
new emissive does not alter the mechanism options.

## 1. Mechanism options

### (a) World-space coverage texture + material extension — recommended

A small R8 (or RG8) texture covers a world-square (e.g. 12 km) in world XZ.
The field is generated from the same low-deck FBM/threshold as
`assets/shaders/clouds.wesl:30-53` and advected by the same wind
(`viewer/src/weather.rs:800-806`). A shared
`ExtendedMaterial<StandardMaterial, CloudShadowExtension>` samples it and sets:

```
pbr_input.directional_shadow_factor *= 1.0 - 0.75 * shadow;
pbr_input.diffuse_occlusion       *= 1.0 - 0.25 * shadow;
```

before `apply_pbr_lighting`. Bevy exposes exactly those two per-fragment
multipliers: `directional_shadow_factor` scales directional lights before
cascade/contact shadows (`bevy_pbr-0.20.1/src/render/pbr_types.wesl:123`,
`bevy_pbr-0.20.1/src/render/pbr_functions.wesl:604`); `diffuse_occlusion`
multiplies ambient/environment indirect
(`bevy_pbr-0.20.1/src/render/pbr_functions.wesl:710,741,755`).

Touches:
- City facades/roofs/ground already use a custom extension
  `CityMaterial = ExtendedMaterial<StandardMaterial, BlockExtension>`
  (`viewer/src/city_material.rs:116-122`) with a `pbr_input` and
  `apply_pbr_lighting` (`viewer/assets/shaders/city_block.wesl:136,254`). Add
  the texture/uniform bindings to `BlockExtension` and apply before line 254.
- Canopy columns are `StandardMaterial` (`viewer/src/tree_canopy.rs:475-482`,
  `:672-678`), including the 268 quantised bake handles. Convert the material
  type to the shared extension; debug views restore handles, so the
  `TreeCanopyAssets` and `CanopyColumn.base_material` types change with it.
- Near-field trees share one `StandardMaterial`
  (`viewer/src/trees.rs:300-306`; vertex colours at `:351-373`). One conversion.
- Terrain/water/roads are `StandardMaterial` (`viewer/src/geology.rs:352-383`).
  Terrain and roads convert; water is `unlit: true` (`:359-366`) and is out of
  the first slice.
- Storefronts (`viewer/src/storefronts.rs:267-299`,
  `viewer/src/storefront.rs:290-299`), street furniture
  (`viewer/src/street_furniture.rs:161-190`), people/pedestrians/traffic
  (`viewer/src/people.rs:278-295`, `viewer/src/pedestrians.rs:438-442`,
  `viewer/src/traffic_seattle.rs:181-185`) and landmark props
  (`viewer/src/landmarks.rs:932-951`) are many independent StandardMaterials.
  Convert them later; the first slice leaves them unshadowed.

Native/web: a 2D texture + sampler is WebGL2-safe; the project already ships
custom WESL materials and a `webgl2` feature (`viewer/Cargo.toml:23-29`). The
city shader already carries a large texture set, so one more R8 binding is a
small change. Draw calls are unchanged; only per-fragment shading changes.

Effort: **8–11 engineer-days** for the full consumer list including tests,
captures and the paired gauntlet (~40% overhead). First slice (city + canopy +
terrain/roads + near trees) is **4–5 days**.

### (b) Shared WESL noise function in every lit material

No texture: add a shared `cloud_shadow(world_xz)` FBM and the same two
multipliers to every converted material. Consistency is easiest (same field,
no filtering), but every fragment pays 3-octave FBM. The deck already pays this
for a few large discs (`viewer/assets/shaders/clouds.wesl:30-53`); applying it
to the full 1440p lit surface is a different budget (finding 4). Touches the
same material list as (a), with no texture/uniform plumbing. Native/web: WESL
compiles, but WebGL2 fragment cost is the risk. Effort **8–11 days**, **high**
perf risk.

### (c) Screen-space projected pass / new render node

A new render-graph node after the main pass, reconstructing world position from
depth and multiplying the final colour by a projected coverage texture. No
material conversion; all surfaces receive it. But the main colour already
contains emissive windows (`viewer/assets/shaders/city_block.wesl:242`,
`viewer/src/facade.rs:384-398`), so a final-colour multiply dims the window
carpet — the opposite of the desired "carpet reads brighter under shadow."
Separating direct/ambient from emissive needs a G-buffer/deferred path; the
project uses forward rendering (no deferred setup in `viewer/src/main.rs`).
Bevy 0.20 custom render nodes are feasible natively, but WebGL2 parity and
depth sampling add risk. Effort **9–13 days**, **high** risk; not recommended
as the production path. Could still be a debug overlay.

## 2. Consistency contract — deck vs shadow

The visible deck is four camera-following discs
(`viewer/src/weather.rs:640-668`, overcast low deck `:697-719`), moved to the
camera every frame (`:781-789`), and marked `NotShadowCaster`
(`viewer/src/weather.rs:690-693,718`) — that is why they do not already cast
the shadow being added. The fragment samples
`p = world_position.xz / scale + wind_offset` and thresholds an FBM
(`viewer/assets/shaders/clouds.wesl:45-53`). Because the disc moves with the
camera, the visible pattern is **camera-relative**, not world-fixed. A
world-fixed shadow field will therefore diverge from the deck as the camera
moves; a camera-relative shadow would slide over the ground, which is wrong.

Prerequisite: anchor the deck world-fixed. The discs are 13–27 km
(`viewer/src/weather.rs:640-668,697-719`), enough to cover the 12 km world. Snap
the disc transform to a coarse grid (e.g. 2–4 km) and add the snap offset into
the shader domain so `p` remains world-space; the disc still covers the view,
and the pattern no longer slides with the camera. This is a small
`update_clouds` change, not a render-path change.

Shadow field: use the dominant low overcast deck (scale 420, altitude 360;
`viewer/src/weather.rs:697-719`) and the same `scale`, `wind_offset`, time,
cover and threshold as the deck shader. Store either the deck `n` or
`smoothstep(threshold - w, threshold + w, n)`; use a slightly wider penumbra
than the deck alpha. The deck alpha threshold is
`0.80 - cover * 0.65` with a 0.16 soft edge
(`viewer/assets/shaders/clouds.wesl:49-53`).

Tolerance: a shadow centre within **~1 cloud cell (100–300 m)** of the deck
cell is acceptable; a shadow under a visibly bright hole is not. Parallax
between the 360 m deck and the ground is expected and can be ignored for a
soft overcast look. The higher decks are thin and can be ignored in the first
slice.

Beam coherence: `weather.holes` gates the sun shafts
(`viewer/src/weather.rs:146-148,999-1032`) and the hole field is a separate
seeded azimuth/radius set (`:999-1006`), not the deck FBM. A shaft can stand in
a shadow or a shadow can cover a shaft's landing. Fix in the full milestone by
sampling the same coverage at the beam landing and multiplying the beam
strength, or by driving both from one field; budget +0.5–1 day.

## 3. Sun / ambient attenuation split

Sun path:
- `DirectionalLight.illuminance` is set in `viewer/src/environment.rs:460`
  (native) / `:437` (web single-fixture), already multiplied by
  `sun_attenuation = overcast_direct_factor(cover, storm)`
  (`viewer/src/environment.rs:421`, `viewer/src/city_rhythm.rs:238-240`).
- The only per-fragment direct-light multiplier is
  `PbrInput.directional_shadow_factor`
  (`bevy_pbr-0.20.1/src/render/pbr_types.wesl:123`,
  `bevy_pbr-0.20.1/src/render/pbr_functions.wesl:604`).

Ambient path:
- `AmbientLight.brightness` is set in `viewer/src/environment.rs:411-415`;
  cloud cover already raises it (`+3200*cover`).
- Night ground fill is the 24-point pool in `viewer/src/night_ambient.rs:14-17,
  51-65, 81-107`, active only at night.
- Per-fragment ambient/environment indirect is multiplied by
  `PbrInput.diffuse_occlusion`
  (`bevy_pbr-0.20.1/src/render/pbr_functions.wesl:710,741,755`).

Proposed model: let `s` be the local coverage/opacity 0..1 from the texture.
Apply `directional_shadow_factor *= 1 - 0.75*s` and
`diffuse_occlusion *= 1 - 0.25*s`. Do **not** re-apply the global overcast
factor; the local term is relative to the remaining sun. Under full overcast
the sun is already ~2–4% (`city_rhythm.rs:238-240`), so the visible dapple is
mostly the ambient 0.75 term; under a clear/fair sky with a passing cloud the
sun term is the strong part. This matches "sun much more than ambient" without
double-darkening.

## 4. Consumer cost accounting (Vega 8, 1440×900, C4 budget ~50–60 ms)

- Texture sample + two multiplies per fragment: ~1.3M fragments; **0.1–0.4 ms**
  on the Vega 8, comfortably inside the A/B noise band (~0.5 fps).
- Coverage texture update: 256² R8 = 65k texels. A GPU pass is <0.1 ms; a CPU
  FBM rewrite at 10–20 Hz is ~0.5–2 ms per update (0.05–0.2 ms/frame
  amortised). 512² doubles that; 128² halves it. Start at 256² / 10–15 Hz.
- Noise-function variant: 3-octave FBM per fragment (12 hash/sin operations)
  over the full lit surface; **~1–4 ms** extra, plausibly 3–6 ms with the city
  shader's existing texture work. That is 2–10% of the frame and likely
  outside the paired noise band. Fallback: reduce octaves or use the texture.
- Screen-space final-colour pass: ~0.3–0.8 ms, but dims emissive windows
  (correctness failure) and cannot separate sun/ambient without a G-buffer.

The texture variant is the one most likely to stay within the gauntlet's
self-derived noise; the noise variant is the one most likely to miss it. If the
texture variant still spikes, fall back to a 128² / 10 Hz texture and,
secondarily, city-only shadows plus a global sun dim for the unconverted
consumers.

## 5. Interaction with existing systems

- **Sun beams / shafts.** `weather.holes` drives the beam strength
  (`viewer/src/weather.rs:146-148,1016-1032`); the hole positions are a separate
  seeded field (`:999-1006`). A shadow can contradict a beam. Fix by sampling
  the coverage at the beam landing and scaling the beam, or by making both use
  one field. Named conflict; +0.5–1 day.
- **Night ambient pool.** No sun at night; gate the shadow term by
  `env.daylight`/sun altitude. The point pool (`viewer/src/night_ambient.rs:
  51-65,81-107`) should be unaffected. No conflict if gated.
- **Lightning.** `weather.flash` (`viewer/src/weather.rs:456-467`) adds to sky
  and ambient (`viewer/src/environment.rs:354,415`) and the cloud colour
  (`viewer/assets/shaders/clouds.wesl:74`). Do not multiply the flash term by
  the cloud shadow; apply `diffuse_occlusion` to the base ambient only, or
  reduce shadow strength during a flash.
- **C4 additive glow.** `additive_emissive` is night-gated
  (`viewer/src/tree_canopy.rs:501-510,550-552`), so daytime cloud shadows do
  not touch it. If overcast should dim the city glow, scale the additive by
  `1 - 0.2*cover` at night; the visible deck already takes an amber city cast
  (`viewer/src/weather.rs:772-776`). Optional, not required.
- **Window emissive.** Facade lit windows are emissive StandardMaterials
  (`viewer/src/facade.rs:384-398`) and the city shader writes emissive into
  `pbr_input.material.emissive` (`viewer/assets/shaders/city_block.wesl:242`).
  Direct-light-only attenuation leaves them unchanged, so the carpet reads
  brighter under a shadow. This is the main reason to reject the final-colour
  screen-space multiply.
- **Water.** `viewer/src/geology.rs:359-366` is `unlit: true`; no cloud shadow
  unless converted. Leave out of the first slice; the lake already reads as a
  sky mirror.
- **Sky/horizon.** The horizon ring is `unlit: true`
  (`viewer/src/horizon.rs:151-156`); exclude.

## 6. Web build

The web build pins WebGL2 (`viewer/Cargo.toml:23-29`) and already ships custom
WESL materials (`viewer/src/city_material.rs:116-122`,
`viewer/src/weather.rs:670-676`). A 2D R8 texture + sampler is WebGL2-safe; the
coverage update as a small render-to-texture pass is also WebGL2-safe. No
compute, storage textures, or 3D textures. The existing WebGL2 constraint on
the `VisibilityRange` uniform array (`viewer/src/city_material.rs:315-318`) is
a reminder to keep the new bindings simple and test the web path early. A new
render node with depth sampling is the least certain on WebGL2; avoid it for
the first slice.

## 7. Effort + risk verdict

**Variant (a), world-space coverage texture + shared material extension.**

- Total: **8–11 engineer-days** for the full consumer list including the
  coverage field, deck world-fixing, extension, conversions, tests, paired
  A/B/A/B, captures and the gauntlet (~40% overhead). First slice:
  **4–5 days**.
- Risk: **medium**. Top risk is the breadth of the StandardMaterial →
  extension conversion (canopy dynamic handles, debug/neutral switches, city
  custom shader, terrain/roads) and keeping draw calls/material handles flat.
  Second risk is the deck world-fixing change (visible deck stops sliding with
  the camera).
- (b) shared WESL noise: same breadth, **high** risk, top risk Vega 8
  per-fragment FBM; 8–11 days.
- (c) screen-space pass: **high** risk, top risk emissive/ambient separation
  and WebGL2 render-graph parity; 9–13 days.

## Recommended first slice

1. Add a 256² R8 world-space coverage texture over a 12 km square, generated
   from the low-deck FBM/threshold and wind. Anchor the low deck world-fixed
   (snap grid + domain offset).
2. Add the shared `CloudShadowExtension` with the two PbrInput multipliers and
   wire it into `CityMaterial`, the canopy (including the 268 cached handles),
   near-field trees, terrain and roads. Leave storefronts, furniture, people,
   traffic, landmarks and water for the follow-up.
3. Add `CLOUD_SHADOWS_OFF=1` and an F3/debug view of the coverage texture.
4. Evidence: one Ballard aerial day pair (off/on) and one V2-slope day pair,
   1440×900 forced; paired A/B/A/B vs C4 at the existing poses; a texture-update
   frame-time trace. Visible result: drifting shadow patches over the city and
   canopy, day-only, with no night change.
5. Stop for evaluation before the beam-coherence pass and the long tail of
   StandardMaterial consumers.

## Open questions for evaluation

- Is the target look the **overcast dapple** (mostly ambient ×0.75) or direct
  sun shadows on clear/fair days (sun ×0.25)? The split changes the first
  slice's tuning.
- Do we accept the world-fixed deck anchor (the visible deck no longer slides
  with the camera) as the price of consistent shadows?
- Is city + canopy + terrain/roads + near trees enough for milestone 1, or must
  storefronts/people/furniture be in the first visible result?
- Drive the C2 sun shafts from the same coverage (extra 0.5–1 day) or accept
  approximate coherence in the first slice?
- 128² vs 256² vs 512² and 10 vs 20 Hz — measure the update cost on the Vega 8
  in the first slice rather than locking it now.
