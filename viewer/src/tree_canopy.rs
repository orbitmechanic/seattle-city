//! Chlorophyll-inspired far-canopy voxel proxies for Seattle (C1).
//!
//! Real streamed trees stop at `UNLOAD_M` (1050 m); beyond that the PNW
//! residential hillsides would go bald. This module keeps the far ring covered
//! without per-tree entities:
//!
//! - `scripts/tree_canopy_build.py` precomputes `seattle_canopy.bin`: 140 m
//!   tiles, 16 x 16 columns (8.75 m cells), tallest-tree height + species per
//!   occupied cell, plus the CANO v2 per-tile `sky_ao` and `glow` bytes. The
//!   runtime decodes that file ONCE at startup and never re-reads the tree
//!   dataset or re-aggregates per frame.
//! - A camera sliding window owns the annulus `[RING_MIN_M, RING_MAX_M]`.
//!   Columns are one instanced cuboid (one shared mesh, one material per
//!   species): static, no cards, no wind, no shadow casting, no emissive.
//! - A hard `COLUMN_CAP` bounds live columns. On cap pressure the farthest
//!   tile is dropped (and logged), never a silent skip.
//! - Evictions go through a bounded despawn queue, so a supersonic pose jump
//!   cannot stall the frame or leak entities.
//! - `TREES_PROXY_OFF=1`, `TREES_OFF=1` and `Trees.disabled` all disable the
//!   proxies; the stationing-panel checkbox toggles the same state live.

use std::collections::{HashMap, VecDeque};
use std::path::Path;

use bevy::color::LinearRgba;
use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use bevy::time::Real;

use crate::camera::FlyCamera;
use crate::citypack::STREAM_WORLD_OFFSET;
use crate::cloud_shadow::{
    CloudCoverage, CloudShadowExtension, CloudShadowMaterial, shadow_extension, shadow_material,
};
use crate::environment::Environment;
use crate::geology::{Geology, s2_enabled};
use crate::trees::Trees;

pub const TILE_M: f32 = 140.0;
/// Inner edge of the proxy ring: real streamed trees own everything inside.
pub const RING_MIN_M: f32 = 1080.0;
/// Outer edge: beyond the far ring the horizon terrain carries the view.
pub const RING_MAX_M: f32 = 6000.0;
/// Tolerance used when testing the outer edge of the ring (half a tile).
pub const RING_PAD_M: f32 = TILE_M * 0.5;
/// Hard cap on live columns across all resident tiles.
pub const COLUMN_CAP: usize = 24_000;
pub const TILE_COLS: usize = 16;
pub const CELL_M: f32 = TILE_M / TILE_COLS as f32;
const TILE_CM: i64 = 14_000;
const HEADER_BYTES: usize = 24;
const COLUMN_STRIDE: usize = 5;
const TILE_BYTES_V1: usize = 16;
const TILE_BYTES_V2: usize = 18;
/// v1-equivalent shading for a tile without baked channels.
pub const NEUTRAL_SHADE: (u8, u8) = (255, 255);
const CANOPY_PATH: &str = "assets/datasets/seattle_canopy.bin";
const DESPAWN_PER_FRAME: usize = 512;
/// Admission burst while the cap has headroom. C1 shipped one tile per frame;
/// the Mach-2 gauntlet measured a 15.5 s bare-band recovery, so a moving camera
/// may now admit up to three while the live count still fits under the cap. At
/// the cap the old single-admission/farthest-drop rule is kept.
const ADMIT_PER_FRAME: usize = 3;
/// On cap pressure, drop enough farthest tiles to leave this much headroom, so
/// admission and eviction amortise instead of churning every frame.
pub const CAP_HEADROOM: usize = 1_000;
/// A cap-dropped tile is not re-admitted for this long. Without the cooldown
/// the nearest missing tile at a saturated ring *is* the tile just dropped,
/// which produced the {-17,-33}/{-11,-62} 50 ms ping-pong.
const DROP_COOLDOWN_SECS: f32 = 4.0;
const CAP_WARN_SECS: f32 = 5.0;
const TELEMETRY_SECS: f32 = 5.0;
/// A column is narrower than its cell so the far ring reads as clumps, not a
/// continuous wall of boxes.
pub(crate) const COLUMN_WIDTH: f32 = CELL_M * 0.62;
pub(crate) const COLUMN_SINK_M: f32 = 0.2;
const SPECIES_COUNT: usize = 6;
/// `TREES_LIGHT_BAKE_OFF=1` forces the neutral species handles, which is the
/// v1-equivalent shading and the rollback/A-B switch.
pub const LIGHT_BAKE_ENV: &str = "TREES_LIGHT_BAKE_OFF";
/// `TREES_GLOW_ADDITIVE_OFF=1` keeps the CANO shading but zeroes the additive
/// night emissive term, reproducing C3 exactly.
pub const GLOW_ADDITIVE_ENV: &str = "TREES_GLOW_ADDITIVE_OFF";
/// Day AO maps to `DAY_FLOOR + (1 - DAY_FLOOR) * sky_ao`.
const DAY_FLOOR: f32 = 0.35;
/// Night glow maps to `NIGHT_FLOOR + (1 - NIGHT_FLOOR) * glow`.
const NIGHT_FLOOR: f32 = 0.20;
/// Recolour cached materials only after the daylight value moves this much.
const BAKE_REFRESH_DELTA: f32 = 0.01;
/// Additive night glow: zero at and above this daylight, full at night.
pub const GLOW_ADDITIVE_DAY_THRESHOLD: f32 = 0.50;
/// Additive glow begins at this bucket fraction (qg ~ 4) and reaches full at
/// qg = 7. Forest buckets below it stay exactly at C3 darkness.
const GLOW_ADDITIVE_CURVE_START: f32 = 0.40;
/// Linear emissive radiance at qg = 7 and full night. Tuned post-tonemap
/// against the fixed Beacon night pair; a few percent of base luminance.
pub const GLOW_ADDITIVE_STRENGTH: f32 = 0.08;
/// Warm sodium/LED tint for the additive term, linear RGB.
pub const GLOW_ADDITIVE_WARM: [f32; 3] = [1.0, 0.55, 0.22];
/// Hard guard on the quantised material cache: 6 species x 8 x 8 buckets.
/// The cache is lazy and retained for the process lifetime, so this is the
/// true worst case, not a per-frame bound.
pub const MAX_BAKE_MATERIALS: usize = SPECIES_COUNT * 8 * 8;

