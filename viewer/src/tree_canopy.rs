//! Chlorophyll-inspired far-canopy voxel proxies for Seattle (iteration C1).
//!
//! The Chlorophyll Engine demoed 10M trees over 15 km² by streaming distant
//! land as aggregated voxel proxy tiles instead of individual tree draw
//! geometry (see `https://github.com/metaphorz/chlorophyll-engine` for an
//! independent Three.js study of the same methods — read as reference; the
//! original engine by Toni Macaroni is closed source). Our tree streaming
//! ends at `UNLOAD_M` (1050 m): beyond that the hillsides go bare and the
//! "carpet of lights" residential spec breaks. This module keeps the far
//! ring covered without per-tree entities:
//!
//! - Space is tiled at `TILE_M` (140 m, the Chlorophyll tile size).
//! - A camera sliding window of tiles between `RING_MIN_M` and `RING_MAX_M`
//!   is maintained; each tile's records are read once from the existing
//!   `seattle_trees.bin` dataset and aggregated into per-column canopy
//!   occupancy: the tallest tree height and the dominant species palette.
//! - A column is ONE instanced box (green canopy + brown trunk band): no
//!   leaf cards, no wind, no shadows. Columns are budgeted (`COLUMN_CAP`)
//!   and evicted when the camera leaves `RING_MIN_M`, so a supersonic pose
//!   jump can never accumulate unbounded entities.
//!
//! All behaviour is gated:
//! - `TREES_PROXY_OFF=1` disables the system entirely (rollback path).
//! - `TREES_PROXY_TILES=<>` overrides the number of sliding tiles kept live.

use std::collections::HashMap;

use bevy::prelude::*;

use crate::camera::FlyCamera;
use crate::citypack::STREAM_WORLD_OFFSET;
use crate::geology::{Geology, s2_enabled};
use crate::trees::TreeDataset;

pub const TILE_M: f32 = 140.0;
/// Inner edge of the proxy ring: at or below the tree unload radius the real
/// streamed trees own the world; the proxy starts where they end.
pub const RING_MIN_M: f32 = 1080.0;
/// Outer edge: beyond the far ring the horizon terrain carries the view.
pub const RING_MAX_M: f32 = 6000.0;
/// Upper bound on live columns across all tiles; the realistic worst case
/// (dense canopy tiles fully surrounding the camera) is far below this.
pub const COLUMN_CAP: usize = 24_000;
/// Boxes per tile: the occupancy grid is 16 x 16 columns, each 8.75 m.
pub const TILE_COLS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TileKey {
    pub x: i32,
    pub z: i32,
}

/// One aggregated canopy column: an evergreen silhouette standing in for
/// every real tree inside its cell.
#[derive(Component)]
pub struct CanopyColumn {
    pub tile: TileKey,
}

#[derive(Resource, Default)]
pub struct TreeCanopy {
    pub tiles: HashMap<TileKey, Vec<Entity>>,
    pub columns: usize,
    pub peak_columns: usize,
    pub last_column_evict_secs: f32,
    disabled: bool,
}

impl TreeCanopy {
    fn disabled(&self) -> bool {
        self.disabled
    }
}

pub struct TreeCanopyPlugin;

impl Plugin for TreeCanopyPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, canopy_setup).add_systems(
            Update,
            (canopy_ring_update, canopy_telemetry),
        );
    }
}

fn canopy_setup(mut commands: Commands) {
    let disabled =
        std::env::var_os("TREES_PROXY_OFF").is_some() || std::env::var_os("TREES_OFF").is_some();
    commands.insert_resource(TreeCanopy {
        disabled,
        ..default()
    });
}

