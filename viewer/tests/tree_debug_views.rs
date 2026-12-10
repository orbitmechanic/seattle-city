//! C2 gates: lossless debug materials, the `\` cycle, and V0's next-admit
//! candidate list reading C1's ring data.

use std::collections::HashSet;
use std::path::PathBuf;

use bevy::asset::AssetPlugin;
use bevy::prelude::*;

use seattle_viewer::camera::FlyCamera;
use seattle_viewer::cloud_shadow::{CloudShadowExtension, CloudShadowMaterial};
use seattle_viewer::tree_canopy::CanopyColumn;
use seattle_viewer::tree_canopy::{
    COLUMN_CAP, CanopyDataset, RING_MAX_M, RING_MIN_M, RING_PAD_M, TileKey, next_admit_candidates,
    ring_tiles, tile_distance,
};
use seattle_viewer::tree_debug::{
    DebugMaterials, DebugMode, DebugView, TreeDebugPlugin, apply_debug_view,
};
use seattle_viewer::trees::TreeVisual;

fn test_app() -> App {
    let mut app = App::new();
    app.add_plugins(MinimalPlugins);
    app.add_plugins(AssetPlugin::default());
    app.init_asset::<StandardMaterial>();
    app.init_asset::<CloudShadowMaterial>();
    app.init_asset::<Image>();
    app.init_resource::<DebugView>();
    app.init_resource::<DebugMaterials>();
    app
}

struct Scene {
    base: Handle<StandardMaterial>,
    base_canopy: Handle<CloudShadowMaterial>,
    near: Entity,
    far: Entity,
    out: Entity,
    canopy: Entity,
}

fn scene(app: &mut App) -> Scene {
    let base = app
        .world_mut()
        .resource_mut::<Assets<StandardMaterial>>()
        .add(StandardMaterial::default());
    let base_canopy = app
        .world_mut()
        .resource_mut::<Assets<CloudShadowMaterial>>()
        .add(CloudShadowMaterial {
            base: StandardMaterial::default(),
            extension: CloudShadowExtension::default(),
        });
    app.world_mut()
        .spawn((FlyCamera::default(), Transform::from_xyz(0.0, 100.0, 0.0)));
    let tree = |app: &mut App, distance: f32, lod: u8| {
        app.world_mut()
            .spawn((
                TreeVisual {
                    species: 0,
                    tint: 0,
                    lod,
                    node: 0,
                    base_material: base.clone(),
                },
                Transform::from_xyz(0.0, 0.0, -distance),
                MeshMaterial3d(base.clone()),
            ))
            .id()
    };
    let near = tree(app, 100.0, 0);
    let far = tree(app, 900.0, 1);
    let out = tree(app, 1_200.0, 2);
    let canopy = app
        .world_mut()
        .spawn((
            CanopyColumn {
                tile: TileKey { x: 0, z: 0 },
                base_material: base_canopy.clone(),
            },
            MeshMaterial3d(base_canopy.clone()),
        ))
        .id();
    app.insert_resource(seattle_viewer::tree_canopy::TreeCanopy::default());
    Scene {
        base,
        base_canopy,
        near,
        far,
        out,
        canopy,
    }
}

fn material(app: &App, entity: Entity) -> Handle<StandardMaterial> {
    app.world()
        .entity(entity)
        .get::<MeshMaterial3d<StandardMaterial>>()
        .expect("material")
        .0
        .clone()
}

fn canopy_material(app: &App, entity: Entity) -> Handle<CloudShadowMaterial> {
    app.world()
        .entity(entity)
        .get::<MeshMaterial3d<CloudShadowMaterial>>()
        .expect("canopy material")
        .0
        .clone()
}

fn apply(app: &mut App, mode: DebugMode) {
    app.world_mut().resource_mut::<DebugView>().mode = mode;
    apply_debug_view(app.world_mut());
}

fn move_camera(app: &mut App, x: f32, z: f32) {
    let mut camera = app
        .world_mut()
        .query_filtered::<&mut Transform, With<FlyCamera>>();
    for mut transform in camera.iter_mut(app.world_mut()) {
        transform.translation = Vec3::new(x, 100.0, z);
    }
}