/// Near-field palette, in linear RGB (the same values the tree meshes bake into
/// vertex colours). The far columns therefore read as the same forest.
const CANOPY_COLORS: [[f32; 3]; SPECIES_COUNT] = [
    [0.055, 0.140, 0.065], // douglas_fir
    [0.045, 0.115, 0.060], // western_red_cedar
    [0.100, 0.220, 0.075], // bigleaf_maple
    [0.140, 0.240, 0.090], // pacific_madrone
    [0.200, 0.240, 0.110], // cherry
    [0.130, 0.230, 0.080], // london_plane
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileKey {
    pub x: i32,
    pub z: i32,
}

/// One precomputed column record from CANO v1/v2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanopyRecord {
    pub col_x: u8,
    pub col_z: u8,
    pub height_cm: u16,
    pub species: u8,
}

/// The decoded `seattle_canopy.bin`, cached once at startup.
#[derive(Resource)]
pub struct CanopyDataset {
    tiles: HashMap<TileKey, Vec<CanopyRecord>>,
    /// Per-tile `(sky_ao, glow)` from CANO v2; `(255, 255)` for v1.
    shading: HashMap<TileKey, (u8, u8)>,
    columns: usize,
    version: u16,
}

impl CanopyDataset {
    pub fn open_asset() -> std::io::Result<Self> {
        Self::from_bytes(crate::webassets::bytes(CANOPY_PATH))
    }

