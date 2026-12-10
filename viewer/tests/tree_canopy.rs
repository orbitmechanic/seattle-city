//! C1 gates: script/runtime parity, ring annulus, cap enforcement, accounting
//! and the screen-footprint LOD classifier.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use bevy::prelude::*;

use seattle_viewer::citypack::CityPack;
use seattle_viewer::cloud_shadow::{CloudShadowExtension, CloudShadowMaterial};
use seattle_viewer::tree_canopy::{
    COLUMN_CAP, CanopyDataset, CanopyLightBake, GLOW_ADDITIVE_DAY_THRESHOLD,
    GLOW_ADDITIVE_STRENGTH, MAX_BAKE_MATERIALS, NEUTRAL_SHADE, RING_MAX_M, RING_MIN_M, RING_PAD_M,
    TileKey, additive_curve, additive_emissive, additive_night_gate, baked_color, bucket_fraction,
    cap_plan, quantize_shade, ring_tiles, species_color, tile_distance,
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

// ---- CANO v2 bake parity, format and quantisation gates --------------------

type Cells = HashMap<(u8, u8), (u16, u8)>;

fn aggregate_all(pack: &CityPack, trees: &TreeDataset) -> HashMap<TileKey, Cells> {
    let mut all: HashMap<TileKey, Cells> = HashMap::new();
    for (node_index, node) in pack.nodes.iter().enumerate() {
        for record in trees.read_chunk(node_index, node.center) {
            let (tile_x, tile_z, col_x, col_z) = cell_of(node.center, record.qx, record.qz);
            let height_cm = (record.height * 100.0).round() as u16;
            let species = canopy_species(record.x, record.z, record.species);
            let cells = all
                .entry(TileKey {
                    x: tile_x as i32,
                    z: tile_z as i32,
                })
                .or_default();
            match cells.get(&(col_x, col_z)) {
                Some((tallest, _)) if *tallest >= height_cm => {}
                _ => {
                    cells.insert((col_x, col_z), (height_cm, species));
                }
            }
        }
    }
    all
}

/// f64 twin of the Python `tile_stats`: same (col_z, col_x) sum order.
fn tile_stats(cells: Option<&Cells>) -> (f64, f64) {
    let Some(cells) = cells else {
        return (0.0, 0.0);
    };
    if cells.is_empty() {
        return (0.0, 0.0);
    }
    let mut ordered: Vec<((u8, u8), (u16, u8))> =
        cells.iter().map(|(cell, value)| (*cell, *value)).collect();
    ordered.sort_by_key(|((col_x, col_z), _)| (*col_z, *col_x));
    let count = ordered.len();
    let heights: f64 = ordered
        .iter()
        .map(|(_, (height_cm, _))| *height_cm as f64)
        .sum();
    (count as f64 / 256.0, heights / count as f64 / 100.0)
}

fn ao_byte(all: &HashMap<TileKey, Cells>, key: TileKey) -> u8 {
    let mut occlusion = 0.0_f64;
    for dx in -2i32..=2 {
        for dz in -2i32..=2 {
            let (density, mean_height_m) = tile_stats(all.get(&TileKey {
                x: key.x + dx,
                z: key.z + dz,
            }));
            let mass = density * (mean_height_m / 30.0);
            let weight = 1.0 / (1.0 + (dx * dx + dz * dz) as f64 / 4.0);
            occlusion += weight * mass;
        }
    }
    let openness = (1.0 - occlusion / 2.2).clamp(0.0, 1.0);
    (255.0 * openness).round() as u8
}

fn glow_byte(pack: &CityPack, all: &HashMap<TileKey, Cells>, key: TileKey) -> u8 {
    let centre_x = key.x as f64 * 140.0 + 70.0;
    let centre_z = key.z as f64 * 140.0 + 70.0;
    let mut raw = 0.0_f64;
    for node in pack.nodes.iter().filter(|node| node.level == 2) {
        let x0 = node.bounds[0] as f64;
        let z0 = node.bounds[1] as f64;
        let x1 = node.bounds[2] as f64;
        let z1 = node.bounds[3] as f64;
        let area = ((x1 - x0) * (z1 - z0)).max(1.0);
        let density = node.buildings as f64 / area;
        let height_mass = (node.mean_height_m as f64 / 32.0).clamp(0.0, 2.6);
        let dx = (x0 - centre_x).max(0.0).max(centre_x - x1);
        let dz = (z0 - centre_z).max(0.0).max(centre_z - z1);
        let kernel = 1.0 / (1.0 + (dx * dx + dz * dz) / (1_600.0 * 1_600.0));
        raw += density * 1.0e6 * height_mass * kernel;
    }
    let (density, mean_height_m) = tile_stats(all.get(&key));
    let block = (density * (mean_height_m / 15.0)).min(1.0);
    let transmission = (1.0 - 0.9 * block).max(0.0);
    let normalised = (raw / 60_000.0).clamp(0.0, 1.0);
    (255.0 * normalised.sqrt() * transmission).round() as u8
}

fn sample_keys(canopy: &CanopyDataset) -> Vec<TileKey> {
    let mut keys: Vec<TileKey> = canopy.tiles().map(|(key, _)| key).collect();
    keys.sort();
    let densest = canopy
        .tiles()
        .max_by_key(|(_key, records)| records.len())
        .map(|(key, _)| key)
        .expect("canopy tiles");
    let mut min_ao = (u8::MAX, keys[0]);
    let mut max_ao = (u8::MIN, keys[0]);
    let mut min_glow = (u8::MAX, keys[0]);
    let mut max_glow = (u8::MIN, keys[0]);
    for (key, _) in canopy.tiles() {
        let (ao, glow) = canopy.shade(key).expect("v2 shading");
        if ao < min_ao.0 {
            min_ao = (ao, key);
        }
        if ao > max_ao.0 {
            max_ao = (ao, key);
        }
        if glow < min_glow.0 {
            min_glow = (glow, key);
        }
        if glow > max_glow.0 {
            max_glow = (glow, key);
        }
    }
    let mut sample = vec![
        densest,
        min_ao.1,
        max_ao.1,
        min_glow.1,
        max_glow.1,
        keys[0],
        keys[keys.len() / 7],
        keys[keys.len() / 3],
        keys[keys.len() / 2],
        keys[keys.len() * 2 / 3],
        keys[keys.len() - 1],
    ];
    sample.sort();
    sample.dedup();
    sample
}

/// Independent f64 recomputation from the tree bin + CityPack must match the
/// baked bytes exactly. Quantisation happens at cache-key time only and is not
/// part of this comparison.
#[test]
fn sky_ao_glow_parity() {
    let canopy = canopy();
    let trees = trees();
    let pack = pack();
    let all = aggregate_all(&pack, &trees);
    let sample = sample_keys(&canopy);
    assert!(sample.len() >= 8, "sample too small: {}", sample.len());
    for key in sample {
        let baked = canopy.shade(key).expect("v2 shade");
        let ao = ao_byte(&all, key);
        let glow = glow_byte(&pack, &all, key);
        assert_eq!(
            (ao, glow),
            baked,
            "tile {key:?}: recomputed ({ao},{glow}) != baked {baked:?}"
        );
    }
}

#[test]
fn cano_v1_fallback() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"CANO");
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&14_000u16.to_le_bytes());
    bytes.push(16);
    bytes.push(5);
    bytes.extend_from_slice(&1u32.to_le_bytes());
    bytes.extend_from_slice(&1u32.to_le_bytes());
    bytes.extend_from_slice(&24u32.to_le_bytes());
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0i32.to_le_bytes());
    bytes.extend_from_slice(&0i32.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&1u32.to_le_bytes());
    bytes.push(1);
    bytes.push(2);
    bytes.extend_from_slice(&1234u16.to_le_bytes());
    bytes.push(0);
    assert_eq!(bytes.len(), 24 + 16 + 5, "v1 fixture layout");
    let dataset = CanopyDataset::from_bytes(bytes).expect("v1 file must decode");
    assert_eq!(dataset.version(), 1);
    assert_eq!(dataset.shade(TileKey { x: 0, z: 0 }), Some(NEUTRAL_SHADE));
    let records = dataset.tile(TileKey { x: 0, z: 0 }).expect("v1 tile");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].height_cm, 1234);
    assert_eq!(records[0].species, 0);

    // A truncated v2 payload is a clean error, never a panic.
    let mut truncated = std::fs::read(asset(CANOPY_PATH)).expect("canopy bytes");
    truncated.truncate(truncated.len() - 10);
    assert!(CanopyDataset::from_bytes(truncated).is_err());
}