#[test]
fn material_restoration_at_two_poses() {
    let mut app = test_app();
    let scene = scene(&mut app);
    let debug = app.world().resource::<DebugMaterials>();
    let near_debug = debug.lod_near.clone();
    let mid_debug = debug.lod_mid.clone();
    let far_debug = debug.lod_far.clone();
    let green = debug.stream_in.clone();
    let yellow = debug.stream_far.clone();
    let violet = debug.stream_out.clone();
    let pressure = debug.pressure.clone();

    for pose in [(0.0, 0.0), (120.0, -40.0)] {
        move_camera(&mut app, pose.0, pose.1);

        apply(&mut app, DebugMode::Lod);
        assert_eq!(material(&app, scene.near), near_debug);
        assert_eq!(material(&app, scene.far), mid_debug);
        assert_eq!(material(&app, scene.out), far_debug);
        apply(&mut app, DebugMode::Off);
        for entity in [scene.near, scene.far, scene.out] {
            assert_eq!(material(&app, entity), scene.base, "LOD restore");
        }
        assert_eq!(
            canopy_material(&app, scene.canopy),
            scene.base_canopy,
            "LOD canopy restore"
        );

        apply(&mut app, DebugMode::Stream);
        assert_eq!(material(&app, scene.near), green);
        assert_eq!(material(&app, scene.far), yellow);
        assert_eq!(material(&app, scene.out), violet);
        apply(&mut app, DebugMode::Off);
        for entity in [scene.near, scene.far, scene.out] {
            assert_eq!(material(&app, entity), scene.base, "stream restore");
        }
        assert_eq!(
            canopy_material(&app, scene.canopy),
            scene.base_canopy,
            "stream canopy restore"
        );

        // Cap pressure turns residents amber; clearing it returns them to the
        // species material.
        app.world_mut()
            .resource_mut::<seattle_viewer::tree_canopy::TreeCanopy>()
            .columns = COLUMN_CAP;
        apply(&mut app, DebugMode::Ring);
        assert_eq!(canopy_material(&app, scene.canopy), pressure);
        app.world_mut()
            .resource_mut::<seattle_viewer::tree_canopy::TreeCanopy>()
            .columns = 0;
        apply(&mut app, DebugMode::Ring);
        assert_eq!(canopy_material(&app, scene.canopy), scene.base_canopy);
        apply(&mut app, DebugMode::Off);
        for entity in [scene.near, scene.far, scene.out] {
            assert_eq!(material(&app, entity), scene.base, "ring restore");
        }
        assert_eq!(
            canopy_material(&app, scene.canopy),
            scene.base_canopy,
            "ring canopy restore"
        );
    }
}

#[test]
fn view_cycle_order() {
    let mut app = App::new();
    app.add_plugins(MinimalPlugins);
    app.add_plugins(AssetPlugin::default());
    app.init_asset::<StandardMaterial>();
    app.init_asset::<CloudShadowMaterial>();
    app.init_asset::<Image>();
    app.insert_resource(ButtonInput::<KeyCode>::default());
    app.add_plugins(TreeDebugPlugin);
    let scene = scene(&mut app);

    let mut order = Vec::new();
    for step in 0..4 {
        move_camera(&mut app, step as f32 * 30.0, -(step as f32) * 15.0);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::Backslash);
        app.update();
        order.push(app.world().resource::<DebugView>().mode);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .release(KeyCode::Backslash);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .clear();
        app.update();
    }
    assert_eq!(
        order,
        vec![
            DebugMode::Ring,
            DebugMode::Stream,
            DebugMode::Lod,
            DebugMode::Off
        ]
    );
    assert_eq!(app.world().resource::<DebugView>().mode, DebugMode::Off);
    for entity in [scene.near, scene.far, scene.out] {
        assert_eq!(material(&app, entity), scene.base, "cycle restore");
    }
    assert_eq!(
        canopy_material(&app, scene.canopy),
        scene.base_canopy,
        "cycle canopy restore"
    );
}

fn asset(relative: &str) -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

#[test]
fn heatmap_next_admit_reads_ring_data() {
    let dataset =
        CanopyDataset::open(asset("assets/datasets/seattle_canopy.bin")).expect("canopy dataset");
    let center = [-3658.0f32, -6945.0];
    let mut ring: Vec<TileKey> = ring_tiles(center)
        .into_iter()
        .filter(|key| {
            dataset
                .tile(*key)
                .is_some_and(|records| !records.is_empty())
        })
        .collect();
    ring.sort_by(|a, b| {
        tile_distance(*a, center)
            .total_cmp(&tile_distance(*b, center))
            .then_with(|| a.cmp(b))
    });
    assert!(ring.len() > 40);
    let live: HashSet<TileKey> = ring.iter().take(20).copied().collect();
    let count = 8;
    let candidates = next_admit_candidates(&dataset, |key| live.contains(&key), center, count);
    assert_eq!(candidates.len(), count);
    let expected: Vec<TileKey> = ring
        .iter()
        .copied()
        .filter(|key| !live.contains(key))
        .take(count)
        .collect();
    let got: Vec<TileKey> = candidates.iter().map(|(key, _columns)| *key).collect();
    assert_eq!(got, expected, "next-admit order must match the ring order");
    for key in got {
        assert!(!live.contains(&key));
        let distance = tile_distance(key, center);
        assert!(distance >= RING_MIN_M);
        assert!(distance <= RING_MAX_M + RING_PAD_M);
    }
}