    pub fn open(path: impl AsRef<Path>) -> std::io::Result<Self> {
        Self::from_bytes(std::fs::read(path)?)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> std::io::Result<Self> {
        if bytes.len() < HEADER_BYTES || &bytes[0..4] != b"CANO" {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "bad canopy magic",
            ));
        }
        let read_u16 = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        let read_u32 = |at: usize| {
            u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        let version = read_u16(4);
        let tile_cm = read_u16(6);
        let cols = bytes[8];
        let stride = bytes[9];
        let tile_count = read_u32(10) as usize;
        let column_count = read_u32(14) as usize;
        let header_bytes = read_u32(18) as usize;
        let tile_bytes = match version {
            1 => TILE_BYTES_V1,
            2 => TILE_BYTES_V2,
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "unsupported canopy version",
                ));
            }
        };
        if tile_cm as i64 != TILE_CM
            || cols as usize != TILE_COLS
            || stride as usize != COLUMN_STRIDE
            || header_bytes != HEADER_BYTES
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "unsupported canopy layout",
            ));
        }
        let expect = HEADER_BYTES + tile_count * tile_bytes + column_count * COLUMN_STRIDE;
        if bytes.len() != expect {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "canopy payload size mismatch",
            ));
        }
        let columns_base = HEADER_BYTES + tile_count * tile_bytes;
        let mut tiles = HashMap::with_capacity(tile_count);
        let mut shading = HashMap::with_capacity(tile_count);
        let mut summed = 0usize;
        for index in 0..tile_count {
            let at = HEADER_BYTES + index * tile_bytes;
            let x = i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
            let z = i32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap());
            let first = read_u32(at + 8) as usize;
            let count = read_u32(at + 12) as usize;
            let shade = if version == 2 {
                (bytes[at + 16], bytes[at + 17])
            } else {
                NEUTRAL_SHADE
            };
            let base = columns_base + first * COLUMN_STRIDE;
            let end = base + count * COLUMN_STRIDE;
            if end > bytes.len() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "canopy tile columns truncated",
                ));
            }
            let mut records = Vec::with_capacity(count);
            for col in 0..count {
                let at = base + col * COLUMN_STRIDE;
                let col_x = bytes[at];
                let col_z = bytes[at + 1];
                let height_cm = read_u16(at + 2);
                let species = bytes[at + 4];
                if col_x as usize >= TILE_COLS
                    || col_z as usize >= TILE_COLS
                    || height_cm == 0
                    || species as usize >= SPECIES_COUNT
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "canopy column out of range",
                    ));
                }
                records.push(CanopyRecord {
                    col_x,
                    col_z,
                    height_cm,
                    species,
                });
            }
            summed += records.len();
            let key = TileKey { x, z };
            if tiles.insert(key, records).is_some() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "duplicate canopy tile",
                ));
            }
            shading.insert(key, shade);
        }
        if summed != column_count {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "canopy column accounting mismatch",
            ));
        }
        Ok(Self {
            tiles,
            shading,
            columns: summed,
            version,
        })
    }

    pub fn tile(&self, key: TileKey) -> Option<&[CanopyRecord]> {
        self.tiles.get(&key).map(Vec::as_slice)
    }

    /// Baked `(sky_ao, glow)` for a tile. v1 data always returns the neutral
    /// pair, so callers never need to branch on the file version.
    pub fn shade(&self, key: TileKey) -> Option<(u8, u8)> {
        self.shading.get(&key).copied()
    }

    pub fn version(&self) -> u16 {
        self.version
    }

    /// `(min, max)` of each shading channel; `None` for a v1 file.
    pub fn shading_range(&self) -> Option<((u8, u8), (u8, u8))> {
        if self.version < 2 {
            return None;
        }
        let mut sky = (u8::MAX, u8::MIN);
        let mut glow = (u8::MAX, u8::MIN);
        for (sky_ao, glow_byte) in self.shading.values() {
            sky.0 = sky.0.min(*sky_ao);
            sky.1 = sky.1.max(*sky_ao);
            glow.0 = glow.0.min(*glow_byte);
            glow.1 = glow.1.max(*glow_byte);
        }
        Some((sky, glow))
    }

    pub fn tiles(&self) -> impl Iterator<Item = (TileKey, &[CanopyRecord])> {
        self.tiles
            .iter()
            .map(|(key, records)| (*key, records.as_slice()))
    }

    pub fn tile_count(&self) -> usize {
        self.tiles.len()
    }

    pub fn columns(&self) -> usize {
        self.columns
    }
}

/// One live proxy column entity (static; the tile key is for accounting).
#[derive(Component)]
pub struct CanopyColumn {
    pub tile: TileKey,
    /// Species material for this column, restored exactly when a debug view
    /// exits.
    pub base_material: Handle<CloudShadowMaterial>,
}

struct TileState {
    entities: Vec<Entity>,
    columns: usize,
}

/// One cached material per `(species, sky_ao bucket, glow bucket)`.
struct BakeEntry {
    handle: Handle<CloudShadowMaterial>,
    species: u8,
    qa: u8,
    qg: u8,
}

/// Shading is quantised 3 bits per channel (8 levels) **only at cache-key
/// time**. The decoded tile bytes stay exact; two tiles in the same bucket
/// share a material handle.
pub fn quantize_shade(shade: (u8, u8)) -> (u8, u8) {
    (shade.0 >> 5, shade.1 >> 5)
}

/// Bucket `0..=7` maps linearly to `0..=1`.
pub fn bucket_fraction(level: u8) -> f32 {
    level.min(7) as f32 / 7.0
}

/// Per-`(species, quantised sky_ao, quantised glow)` material cache.
///
/// There are at most `6 * 8 * 8 = 384` keys, so handles are created lazily on
/// first use and retained for the process lifetime; nothing is evicted and
/// re-admission does not churn materials. Neutral `(255, 255)` and the
/// `TREES_LIGHT_BAKE_OFF` switch both return the original species handle, so
/// they stay exact handle swaps.
#[derive(Resource)]
pub struct CanopyLightBake {
    enabled: bool,
    additive: bool,
    generated: usize,
    entries: HashMap<(u8, u8, u8), BakeEntry>,
    last_daylight: f32,
    budget_warned: bool,
}

impl Default for CanopyLightBake {
    fn default() -> Self {
        Self::new(
            std::env::var_os(LIGHT_BAKE_ENV).is_none(),
            std::env::var_os(GLOW_ADDITIVE_ENV).is_none(),
        )
    }
}

