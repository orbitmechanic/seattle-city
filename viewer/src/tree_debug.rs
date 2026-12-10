//! C2 Chlorophyll debug views (native/web parity).
//!
//! The material layer restores every entity's normal material from a
//! per-entity base handle, so toggling views is lossless (the restoration gate
//! hashes the material multiset).
//!
//! - V2 LOD colour-coding swaps each tree's material to a flat red/yellow/blue
//!   tier colour.
//! - V0 ring heatmap paints residents amber under cap pressure and previews the
//!   next-admit wave cyan, using C1's own `next_admit_candidates`/`ring_tiles`.
//! - V1 streaming heatmap (next commit) tints near-field chunks by residency.
//!
//! Views start OFF every boot. `\` cycles OFF -> V0 -> V1 -> V2 -> OFF;
//! `--debug-view 0|1|2` and web `?debug_view=0|1|2` select a starting view for
//! capture scripts.

use std::collections::HashSet;

use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use bevy::time::Real;

use crate::camera::FlyCamera;
use crate::citypack::STREAM_WORLD_OFFSET;
use crate::cloud_shadow::{CloudShadowExtension, CloudShadowMaterial};
use crate::geology::Geology;
use crate::tree_canopy::{
    CELL_M, COLUMN_SINK_M, COLUMN_WIDTH, CanopyColumn, CanopyDataset, TILE_M, TileKey, TreeCanopy,
    TreeCanopyAssets, next_admit_candidates,
};
use crate::trees::{LOAD_M, TreeVisual, UNLOAD_M};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DebugMode {
    #[default]
    Off,
    Ring,
    Stream,
    Lod,
}

impl DebugMode {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Ring,
            Self::Ring => Self::Stream,
            Self::Stream => Self::Lod,
            Self::Lod => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::Ring => "V0 ring",
            Self::Stream => "V1 stream",
            Self::Lod => "V2 LOD",
        }
    }

    pub fn from_arg(value: &str) -> Self {
        match value.trim() {
            "0" => Self::Ring,
            "1" => Self::Stream,
            "2" => Self::Lod,
            _ => Self::Off,
        }
    }
}

#[derive(Resource, Debug, Default)]
pub struct DebugView {
    pub mode: DebugMode,
    /// The view whose materials are currently applied.
    pub applied: DebugMode,
    /// V0 preview columns for the next-admit tiles (debug-only; never counted
    /// in the cap or C1 telemetry).
    pub previews: Vec<Entity>,
    preview_age: f32,
}

/// A V0 preview column: the occupancy of a tile the ring would admit next.
#[derive(Component)]
pub struct CanopyPreviewColumn {
    pub tile: TileKey,
}

/// The stationing-panel row that shows the active debug view.
#[derive(Component)]
pub struct DebugViewLabel;

#[derive(Resource)]
pub struct DebugMaterials {
    pub pressure: Handle<CloudShadowMaterial>,
    pub next: Handle<CloudShadowMaterial>,
    pub stream_in: Handle<StandardMaterial>,
    pub stream_far: Handle<StandardMaterial>,
    pub stream_out: Handle<StandardMaterial>,
    pub lod_near: Handle<StandardMaterial>,
    pub lod_mid: Handle<StandardMaterial>,
    pub lod_far: Handle<StandardMaterial>,
}

impl FromWorld for DebugMaterials {
    fn from_world(world: &mut World) -> Self {
        let (stream_in, stream_far, stream_out, lod_near, lod_mid, lod_far) = {
            let mut materials = world.resource_mut::<Assets<StandardMaterial>>();
            let mut make = |color: Color| {
                materials.add(StandardMaterial {
                    base_color: color,
                    unlit: true,
                    ..default()
                })
            };
            (
                make(Color::srgb(0.08, 0.92, 0.24)),
                make(Color::srgb(0.95, 0.86, 0.10)),
                make(Color::srgb(0.62, 0.22, 1.0)),
                make(Color::srgb(1.0, 0.10, 0.08)),
                make(Color::srgb(1.0, 0.88, 0.08)),
                make(Color::srgb(0.12, 0.36, 1.0)),
            )
        };
        let (pressure, next) = {
            let mut materials = world.resource_mut::<Assets<CloudShadowMaterial>>();
            let mut make = |color: Color| {
                materials.add(CloudShadowMaterial {
                    base: StandardMaterial {
                        base_color: color,
                        unlit: true,
                        ..default()
                    },
                    extension: CloudShadowExtension::default(),
                })
            };
            (
                make(Color::srgb(1.0, 0.48, 0.03)),
                make(Color::srgb(0.0, 0.86, 1.0)),
            )
        };
        Self {
            pressure,
            next,
            stream_in,
            stream_far,
            stream_out,
            lod_near,
            lod_mid,
            lod_far,
        }
    }
}

