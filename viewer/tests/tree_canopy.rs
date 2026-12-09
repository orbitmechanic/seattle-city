//! C1 gates: script/runtime parity, ring annulus, cap enforcement, accounting
//! and the screen-footprint LOD classifier.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use seattle_viewer::citypack::CityPack;
use seattle_viewer::tree_canopy::{
    COLUMN_CAP, CanopyDataset, RING_MAX_M, RING_MIN_M, RING_PAD_M, TileKey, cap_plan, ring_tiles,
    tile_distance,
};
use seattle_viewer::trees::{
    TREES_PATH, TreeDataset, canopy_species, lod_for, lod_for_footprint, projected_px,
};

const CANOPY_PATH: &str = "assets/datasets/seattle_canopy.bin";
const PACK_PATH: &str = "assets/datasets/seattle.citypack";

fn asset(relative: &str) -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

fn trees() -> TreeDataset {
    TreeDataset::open(&asset(TREES_PATH)).expect("tree dataset")
}

fn pack() -> CityPack {
    CityPack::open(asset(PACK_PATH)).expect("citypack")
}

fn canopy() -> CanopyDataset {
    CanopyDataset::open(asset(CANOPY_PATH)).expect("canopy dataset")
}

/// The precompute and the runtime must agree on the cell split: integer
/// centimetres, `div_euclid`, 14 000 cm tiles and 875 cm cells.
fn cell_of(center: [f32; 2], qx: i16, qz: i16) -> (i64, i64, u8, u8) {
    let x_cm = (center[0] * 100.0).round() as i64 + qx as i64 * 10;
    let z_cm = (center[1] * 100.0).round() as i64 + qz as i64 * 10;
    let tile_x = x_cm.div_euclid(14_000);
    let tile_z = z_cm.div_euclid(14_000);
    let col_x = ((x_cm - tile_x * 14_000).div_euclid(875)) as u8;
    let col_z = ((z_cm - tile_z * 14_000).div_euclid(875)) as u8;
    (tile_x, tile_z, col_x, col_z)
}

/// Recompute the densest tile from `seattle_trees.bin` and require an exact
/// match with the committed CANO records (heights and species included).
#[test]
fn script_runtime_parity() {
    let canopy = canopy();
    let trees = trees();
    let pack = pack();
    let (key, records) = canopy
        .tiles()
        .max_by_key(|(_key, records)| records.len())
        .expect("canopy tiles");
    assert!(records.len() > 100, "pick a dense tile");

    let mut expected: HashMap<(u8, u8), (u16, u8)> = HashMap::new();
    for (node_index, node) in pack.nodes.iter().enumerate() {
        for record in trees.read_chunk(node_index, node.center) {
            let (tile_x, tile_z, col_x, col_z) = cell_of(node.center, record.qx, record.qz);
            if tile_x != key.x as i64 || tile_z != key.z as i64 {
                continue;
            }
            let height_cm = (record.height * 100.0).round() as u16;
            let species = canopy_species(record.x, record.z, record.species);
            let cell = (col_x, col_z);
            match expected.get(&cell) {
                Some((tallest, _)) if *tallest >= height_cm => {}
                _ => {
                    expected.insert(cell, (height_cm, species));
                }
            }
        }
    }
    let mut got: HashMap<(u8, u8), (u16, u8)> = HashMap::new();
    for record in records {
        got.insert(
            (record.col_x, record.col_z),
            (record.height_cm, record.species),
        );
    }
    assert_eq!(expected.len(), got.len(), "cell occupancy differs");
    for (cell, value) in &expected {
        assert_eq!(got.get(cell), Some(value), "record mismatch at {cell:?}");
    }
}

#[test]
fn ring_tiles_annulus() {
    let center = [0.0f32, 0.0f32];
    let tiles = ring_tiles(center);
    assert!(!tiles.is_empty());
    let mut seen = HashSet::new();
    for key in &tiles {
        assert!(seen.insert(*key), "duplicate tile {key:?}");
        let distance = tile_distance(*key, center);
        assert!(
            distance >= RING_MIN_M,
            "tile {key:?} at {distance} m is inside the real-tree ring"
        );
        assert!(
            distance <= RING_MAX_M + RING_PAD_M,
            "tile {key:?} at {distance} m is beyond the padded horizon"
        );
    }
    // Tile centres on the x axis: 70 + 140 k.
    assert!(
        !tiles.contains(&TileKey { x: 7, z: 0 }),
        "1050 m tile leaked in"
    );
    assert!(
        tiles.contains(&TileKey { x: 8, z: 0 }),
        "1190 m tile missing"
    );
    assert!(
        tiles.contains(&TileKey { x: 42, z: 0 }),
        "5950 m tile missing"
    );
    assert!(
        !tiles.contains(&TileKey { x: 43, z: 0 }),
        "6090 m tile leaked out"
    );
    assert!(
        !tiles.contains(&TileKey { x: 0, z: 0 }),
        "camera tile leaked in"
    );
}