impl CanopyLightBake {
    pub fn new(enabled: bool, additive: bool) -> Self {
        Self {
            enabled,
            additive,
            generated: 0,
            entries: HashMap::new(),
            last_daylight: -1.0,
            budget_warned: false,
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn additive(&self) -> bool {
        self.additive
    }

    pub fn live_materials(&self) -> usize {
        self.entries.len()
    }

    pub fn generated(&self) -> usize {
        self.generated
    }

    /// The handle a column should use. With the bake off this is exactly the
    /// neutral species handle, so `neutral_matches_off` is a handle swap.
    pub fn material_for(
        &mut self,
        species: u8,
        shade: (u8, u8),
        base: &[Handle<CloudShadowMaterial>; SPECIES_COUNT],
        assets: &mut Assets<CloudShadowMaterial>,
        cloud: &CloudShadowExtension,
        daylight: f32,
    ) -> Handle<CloudShadowMaterial> {
        let species_index = species as usize;
        if !self.enabled || shade == NEUTRAL_SHADE {
            return base[species_index].clone();
        }
        let (qa, qg) = quantize_shade(shade);
        let slot = (species, qa, qg);
        if let Some(entry) = self.entries.get(&slot) {
            return entry.handle.clone();
        }
        if self.entries.len() >= MAX_BAKE_MATERIALS {
            if !self.budget_warned {
                self.budget_warned = true;
                warn!(
                    "TREES LIGHT BAKE: quantised cache hit the {} handle guard; new buckets fall back to neutral",
                    MAX_BAKE_MATERIALS
                );
            }
            return base[species_index].clone();
        }
        let handle = assets.add(baked_material(
            species_index,
            qa,
            qg,
            daylight,
            self.additive,
            cloud,
        ));
        self.generated += 1;
        self.entries.insert(
            slot,
            BakeEntry {
                handle: handle.clone(),
                species,
                qa,
                qg,
            },
        );
        handle
    }

    fn refresh(&mut self, assets: &mut Assets<CloudShadowMaterial>, daylight: f32) {
        if !self.enabled {
            self.last_daylight = daylight;
            return;
        }
        if (daylight - self.last_daylight).abs() < BAKE_REFRESH_DELTA {
            return;
        }
        self.last_daylight = daylight;
        for entry in self.entries.values() {
            if let Some(mut material) = assets.get_mut(&entry.handle) {
                apply_baked_color(
                    &mut material.base,
                    entry.species as usize,
                    entry.qa,
                    entry.qg,
                    daylight,
                    self.additive,
                );
            }
        }
    }
}

fn baked_material(
    species: usize,
    qa: u8,
    qg: u8,
    daylight: f32,
    additive: bool,
    cloud: &CloudShadowExtension,
) -> CloudShadowMaterial {
    let mut base = StandardMaterial {
        perceptual_roughness: 0.98,
        metallic: 0.0,
        ..default()
    };
    apply_baked_color(&mut base, species, qa, qg, daylight, additive);
    CloudShadowMaterial {
        base,
        extension: cloud.clone(),
    }
}

fn smoothstep_f32(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Additive glow weight per quantised glow bucket. Zero for forest buckets
/// below the curve start, full at `qg = 7`.
pub fn additive_curve(qg: u8) -> f32 {
    smoothstep_f32(GLOW_ADDITIVE_CURVE_START, 1.0, bucket_fraction(qg))
}

/// Night gate for the additive term: 0 at daylight >= 0.5, 1 at full night.
pub fn additive_night_gate(daylight: f32) -> f32 {
    smoothstep_f32(GLOW_ADDITIVE_DAY_THRESHOLD, 0.0, daylight)
}

/// Linear emissive radiance for a quantised glow bucket at this daylight.
/// Zero in daylight and for deep-forest buckets, so day/dusk stay C3-exact.
pub fn additive_emissive(qg: u8, daylight: f32) -> LinearRgba {
    let amount = GLOW_ADDITIVE_STRENGTH * additive_curve(qg) * additive_night_gate(daylight);
    LinearRgba::rgb(
        GLOW_ADDITIVE_WARM[0] * amount,
        GLOW_ADDITIVE_WARM[1] * amount,
        GLOW_ADDITIVE_WARM[2] * amount,
    )
}

/// The neutral species colour, independent of daylight. Exposed for the
/// neutral/off equivalence test.
pub fn species_color(species: usize) -> Color {
    let color = CANOPY_COLORS[species.min(SPECIES_COUNT - 1)];
    Color::linear_rgb(color[0], color[1], color[2])
}

/// The colour a quantised bucket produces. Exposed for the edge tests.
pub fn baked_color(species: usize, shade: (u8, u8), daylight: f32) -> Color {
    let (qa, qg) = quantize_shade(shade);
    let color = CANOPY_COLORS[species.min(SPECIES_COUNT - 1)];
    let factor = shaded_factor(qa, qg, daylight);
    Color::linear_rgb(color[0] * factor, color[1] * factor, color[2] * factor)
}

fn shaded_factor(qa: u8, qg: u8, daylight: f32) -> f32 {
    let day_factor = DAY_FLOOR + (1.0 - DAY_FLOOR) * bucket_fraction(qa);
    let night_factor = NIGHT_FLOOR + (1.0 - NIGHT_FLOOR) * bucket_fraction(qg);
    let t = daylight.clamp(0.0, 1.0);
    night_factor + (day_factor - night_factor) * t
}

/// Day uses `sky_ao` as a self-shadow multiplier; night uses `glow` as the
/// retention of the existing city-glow lift. Neutral `(255, 255)` is exactly
/// the v1 species colour at every daylight value. The additive emissive term
/// is zero when `additive` is off, which is the C3-exact path.
fn apply_baked_color(
    material: &mut StandardMaterial,
    species: usize,
    qa: u8,
    qg: u8,
    daylight: f32,
    additive: bool,
) {
    let color = CANOPY_COLORS[species.min(SPECIES_COUNT - 1)];
    let factor = shaded_factor(qa, qg, daylight);
    material.base_color =
        Color::linear_rgb(color[0] * factor, color[1] * factor, color[2] * factor);
    material.emissive = if additive {
        additive_emissive(qg, daylight)
    } else {
        LinearRgba::rgb(0.0, 0.0, 0.0)
    };
}

#[derive(Resource)]
pub struct TreeCanopyAssets {
    pub(crate) mesh: Handle<Mesh>,
    pub(crate) materials: [Handle<CloudShadowMaterial>; SPECIES_COUNT],
    pub(crate) bake: CanopyLightBake,
    pub(crate) cloud: CloudShadowExtension,
}

#[derive(Resource)]
pub struct TreeCanopy {
    tiles: HashMap<TileKey, TileState>,
    pub columns: usize,
    pub peak_columns: usize,
    pub user_enabled: bool,
    pub hard_off: bool,
    pub cap_drops: usize,
    pub cap_events: usize,
    pub failed: bool,
    last_telemetry: f32,
    last_cap_drops: usize,
    last_cap_events: usize,
    last_cap_warn: f32,
    recently_dropped: HashMap<TileKey, f32>,
    despawn_queue: VecDeque<Entity>,
}

impl Default for TreeCanopy {
    fn default() -> Self {
        Self {
            tiles: HashMap::new(),
            columns: 0,
            peak_columns: 0,
            user_enabled: true,
            hard_off: false,
            cap_drops: 0,
            cap_events: 0,
            failed: false,
            last_telemetry: 0.0,
            last_cap_drops: 0,
            last_cap_events: 0,
            last_cap_warn: 0.0,
            recently_dropped: HashMap::new(),
            despawn_queue: VecDeque::new(),
        }
    }
}

impl TreeCanopy {
    /// The checkbox state the HUD shows. `Trees.disabled` is applied by the
    /// systems and the HUD label; this covers the canopy's own switches.
    pub fn active(&self) -> bool {
        !self.failed && !self.hard_off && self.user_enabled && s2_enabled()
    }

    pub fn tile_count(&self) -> usize {
        self.tiles.len()
    }

    pub fn contains_tile(&self, key: TileKey) -> bool {
        self.tiles.contains_key(&key)
    }

    pub fn live_tiles(&self) -> impl Iterator<Item = (TileKey, usize)> + '_ {
        self.tiles.iter().map(|(key, state)| (*key, state.columns))
    }

    /// True when the cap is close enough that the next admission would have to
    /// drop a far tile; V0 paints residents amber in this state.
    pub fn cap_pressure(&self) -> bool {
        self.columns + 256 >= COLUMN_CAP
    }

    fn is_cooling(&self, key: TileKey, now: f32) -> bool {
        self.recently_dropped
            .get(&key)
            .is_some_and(|dropped| now - *dropped < DROP_COOLDOWN_SECS)
    }
}

pub struct TreeCanopyPlugin;

impl Plugin for TreeCanopyPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, canopy_setup)
            .add_systems(Update, canopy_telemetry)
            .add_systems(
                Update,
                (canopy_despawn, canopy_ring, canopy_light_bake_refresh)
                    .chain()
                    .after(canopy_telemetry),
            );
    }
}