#[test]
fn format_contract() {
    let data = std::fs::read(asset(CANOPY_PATH)).expect("canopy bytes");
    assert_eq!(&data[0..4], b"CANO");
    let version = u16::from_le_bytes([data[4], data[5]]);
    let tile_cm = u16::from_le_bytes([data[6], data[7]]);
    let cols = data[8];
    let stride = data[9];
    let tile_count = u32::from_le_bytes(data[10..14].try_into().unwrap()) as usize;
    let column_count = u32::from_le_bytes(data[14..18].try_into().unwrap()) as usize;
    let header_bytes = u32::from_le_bytes(data[18..22].try_into().unwrap()) as usize;
    assert_eq!(version, 2);
    assert_eq!(tile_cm, 14_000);
    assert_eq!(cols, 16);
    assert_eq!(stride, 5);
    assert_eq!(header_bytes, 24);
    assert_eq!(
        data.len(),
        header_bytes + tile_count * 18 + column_count * 5,
        "v2 byte accounting"
    );

    let mut expected_first = 0usize;
    let mut previous_tile: Option<(i32, i32)> = None;
    for index in 0..tile_count {
        let at = header_bytes + index * 18;
        let tile_x = i32::from_le_bytes(data[at..at + 4].try_into().unwrap());
        let tile_z = i32::from_le_bytes(data[at + 4..at + 8].try_into().unwrap());
        if let Some(previous) = previous_tile {
            assert!(
                (tile_x, tile_z) > previous,
                "tile directory not sorted at {tile_x},{tile_z}"
            );
        }
        previous_tile = Some((tile_x, tile_z));
        let first = u32::from_le_bytes(data[at + 8..at + 12].try_into().unwrap()) as usize;
        let count = u32::from_le_bytes(data[at + 12..at + 16].try_into().unwrap()) as usize;
        assert_eq!(first, expected_first, "tile column offset");
        expected_first += count;
        let _ = (data[at + 16], data[at + 17]); // sky_ao, glow are bytes by construction

        let mut previous_col: Option<(u8, u8)> = None;
        for column in 0..count {
            let base = header_bytes + tile_count * 18 + (first + column) * 5;
            let col_x = data[base];
            let col_z = data[base + 1];
            let height_cm = u16::from_le_bytes([data[base + 2], data[base + 3]]);
            let species = data[base + 4];
            assert!((col_x as usize) < 16 && (col_z as usize) < 16);
            assert!(height_cm > 0);
            assert!((species as usize) < 6);
            if let Some(previous) = previous_col {
                assert!(
                    (col_z, col_x) > previous,
                    "column directory not sorted at {col_z},{col_x}"
                );
            }
            previous_col = Some((col_z, col_x));
        }
    }
    assert_eq!(expected_first, column_count, "column accounting");
}