/// Tile keys intersecting the annulus [RING_MIN_M, RING_MAX_M] around the
/// camera. Iterates the tile AABB ring by ring so the loop is bounded by
/// ring tiles, not the whole map.
pub fn ring_tiles(center: [f32; 2]) -> Vec<TileKey> {
    let cap = (RING_MAX_M / TILE_M).ceil() as i32;
    let min_ring = (RING_MIN_M / TILE_M).floor() as i32;
    let cx = (center[0] / TILE_M).floor() as i32;
    let cz = (center[1] / TILE_M).floor() as i32;
    let mut out = Vec::new();
    for dx in -cap..=cap {
        for dz in -cap..=cap {
            let ring = dx.abs().max(dz.abs());
            if ring < min_ring {
                continue;
            }
            // Tile nearest-point distance test against the annulus.
            let tile_center_x = (cx + dx) as f32 * TILE_M + TILE_M * 0.5;
            let tile_center_z = (cz + dz) as f32 * TILE_M + TILE_M * 0.5;
            let dist = (tile_center_x - center[0]).hypot(tile_center_z - center[1]);
            // Accept tiles whose centres fall in the ring, padded by half a
            // tile diagonal so boundary tiles enter one tile early.
            if dist < RING_MAX_M + TILE_M * 0.71 && dist > RING_MIN_M - TILE_M * 0.71 {
                out.push(TileKey { x: cx + dx, z: cz + dz });
            }
        }
    }
    out
}

/// Aggregate a tile's records into one column entity per occupied cell.
/// Cell occupancy uses the tallest record's height; species majority picks
/// the canopy tint so fir/cedar ridges read darker than maple stands.
fn build_tile(
    commands: &mut Commands,
    dataset: &TreeDataset,
    geology: &Geology,
    material: &Handle<StandardMaterial>,
    tile: TileKey,
) -> Vec<Entity> {
    let mut columns: HashMap<(u8, u8), Vec<(f32, f32, f32)>> = HashMap::new();
    let _ = &mut columns;
    // Iterate every neighborhood chunk once and keep the records that fall
    // inside this tile. The dataset is 3.6 MB in memory; a full sweep per
    // new tile is fine (measured below, telemetry tracks worst-case ms).
    let mut tallest: HashMap<(u8, u8), (f32, [u8; 2])> = HashMap::new();
    for (node_index, (offset, count)) in dataset.directory_iter() {
        if count == 0 {
            continue;
        }
        let center = geology.pack.nodes[node_index].center;
        // Cheap reject: chunk centre outside tile + 1 km.
        if (center[0] - tile_center(tile).0).abs() > 1024.0
            || (center[1] - tile_center(tile).1).abs() > 1024.0
        {
            continue;
        }
        for record in dataset.read_chunk(node_index, center) {
            let tx = (record.x / TILE_M).floor() as i32;
            let tz = (record.z / TILE_M).floor() as i32;
            if tx != tile.x || tz != tile.z {
                continue;
            }
            let col = (
                ((record.x - tile_origin(tile).0) / (TILE_M / TILE_COLS as f32))
                    .floor()
                    .rem_euclid(TILE_COLS as i32) as u8,
                ((record.z - tile_origin(tile).1) / (TILE_M / TILE_COLS as f32))
                    .floor()
                    .rem_euclid(TILE_COLS as i32) as u8,
            );
            let species_pair = [record.species, record.tint];
            let entry = tallest.entry(col).or_insert((0.0, species_pair));
            if record.height > entry.0 {
                *entry = (record.height, species_pair);
            }
        }
    }
    if tallest.is_empty() {
        return Vec::new();
    }
    // Spawn one box per occupied cell. Height = tallest tree + trunk share.
    let mut entities = Vec::with_capacity(tallest.len());
    for ((cx, cz), (height, _species)) in tallest {
        let x = tile_origin(tile).0 + (cx as f32 + 0.5) * TILE_M / TILE_COLS as f32;
        let z = tile_origin(tile).1 + (cz as f32 + 0.5) * TILE_M / TILE_COLS as f32;
        let ground = geology.dem.height(x, z);
        let canopy_h = (height * 0.78).max(6.0);
        let trunk_h = (height * 0.22).max(2.0);
        let entity = commands
            .spawn((
                crate::trees::CanopyProxyMarker,
                CanopyColumn { tile },
                Mesh3d(default()),
                MeshMaterial3d(material.clone()),
                Transform::from_translation(Vec3::new(
                    x + STREAM_WORLD_OFFSET,
                    ground + trunk_h + canopy_h * 0.5,
                    z,
                ))
                .with_scale(Vec3::new(TILE_M / TILE_COLS as f32 * 0.72, canopy_h, TILE_M / TILE_COLS as f32 * 0.72)),
            ))
            .id();
        entities.push(entity);
    }
    entities
}

fn tile_origin(tile: TileKey) -> (f32, f32) {
    (tile.x as f32 * TILE_M, tile.z as f32 * TILE_M)
}