fn canopy_setup(
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<CloudShadowMaterial>>,
    coverage: Option<Res<CloudCoverage>>,
) {
    if !s2_enabled() {
        return;
    }
    let dataset = match CanopyDataset::open_asset() {
        Ok(dataset) => dataset,
        Err(error) => {
            warn!("TREES PROXY: canopy dataset unavailable: {error}");
            commands.insert_resource(TreeCanopy {
                failed: true,
                ..default()
            });
            return;
        }
    };
    let mesh = meshes.add(Cuboid::new(1.0, 1.0, 1.0));
    let cloud = shadow_extension(coverage.as_deref());
    let materials = std::array::from_fn(|index| {
        let color = CANOPY_COLORS[index];
        materials.add(shadow_material(
            StandardMaterial {
                base_color: Color::linear_rgb(color[0], color[1], color[2]),
                perceptual_roughness: 0.98,
                metallic: 0.0,
                ..default()
            },
            coverage.as_deref(),
        ))
    });
    let enabled = std::env::var_os(LIGHT_BAKE_ENV).is_none();
    let additive = std::env::var_os(GLOW_ADDITIVE_ENV).is_none();
    let bake = CanopyLightBake::new(enabled, additive);
    commands.insert_resource(TreeCanopyAssets {
        mesh,
        materials,
        bake,
        cloud,
    });
    commands.insert_resource(TreeCanopy {
        hard_off: std::env::var_os("TREES_PROXY_OFF").is_some()
            || std::env::var_os("TREES_OFF").is_some(),
        ..default()
    });
    info!(
        "TREES PROXY: canopy {} tiles / {} columns cached (CANO v{})",
        dataset.tile_count(),
        dataset.columns(),
        dataset.version()
    );
    match dataset.shading_range() {
        Some((sky, glow)) => info!(
            "TREES LIGHT BAKE: {} additive {} (CANO v2 sky_ao {}..{} glow {}..{}; neutral {})",
            if enabled { "on" } else { "off" },
            if additive { "on" } else { "off" },
            sky.0,
            sky.1,
            glow.0,
            glow.1,
            NEUTRAL_SHADE.0
        ),
        None => info!("TREES LIGHT BAKE: neutral (CANO v1, no shading bytes)"),
    }
    commands.insert_resource(dataset);
}