#[test]
fn neutral_matches_off() {
    let mut assets = Assets::<CloudShadowMaterial>::default();
    let base: [Handle<CloudShadowMaterial>; 6] = std::array::from_fn(|species| {
        assets.add(CloudShadowMaterial {
            base: StandardMaterial {
                base_color: species_color(species),
                ..default()
            },
            extension: CloudShadowExtension::default(),
        })
    });
    for daylight in [0.0_f32, 0.5, 1.0] {
        let neutral = baked_color(0, NEUTRAL_SHADE, daylight).to_linear();
        let base_color = assets
            .get(&base[0])
            .expect("base material")
            .base
            .base_color
            .to_linear();
        assert!((neutral.red - base_color.red).abs() < 1.0e-6);
        assert!((neutral.green - base_color.green).abs() < 1.0e-6);
        assert!((neutral.blue - base_color.blue).abs() < 1.0e-6);

        let mut off = CanopyLightBake::new(false, false);
        let handle = off.material_for(
            0,
            (0, 0),
            &base,
            &mut assets,
            &CloudShadowExtension::default(),
            daylight,
        );
        assert_eq!(handle, base[0], "bake off must be the neutral handle");
        assert_eq!(off.generated(), 0);

        let mut on = CanopyLightBake::new(true, false);
        let handle = on.material_for(
            0,
            NEUTRAL_SHADE,
            &base,
            &mut assets,
            &CloudShadowExtension::default(),
            daylight,
        );
        assert_eq!(handle, base[0], "neutral bytes must be the neutral handle");
        assert_eq!(on.generated(), 0);
    }

    // Additive-off is C3-exact for a non-neutral bucket: same base colour and
    // a black emissive.
    for daylight in [0.0_f32, 0.5, 1.0] {
        let mut c3 = CanopyLightBake::new(true, false);
        let handle = c3.material_for(
            0,
            (32, 32),
            &base,
            &mut assets,
            &CloudShadowExtension::default(),
            daylight,
        );
        let material = assets.get(&handle).expect("C3 material");
        let want = baked_color(0, (32, 32), daylight).to_linear();
        let got = material.base.base_color.to_linear();
        assert!((want.red - got.red).abs() < 1.0e-6);
        assert!((want.green - got.green).abs() < 1.0e-6);
        assert!((want.blue - got.blue).abs() < 1.0e-6);
        assert_eq!(
            (
                material.base.emissive.red,
                material.base.emissive.green,
                material.base.emissive.blue
            ),
            (0.0, 0.0, 0.0),
            "additive off must leave emissive black"
        );
    }
}

