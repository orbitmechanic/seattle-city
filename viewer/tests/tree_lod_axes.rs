//! LOD distance axes: ground tree under an overhead camera must classify by
//! horizontal (XZ) distance, not altitude.

use bevy::prelude::{Vec2, Vec3};
use seattle_viewer::trees::{lod_for, lod_for_footprint, xz_distance};

#[test]
fn overhead_camera_uses_horizontal_distance() {
    let tree = Vec3::new(0.0, 0.0, 0.0);
    let camera = Vec3::new(0.0, 210.0, 0.0);
    assert_eq!(xz_distance(tree, camera), 0.0);
    assert_eq!(lod_for(xz_distance(tree, camera)), 0);
    assert_eq!(
        lod_for_footprint(20.0, xz_distance(tree, camera), 70f32.to_radians(), 900.0),
        0
    );

    // Same camera, a tree 300 m horizontally away is far.
    let tree = Vec3::new(300.0, 0.0, 0.0);
    assert!((xz_distance(tree, camera) - 300.0).abs() < 1.0e-3);
    assert_eq!(lod_for(xz_distance(tree, camera)), 2);

    // The old truncate() pair was (x, y): tree (300, 0) vs camera (0, 210).
    let old_xy = Vec2::new(300.0, 0.0).distance(Vec2::new(0.0, 210.0));
    assert!((old_xy - xz_distance(tree, camera)).abs() > 1.0);
}