/// Tile centre in pack-relative metres (x/z, not world + STREAM_WORLD_OFFSET).
pub fn tile_center(key: TileKey) -> [f32; 2] {
    [
        key.x as f32 * TILE_M + TILE_M * 0.5,
        key.z as f32 * TILE_M + TILE_M * 0.5,
    ]
}

pub fn tile_distance(key: TileKey, center: [f32; 2]) -> f32 {
    let [x, z] = tile_center(key);
    (x - center[0]).hypot(z - center[1])
}

/// Tile keys whose centres fall in the proxy annulus. The inner edge is strict:
/// no tile below `RING_MIN_M` may be represented here. The outer edge allows
/// `RING_PAD_M` of padding so the horizon edge is not visibly clipped.
pub fn ring_tiles(center: [f32; 2]) -> Vec<TileKey> {
    let cap = ((RING_MAX_M + RING_PAD_M) / TILE_M).ceil() as i32;
    let cx = (center[0] / TILE_M).floor() as i32;
    let cz = (center[1] / TILE_M).floor() as i32;
    let mut out = Vec::new();
    for dx in -cap..=cap {
        for dz in -cap..=cap {
            let key = TileKey {
                x: cx + dx,
                z: cz + dz,
            };
            let distance = tile_distance(key, center);
            if (RING_MIN_M..=RING_MAX_M + RING_PAD_M).contains(&distance) {
                out.push(key);
            }
        }
    }
    out
}

/// The next `count` missing tiles the ring would admit, nearest first.
///
/// This is the single admission-order implementation: C1's admission loop and
/// the V0 debug heatmap both call it with the live-set predicate. `is_live` is
/// called for every candidate check, so callers should pass an O(1) set.
pub fn next_admit_candidates<F>(
    dataset: &CanopyDataset,
    is_live: F,
    center: [f32; 2],
    count: usize,
) -> Vec<(TileKey, usize)>
where
    F: Fn(TileKey) -> bool,
{
    let mut selected: Vec<TileKey> = Vec::with_capacity(count);
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let mut best: Option<(f32, TileKey, usize)> = None;
        for key in ring_tiles(center) {
            if is_live(key) || selected.contains(&key) {
                continue;
            }
            let Some(records) = dataset.tile(key) else {
                continue;
            };
            if records.is_empty() {
                continue;
            }
            let distance = tile_distance(key, center);
            if best.is_none_or(|(best_distance, best_key, _)| {
                distance < best_distance || (distance == best_distance && key < best_key)
            }) {
                best = Some((distance, key, records.len()));
            }
        }
        let Some((_distance, key, columns)) = best else {
            break;
        };
        selected.push(key);
        out.push((key, columns));
    }
    out
}

/// Pure cap planner. Returns the live tiles to drop (farthest first) and
/// whether the new tile fits under `COLUMN_CAP`. The runtime and the tests use
/// this same function, so the cap rule is not reimplemented in a test.
pub fn cap_plan(
    live: &HashMap<TileKey, usize>,
    tile_columns: usize,
    center: [f32; 2],
) -> (Vec<TileKey>, bool) {
    if tile_columns > COLUMN_CAP {
        return (Vec::new(), false);
    }
    let used: usize = live.values().sum();
    let target = COLUMN_CAP.saturating_sub(CAP_HEADROOM);
    if used + tile_columns <= target {
        return (Vec::new(), true);
    }
    let mut farthest: Vec<(f32, TileKey, usize)> = live
        .iter()
        .map(|(key, columns)| (tile_distance(*key, center), *key, *columns))
        .collect();
    farthest.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut remaining = used;
    let mut dropped = Vec::new();
    for (_distance, key, columns) in farthest {
        if remaining + tile_columns <= target {
            break;
        }
        remaining -= columns;
        dropped.push(key);
    }
    (dropped, remaining + tile_columns <= COLUMN_CAP)
}