#[test]
fn additive_night_gate_curve_and_c3_exactness() {
    assert_eq!(additive_night_gate(0.0), 1.0);
    assert_eq!(additive_night_gate(GLOW_ADDITIVE_DAY_THRESHOLD), 0.0);
    assert_eq!(additive_night_gate(0.6), 0.0);
    assert_eq!(additive_night_gate(1.0), 0.0);
    let mid = additive_night_gate(0.25);
    assert!(mid > 0.0 && mid < 1.0, "mid-dusk gate {mid}");

    assert_eq!(additive_curve(0), 0.0);
    assert_eq!(additive_curve(2), 0.0);
    assert!(additive_curve(3) < 0.01, "qg 3 must stay near zero");
    assert_eq!(additive_curve(7), 1.0);
    let mut previous = 0.0;
    for qg in 0..=7 {
        let value = additive_curve(qg);
        assert!(value >= previous, "additive curve inverted at qg {qg}");
        previous = value;
    }

    let night = additive_emissive(7, 0.0);
    assert!(night.red > 0.0 && night.green > 0.0 && night.blue > 0.0);
    assert!(night.red <= GLOW_ADDITIVE_STRENGTH + 1.0e-6);
    assert!(night.green < night.red && night.blue < night.green);
    for daylight in [GLOW_ADDITIVE_DAY_THRESHOLD, 0.6, 1.0] {
        let day = additive_emissive(7, daylight);
        assert_eq!(
            (day.red, day.green, day.blue),
            (0.0, 0.0, 0.0),
            "additive leaked into daylight {daylight}"
        );
    }
    let forest = additive_emissive(2, 0.0);
    assert_eq!((forest.red, forest.green, forest.blue), (0.0, 0.0, 0.0));

    let mut assets = Assets::<CloudShadowMaterial>::default();
    let base: [Handle<CloudShadowMaterial>; 6] = std::array::from_fn(|species| {
        assets.add(CloudShadowMaterial {
            base: StandardMaterial {
                base_color: species_color(species),
                ..default()
            },
            extension: CloudShadowExtension::default(),
        })
    });

    let mut c3 = CanopyLightBake::new(true, false);
    let handle = c3.material_for(
        0,
        (0, 224),
        &base,
        &mut assets,
        &CloudShadowExtension::default(),
        0.0,
    );
    let c3_material = assets.get(&handle).expect("C3 material");
    let want = baked_color(0, (0, 224), 0.0).to_linear();
    let got = c3_material.base.base_color.to_linear();
    assert!((want.red - got.red).abs() < 1.0e-6);
    assert!((want.green - got.green).abs() < 1.0e-6);
    assert!((want.blue - got.blue).abs() < 1.0e-6);
    assert_eq!(c3_material.base.emissive.red, 0.0);

    let mut c4 = CanopyLightBake::new(true, true);
    let night_handle = c4.material_for(
        0,
        (0, 224),
        &base,
        &mut assets,
        &CloudShadowExtension::default(),
        0.0,
    );
    let night_material = assets.get(&night_handle).expect("C4 night material");
    assert!(night_material.base.emissive.red > 0.0);
    let day_handle = c4.material_for(
        1,
        (0, 224),
        &base,
        &mut assets,
        &CloudShadowExtension::default(),
        1.0,
    );
    let day_material = assets.get(&day_handle).expect("C4 day material");
    assert_eq!(day_material.base.emissive.red, 0.0);
}