pub struct TreeDebugPlugin;

impl Plugin for TreeDebugPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<DebugView>()
            .init_resource::<DebugMaterials>()
            .add_systems(Startup, debug_view_startup)
            .add_systems(
                Update,
                (cycle_debug_keys, apply_debug_view)
                    .chain()
                    .after(crate::trees::TreeVisualSet),
            );
    }
}

fn debug_view_startup(mut view: ResMut<DebugView>) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Ok(raw) = std::env::var("SEATTLE_DEBUG_VIEW") {
            view.mode = DebugMode::from_arg(&raw);
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(window) = web_sys::window()
            && let Ok(search) = window.location().search()
        {
            for pair in search.trim_start_matches('?').split('&') {
                if let Some(value) = pair.strip_prefix("debug_view=") {
                    view.mode = DebugMode::from_arg(value);
                }
            }
        }
    }
}

fn cycle_debug_keys(keys: Res<ButtonInput<KeyCode>>, mut view: ResMut<DebugView>) {
    if keys.just_pressed(KeyCode::Backslash) {
        view.mode = view.mode.next();
    }
}

/// The material layer. It is deliberately exclusive and early-outs when the
/// view is OFF, so debug-OFF frames pay only the key check (the perf guard
/// compares against the seattle-c1 tag).
pub fn apply_debug_view(world: &mut World) {
    let Some((mode, applied)) = world
        .get_resource::<DebugView>()
        .map(|view| (view.mode, view.applied))
    else {
        return;
    };
    if mode == DebugMode::Off && applied == DebugMode::Off {
        return;
    }
    if let Some((near, mid, far, stream_in, stream_far, stream_out)) =
        world.get_resource::<DebugMaterials>().map(|debug| {
            (
                debug.lod_near.clone(),
                debug.lod_mid.clone(),
                debug.lod_far.clone(),
                debug.stream_in.clone(),
                debug.stream_far.clone(),
                debug.stream_out.clone(),
            )
        })
    {
        let lod_materials = [near, mid, far];
        let camera_world = world
            .query_filtered::<&Transform, With<FlyCamera>>()
            .single(world)
            .ok()
            .map(|transform| transform.translation);
        let camera_pack =
            camera_world.map(|position| [position.x - STREAM_WORLD_OFFSET, position.z]);
        let node_centers: Vec<[f32; 2]> = world
            .get_resource::<Geology>()
            .map(|geology| geology.pack.nodes.iter().map(|node| node.center).collect())
            .unwrap_or_default();
        let tree_assets = world.remove_resource::<crate::trees::TreeAssets>();
        let mut trees = world.query::<(
            &TreeVisual,
            &Transform,
            Option<&mut Mesh3d>,
            &mut MeshMaterial3d<StandardMaterial>,
        )>();
        for (visual, transform, mesh, mut material) in trees.iter_mut(world) {
            let target = match mode {
                DebugMode::Lod => lod_materials[(visual.lod as usize).min(2)].clone(),
                DebugMode::Stream => {
                    let distance = if let (Some(center), Some(node)) =
                        (camera_pack, node_centers.get(visual.node))
                    {
                        (node[0] - center[0]).hypot(node[1] - center[1])
                    } else if let Some(camera) = camera_world {
                        let tree = Vec2::new(transform.translation.x, transform.translation.z);
                        let eye = Vec2::new(camera.x, camera.z);
                        tree.distance(eye)
                    } else {
                        0.0
                    };
                    if distance < LOAD_M {
                        stream_in.clone()
                    } else if distance < UNLOAD_M {
                        stream_far.clone()
                    } else {
                        stream_out.clone()
                    }
                }
                _ => visual.base_material.clone(),
            };
            if material.0 != target {
                material.0 = target;
            }
            if let Some(mut mesh) = mesh
                && let Some(assets) = tree_assets.as_ref()
            {
                let target = if matches!(mode, DebugMode::Lod | DebugMode::Stream) {
                    assets.debug_mesh(visual.species, visual.tint, visual.lod)
                } else {
                    assets.mesh(visual.species, visual.tint, visual.lod)
                };
                if mesh.0 != target {
                    mesh.0 = target;
                }
            }
        }
        if let Some(assets) = tree_assets {
            world.insert_resource(assets);
        }
    }
    if mode == DebugMode::Ring {
        let pressure = world
            .get_resource::<TreeCanopy>()
            .map(TreeCanopy::cap_pressure)
            .unwrap_or(false);
        if let Some(pressure_material) = world
            .get_resource::<DebugMaterials>()
            .map(|debug| debug.pressure.clone())
        {
            let mut canopy =
                world.query::<(&CanopyColumn, &mut MeshMaterial3d<CloudShadowMaterial>)>();
            for (column, mut material) in canopy.iter_mut(world) {
                let target = if pressure {
                    pressure_material.clone()
                } else {
                    column.base_material.clone()
                };
                if material.0 != target {
                    material.0 = target;
                }
            }
        }
        refresh_previews(world, applied != DebugMode::Ring);
    } else if applied == DebugMode::Ring {
        let old = world
            .get_resource_mut::<DebugView>()
            .map(|mut view| std::mem::take(&mut view.previews))
            .unwrap_or_default();
        for entity in old {
            let _ = world.despawn(entity);
        }
        let mut canopy = world.query::<(&CanopyColumn, &mut MeshMaterial3d<CloudShadowMaterial>)>();
        for (column, mut material) in canopy.iter_mut(world) {
            if material.0 != column.base_material {
                material.0 = column.base_material.clone();
            }
        }
    }
    if let Some(mut view) = world.get_resource_mut::<DebugView>() {
        view.applied = mode;
    }
}