fn evict_tile(canopy: &mut TreeCanopy, key: TileKey) {
    if let Some(state) = canopy.tiles.remove(&key) {
        canopy.columns = canopy.columns.saturating_sub(state.columns);
        canopy.despawn_queue.extend(state.entities);
    }
}

fn evict_all(canopy: &mut TreeCanopy) {
    let keys: Vec<TileKey> = canopy.tiles.keys().copied().collect();
    for key in keys {
        evict_tile(canopy, key);
    }
}

fn canopy_despawn(mut commands: Commands, mut canopy: Option<ResMut<TreeCanopy>>) {
    let Some(canopy) = canopy.as_mut() else {
        return;
    };
    for _ in 0..DESPAWN_PER_FRAME {
        let Some(entity) = canopy.despawn_queue.pop_front() else {
            break;
        };
        commands.entity(entity).despawn();
    }
}

#[allow(clippy::too_many_arguments)]
fn canopy_ring(
    mut commands: Commands,
    mut canopy: Option<ResMut<TreeCanopy>>,
    dataset: Option<Res<CanopyDataset>>,
    mut assets: Option<ResMut<TreeCanopyAssets>>,
    mut material_assets: ResMut<Assets<CloudShadowMaterial>>,
    geology: Option<Res<Geology>>,
    trees: Option<Res<Trees>>,
    env: Res<Environment>,
    time: Res<Time<Real>>,
    camera: Single<&Transform, With<FlyCamera>>,
) {
    let Some(canopy) = canopy.as_mut() else {
        return;
    };
    if canopy.failed || !s2_enabled() {
        return;
    }
    let Some(assets) = assets.as_mut() else {
        return;
    };
    let env_off =
        std::env::var_os("TREES_PROXY_OFF").is_some() || std::env::var_os("TREES_OFF").is_some();
    let trees_off = trees.as_ref().map(|trees| trees.disabled).unwrap_or(false);
    canopy.hard_off = env_off || trees_off;
    if canopy.hard_off || !canopy.user_enabled {
        if !canopy.tiles.is_empty() {
            evict_all(canopy);
        }
        return;
    }
    let (Some(dataset), Some(geology)) = (dataset, geology) else {
        return;
    };
    let center = [
        camera.translation.x - STREAM_WORLD_OFFSET,
        camera.translation.z,
    ];
    // Evict tiles that left the annulus. The inner edge is strict: a tile that
    // falls inside RING_MIN_M belongs to the real tree streamer again.
    let leaving: Vec<TileKey> = canopy
        .tiles
        .keys()
        .copied()
        .filter(|key| {
            let distance = tile_distance(*key, center);
            distance < RING_MIN_M || distance > RING_MAX_M + TILE_M
        })
        .collect();
    for key in leaving {
        evict_tile(canopy, key);
    }
    let now = time.elapsed_secs();
    canopy
        .recently_dropped
        .retain(|_, dropped| now - *dropped < DROP_COOLDOWN_SECS);
    // Admit the nearest missing tiles: up to ADMIT_PER_FRAME while the cap has
    // headroom; exactly one (with the farthest-drop rule) once the cap binds.
    let candidates = next_admit_candidates(
        &dataset,
        |key| canopy.contains_tile(key) || canopy.is_cooling(key, now),
        center,
        ADMIT_PER_FRAME,
    );
    for (admitted, (key, tile_columns)) in candidates.into_iter().enumerate() {
        // Bulk-drop only when the cap actually binds. cap_plan then drops to
        // COLUMN_CAP - CAP_HEADROOM, so the following admissions amortise.
        let headroom = canopy.columns + tile_columns <= COLUMN_CAP;
        if !headroom {
            if admitted > 0 {
                break;
            }
            let live: HashMap<TileKey, usize> = canopy
                .tiles
                .iter()
                .map(|(key, state)| (*key, state.columns))
                .collect();
            let (drops, fits) = cap_plan(&live, tile_columns, center);
            if !drops.is_empty() {
                canopy.cap_drops += drops.len();
                canopy.cap_events += 1;
                if now - canopy.last_cap_warn >= CAP_WARN_SECS {
                    canopy.last_cap_warn = now;
                    warn!(
                        "TREES PROXY: cap pressure — dropping {} farthest tile(s) for {:?} ({} columns, headroom {CAP_HEADROOM})",
                        drops.len(),
                        key,
                        tile_columns
                    );
                }
                for drop in drops {
                    canopy.recently_dropped.insert(drop, now);
                    evict_tile(canopy, drop);
                }
            }
            if !fits {
                warn!(
                    "TREES PROXY: tile {:?} ({} columns) does not fit under COLUMN_CAP",
                    key, tile_columns
                );
                break;
            }
        }
        let Some(records) = dataset.tile(key) else {
            break;
        };
        let shade = dataset.shade(key).unwrap_or(NEUTRAL_SHADE);
        let TreeCanopyAssets {
            mesh,
            materials,
            bake,
            cloud,
        } = &mut **assets;
        spawn_tile(
            &mut commands,
            mesh,
            materials,
            bake,
            &mut material_assets,
            cloud,
            &geology,
            canopy,
            key,
            records,
            shade,
            env.daylight,
        );
        if !headroom {
            break;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_tile(
    commands: &mut Commands,
    mesh: &Handle<Mesh>,
    base_materials: &[Handle<CloudShadowMaterial>; SPECIES_COUNT],
    bake: &mut CanopyLightBake,
    material_assets: &mut Assets<CloudShadowMaterial>,
    cloud: &CloudShadowExtension,
    geology: &Geology,
    canopy: &mut TreeCanopy,
    key: TileKey,
    records: &[CanopyRecord],
    shade: (u8, u8),
    daylight: f32,
) {
    let mut entities = Vec::with_capacity(records.len());
    for record in records {
        let world_x = key.x as f32 * TILE_M + (record.col_x as f32 + 0.5) * CELL_M;
        let world_z = key.z as f32 * TILE_M + (record.col_z as f32 + 0.5) * CELL_M;
        let ground = geology.dem.height(world_x, world_z);
        let height = (record.height_cm as f32 / 100.0).max(2.0);
        let species = (record.species as usize).min(SPECIES_COUNT - 1);
        let material = bake.material_for(
            species as u8,
            shade,
            base_materials,
            material_assets,
            cloud,
            daylight,
        );
        let entity = commands
            .spawn((
                CanopyColumn {
                    tile: key,
                    base_material: material.clone(),
                },
                Mesh3d(mesh.clone()),
                MeshMaterial3d(material),
                Transform::from_xyz(
                    world_x + STREAM_WORLD_OFFSET,
                    ground + height * 0.5 - COLUMN_SINK_M,
                    world_z,
                )
                .with_scale(Vec3::new(COLUMN_WIDTH, height, COLUMN_WIDTH)),
                NotShadowCaster,
                Name::new("canopy proxy"),
            ))
            .id();
        entities.push(entity);
    }
    canopy.columns += entities.len();
    canopy.peak_columns = canopy.peak_columns.max(canopy.columns);
    canopy.tiles.insert(
        key,
        TileState {
            entities,
            columns: records.len(),
        },
    );
}

fn canopy_light_bake_refresh(
    mut assets: Option<ResMut<TreeCanopyAssets>>,
    mut materials: ResMut<Assets<CloudShadowMaterial>>,
    env: Res<Environment>,
) {
    let Some(assets) = assets.as_mut() else {
        return;
    };
    assets.bake.refresh(&mut materials, env.daylight);
}

fn canopy_telemetry(
    time: Res<Time>,
    mut canopy: Option<ResMut<TreeCanopy>>,
    assets: Option<Res<TreeCanopyAssets>>,
    query: Query<&CanopyColumn>,
) {
    let Some(canopy) = canopy.as_mut() else {
        return;
    };
    if canopy.failed {
        return;
    }
    let now = time.elapsed_secs();
    let elapsed = now - canopy.last_telemetry;
    if elapsed < TELEMETRY_SECS {
        return;
    }
    canopy.last_telemetry = now;
    let delta_drops = canopy.cap_drops.saturating_sub(canopy.last_cap_drops);
    canopy.last_cap_drops = canopy.cap_drops;
    let drops_per_min = delta_drops as f32 * 60.0 / elapsed.max(0.001);
    let delta_events = canopy.cap_events.saturating_sub(canopy.last_cap_events);
    canopy.last_cap_events = canopy.cap_events;
    let events_per_min = delta_events as f32 * 60.0 / elapsed.max(0.001);
    if !canopy.active() {
        return;
    }
    let live = query.iter().count();
    let expected = canopy.columns + canopy.despawn_queue.len();
    if live != expected {
        warn!(
            "TREES PROXY: entity drift live={live} tracked={} queued={}; reconciling",
            canopy.columns,
            canopy.despawn_queue.len()
        );
        canopy.columns = live.saturating_sub(canopy.despawn_queue.len());
    }
    info!(
        "TREES PROXY: tiles={} columns={} peak={} drops/min={:.1} events/min={:.1} total={} events={} bake={} mats={} gen={}",
        canopy.tiles.len(),
        canopy.columns,
        canopy.peak_columns,
        drops_per_min,
        events_per_min,
        canopy.cap_drops,
        canopy.cap_events,
        assets
            .as_ref()
            .map(|assets| if assets.bake.enabled() { "on" } else { "off" })
            .unwrap_or("off"),
        assets
            .as_ref()
            .map(|assets| assets.bake.live_materials())
            .unwrap_or(0),
        assets
            .as_ref()
            .map(|assets| assets.bake.generated())
            .unwrap_or(0)
    );
}