#[test]
fn quantization_buckets_and_cache() {
    assert_eq!(quantize_shade((0, 0)), (0, 0));
    assert_eq!(quantize_shade((31, 31)), (0, 0));
    assert_eq!(quantize_shade((32, 32)), (1, 1));
    assert_eq!(quantize_shade((63, 63)), (1, 1));
    assert_eq!(quantize_shade((64, 64)), (2, 2));
    assert_eq!(quantize_shade((224, 224)), (7, 7));
    assert_eq!(quantize_shade((255, 255)), (7, 7));
    for level in 0..7 {
        let step = bucket_fraction(level + 1) - bucket_fraction(level);
        assert!((step - 1.0 / 7.0).abs() < 1.0e-6, "bucket step {level}");
    }

    // Adjacent buckets differ by exactly one step, day and night.
    let day0 = baked_color(0, (0, 255), 1.0).to_linear();
    let day1 = baked_color(0, (32, 255), 1.0).to_linear();
    let day7 = baked_color(0, (224, 255), 1.0).to_linear();
    let day_step = (day7.red - day0.red) / 7.0;
    assert!((day1.red - day0.red - day_step).abs() < 1.0e-5);
    assert!(day_step > 0.0);

    let night0 = baked_color(0, (255, 0), 0.0).to_linear();
    let night1 = baked_color(0, (255, 32), 0.0).to_linear();
    let night7 = baked_color(0, (255, 224), 0.0).to_linear();
    let night_step = (night7.red - night0.red) / 7.0;
    assert!((night1.red - night0.red - night_step).abs() < 1.0e-5);
    assert!(night_step > 0.0);

    let mut assets = Assets::<CloudShadowMaterial>::default();
    let base: [Handle<CloudShadowMaterial>; 6] = std::array::from_fn(|species| {
        assets.add(CloudShadowMaterial {
            base: StandardMaterial {
                base_color: species_color(species),
                ..default()
            },
            extension: CloudShadowExtension::default(),
        })
    });
    let mut bake = CanopyLightBake::new(true, false);
    let first = bake.material_for(
        0,
        (0, 0),
        &base,
        &mut assets,
        &CloudShadowExtension::default(),
        1.0,
    );
    let same = bake.material_for(
        0,
        (31, 31),
        &base,
        &mut assets,
        &CloudShadowExtension::default(),
        1.0,
    );
    assert_eq!(first, same, "same bucket must share a handle");
    assert_eq!(bake.generated(), 1);
    let next = bake.material_for(
        0,
        (32, 32),
        &base,
        &mut assets,
        &CloudShadowExtension::default(),
        1.0,
    );
    assert_ne!(first, next, "adjacent bucket must use another handle");
    assert_eq!(bake.generated(), 2);
    let neutral = bake.material_for(
        0,
        NEUTRAL_SHADE,
        &base,
        &mut assets,
        &CloudShadowExtension::default(),
        1.0,
    );
    assert_eq!(neutral, base[0]);
    assert_eq!(bake.generated(), 2);
}

#[test]
fn quantization_cache_caps_at_384() {
    let mut assets = Assets::<CloudShadowMaterial>::default();
    let base: [Handle<CloudShadowMaterial>; 6] = std::array::from_fn(|species| {
        assets.add(CloudShadowMaterial {
            base: StandardMaterial {
                base_color: species_color(species),
                ..default()
            },
            extension: CloudShadowExtension::default(),
        })
    });
    let mut bake = CanopyLightBake::new(true, false);
    for species in 0u8..6 {
        for qa in 0u8..8 {
            for qg in 0u8..8 {
                let shade = (qa << 5, qg << 5);
                bake.material_for(
                    species,
                    shade,
                    &base,
                    &mut assets,
                    &CloudShadowExtension::default(),
                    0.5,
                );
            }
        }
    }
    assert_eq!(bake.generated(), MAX_BAKE_MATERIALS);
    assert_eq!(bake.live_materials(), MAX_BAKE_MATERIALS);
    // Re-requesting the same buckets must not create handles.
    for species in 0u8..6 {
        for qa in 0u8..8 {
            for qg in 0u8..8 {
                bake.material_for(
                    species,
                    (qa << 5, qg << 5),
                    &base,
                    &mut assets,
                    &CloudShadowExtension::default(),
                    0.5,
                );
            }
        }
    }
    assert_eq!(bake.generated(), MAX_BAKE_MATERIALS);
}