#[test]
fn column_cap_never_exceeded() {
    // 1 500 synthetic live tiles x 40 columns = 60 000 columns, well over cap.
    let mut live: HashMap<TileKey, usize> = HashMap::new();
    for index in 0..1_500 {
        live.insert(
            TileKey {
                x: index - 750,
                z: 0,
            },
            40,
        );
    }
    let new_columns = 200;
    let (drops, fits) = cap_plan(&live, new_columns, [0.0, 0.0]);
    assert!(fits, "a 200-column tile must fit after dropping");
    assert!(!drops.is_empty());
    let dropped: usize = drops.iter().map(|key| live[key]).sum();
    assert!(
        60_000 - dropped + new_columns <= COLUMN_CAP,
        "cap exceeded after the plan"
    );
    // Drops are farthest-first: no kept tile may be farther than a dropped one.
    let nearest_drop = drops
        .iter()
        .map(|key| tile_distance(*key, [0.0, 0.0]))
        .fold(f32::INFINITY, f32::min);
    let farthest_kept = live
        .keys()
        .filter(|key| !drops.contains(key))
        .map(|key| tile_distance(*key, [0.0, 0.0]))
        .fold(0.0, f32::max);
    assert!(
        nearest_drop + 1.0e-3 >= farthest_kept,
        "kept a farther tile than a dropped one"
    );
    // A tile larger than the cap can never fit.
    let (_drops, fits) = cap_plan(&live, COLUMN_CAP + 1, [0.0, 0.0]);
    assert!(!fits);
}

#[test]
fn column_accounting() {
    let canopy = canopy();
    let trees = trees();
    let pack = pack();
    let mut records_per_tile: HashMap<TileKey, usize> = HashMap::new();
    for (node_index, node) in pack.nodes.iter().enumerate() {
        for record in trees.read_chunk(node_index, node.center) {
            let (tile_x, tile_z, _col_x, _col_z) = cell_of(node.center, record.qx, record.qz);
            *records_per_tile
                .entry(TileKey {
                    x: tile_x as i32,
                    z: tile_z as i32,
                })
                .or_default() += 1;
        }
    }
    assert_eq!(
        canopy.tile_count(),
        records_per_tile.len(),
        "sparse tile directory must contain every tile with trees"
    );
    for (key, records) in canopy.tiles() {
        let count = records_per_tile.get(&key).copied().unwrap_or(0);
        assert!(count > 0, "tile {key:?} has no source trees");
        assert!(
            records.len() <= count,
            "tile {key:?} has {} columns for {count} trees",
            records.len()
        );
        assert!(!records.is_empty(), "empty tile {key:?} emitted entities");
    }
    for key in records_per_tile.keys() {
        assert!(canopy.tile(*key).is_some(), "tile {key:?} missing");
    }
    // The aggregate also matches its own accounting.
    let total: usize = canopy.tiles().map(|(_key, records)| records.len()).sum();
    assert_eq!(total, canopy.columns());
}

#[test]
fn footprint_lod_moves_with_fov() {
    // A 12 m tree at 200 m: 70° gives ~38.6 px (mid), 30° gives ~100.8 px (near).
    let wide = lod_for_footprint(12.0, 200.0, 70f32.to_radians(), 900.0);
    let narrow = lod_for_footprint(12.0, 200.0, 30f32.to_radians(), 900.0);
    assert_eq!(wide, 1, "wide FOV should classify mid at 200 m");
    assert_eq!(narrow, 0, "narrow FOV should promote to near at 200 m");
    assert!(narrow <= wide, "narrower FOV must never demote");
    // As the FOV widens the tree shrinks, so the tier can only stay or drop.
    let mut previous = 0u8;
    for step in 0..=10 {
        let fov = (10.0 + step as f32 * 10.0).to_radians();
        let lod = lod_for_footprint(20.0, 300.0, fov, 900.0);
        assert!(lod >= previous, "pixel LOD inverted at {fov} rad");
        previous = lod;
    }
    // Pixels and thresholds are consistent, and the distance ladder is untouched.
    let px = projected_px(12.0, 200.0, 70f32.to_radians(), 900.0);
    assert!((px - 38.56).abs() < 0.1, "projected px was {px}");
    assert_eq!(lod_for(0.0), 0);
    assert_eq!(lod_for(1_000.0), 2);
}