fn refresh_previews(world: &mut World, force: bool) {
    let dt = world
        .get_resource::<Time<Real>>()
        .map(|time| time.delta_secs())
        .unwrap_or(0.016);
    {
        let mut view = world
            .get_resource_mut::<DebugView>()
            .expect("debug view resource");
        view.preview_age += dt;
        if !force && view.preview_age < 0.5 {
            return;
        }
        view.preview_age = 0.0;
    }
    let center = world
        .query_filtered::<&Transform, With<FlyCamera>>()
        .single(world)
        .ok()
        .map(|transform| {
            [
                transform.translation.x - STREAM_WORLD_OFFSET,
                transform.translation.z,
            ]
        });
    let Some(center) = center else {
        return;
    };
    let Some(next_material) = world
        .get_resource::<DebugMaterials>()
        .map(|debug| debug.next.clone())
    else {
        return;
    };
    let live: HashSet<TileKey> = world
        .get_resource::<TreeCanopy>()
        .map(|canopy| canopy.live_tiles().map(|(key, _columns)| key).collect())
        .unwrap_or_default();
    // Materialise the preview transforms while the dataset/assets/DEM are
    // borrowed, then spawn after those borrows end.
    let (mesh, preview_columns) = {
        let Some(dataset) = world.get_resource::<CanopyDataset>() else {
            return;
        };
        let Some(assets) = world.get_resource::<TreeCanopyAssets>() else {
            return;
        };
        let Some(geology) = world.get_resource::<Geology>() else {
            return;
        };
        let candidates = next_admit_candidates(dataset, |key| live.contains(&key), center, 8);
        let mut columns = Vec::new();
        for (key, _columns) in candidates {
            let Some(records) = dataset.tile(key) else {
                continue;
            };
            for record in records {
                let world_x = key.x as f32 * TILE_M + (record.col_x as f32 + 0.5) * CELL_M;
                let world_z = key.z as f32 * TILE_M + (record.col_z as f32 + 0.5) * CELL_M;
                let ground = geology.dem.height(world_x, world_z);
                let height = (record.height_cm as f32 / 100.0).max(2.0);
                columns.push((key, world_x, ground, world_z, height));
            }
        }
        (assets.mesh.clone(), columns)
    };
    let old = world
        .get_resource_mut::<DebugView>()
        .map(|mut view| std::mem::take(&mut view.previews))
        .unwrap_or_default();
    for entity in old {
        let _ = world.despawn(entity);
    }
    let mut spawned = Vec::new();
    for (key, world_x, ground, world_z, height) in preview_columns {
        let entity = world
            .spawn((
                CanopyPreviewColumn { tile: key },
                Mesh3d(mesh.clone()),
                MeshMaterial3d(next_material.clone()),
                Transform::from_xyz(
                    world_x + STREAM_WORLD_OFFSET,
                    ground + height * 0.5 - COLUMN_SINK_M,
                    world_z,
                )
                .with_scale(Vec3::new(COLUMN_WIDTH, height, COLUMN_WIDTH)),
                NotShadowCaster,
                Name::new("canopy preview"),
            ))
            .id();
        spawned.push(entity);
    }
    if let Some(mut view) = world.get_resource_mut::<DebugView>() {
        view.previews = spawned;
    }
}