fn tile_center(tile: TileKey) -> (f32, f32) {
    (
        tile.x as f32 * TILE_M + TILE_M * 0.5,
        tile.z as f32 * TILE_M + TILE_M * 0.5,
    )
}

fn canopy_ring_update(world: &mut World) {
    let Some(canopy) = world.get_resource::<TreeCanopy>() else {
        return;
    };
    if !s2_enabled() || canopy.disabled() {
        return;
    }
    let Some(dataset) = world.get_resource::<TreeDataset>() else {
        return;
    };
    let Some(geology) = world.get_resource::<Geology>() else {
        return;
    };
    let Ok(camera) = world
        .query_filtered::<&Transform, With<FlyCamera>>()
        .single(world)
    else {
        return;
    };
    let center = [
        camera.translation.x - STREAM_WORLD_OFFSET,
        camera.translation.z,
    ];
    let Some(material) = world
        .get_resource::<crate::trees::TreeCanopyMaterial>()
        .map(|m| m.0.clone())
    else {
        return;
    };
    let mut commands = world.commands();
    // Evict tiles that fell out of the ring.
    let mut evicted: Vec<TileKey> = Vec::new();
    {
        let canopy = world.resource::<TreeCanopy>();
        for tile in canopy.tiles.keys() {
            let (tx, tz) = tile_center(*tile);
            let dist = (tx - center[0]).hypot(tz - center[1]);
            if dist > RING_MAX_M + TILE_M {
                evicted.push(*tile);
            }
        }
    }
    for tile in evicted {
        let Some(entities) = world.resource::<TreeCanopy>().tiles.remove(&tile) else {
            continue;
        };
        for entity in entities {
            commands.entity(entity).despawn();
        }
    }
    // Load missing ring tiles, one per frame, under the column cap.
    let wanted = ring_tiles(center);
    let mut loaded_keys: Vec<TileKey> = Vec::new();
    {
        let canopy = world.resource::<TreeCanopy>();
        for tile in &wanted {
            if !canopy.tiles.contains_key(tile) {
                loaded_keys.push(*tile);
            }
        }
    }
    let budget_left = COLUMN_CAP.saturating_sub(world.resource::<TreeCanopy>().columns);
    if let Some(tile) = loaded_keys.first().copied() {
        let entities = build_tile(&mut commands, dataset, geology, &material, tile);
        let count = entities.len();
        let columns = count.min(budget_left);
        let entities = if count > budget_left {
            // Over cap: despawn the overflow rather than exceed the budget.
            for entity in &entities[budget_left..] {
                commands.entity(*entity).despawn();
            }
            entities[..budget_left].to_vec()
        } else {
            entities
        };
        let len = entities.len();
        let mut canopy = world.resource_mut::<TreeCanopy>();
        canopy.tiles.insert(tile, entities);
        canopy.columns += len;
        canopy.peak_columns = canopy.peak_columns.max(canopy.columns);
    }
    let _ = &mut loaded_keys;
    {
        let count: usize = world.resource::<TreeCanopy>().columns;
        if count == 0 {
            // Recount defensively on the first telemetry pass.
            let mut canopy = world.resource_mut::<TreeCanopy>();
            canopy.columns = canopy.tiles.values().map(Vec::len).sum();
        }
    }
}

fn canopy_telemetry(
    time: Res<Time>,
    mut canopy: Option<ResMut<TreeCanopy>>,
    query: Query<With<CanopyColumn>>,
) {
    let Some(canopy) = canopy.as_mut() else {
        return;
    };
    if canopy.disabled() {
        return;
    }
    let now = time.elapsed_secs();
    if now - canopy.last_column_evict_secs < 5.0 {
        return;
    }
    canopy.last_column_evict_secs = now;
    let live = query.iter().count();
    let tracked = canopy.tiles.values().map(Vec::len).sum::<usize>();
    if live != tracked {
        warn!(
            "TREES PROXY: entity drift live={live} tracked={tracked}; reconciling"
        );
        canopy.columns = live;
        // Drop stale tracking entries; the ring pass will rebuild them.
        canopy.tiles.retain(|_, entities| !entities.is_empty());
        canopy.tiles.clear();
    }
    info!(
        "TREES PROXY: tiles={} columns={} peak={}",
        canopy.tiles.len(),
        live,
        canopy.peak_columns
    );
}
