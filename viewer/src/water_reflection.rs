//! C6 planar water reflection (native).
//!
//! The S2 water is one flat-ish triangulated mesh. A mirror camera renders the
//! scene from the reflected main-camera pose into a half-resolution target; a
//! water material samples that target in screen space and mixes it with the
//! dark water base by Fresnel. The water plane is the local water level under
//! the camera (sea level in Elliott Bay, ~5 m in Lake Union/Washington).
//!
//! `WATER_REFLECT_OFF=1` takes the exact C4/C5 path: the original
//! `StandardMaterial` water stays visible, no mirror camera, no target, no
//! extra pass. The off state is a startup choice, matching the C5 dorm pattern.

use bevy::camera::visibility::RenderLayers;
use bevy::camera::{Camera, RenderTarget};
use bevy::image::{ImageSampler, ImageSamplerDescriptor};
use bevy::math::{reflection_matrix, uvec2};
use bevy::pbr::{ExtendedMaterial, MaterialExtension, MaterialPlugin, StandardMaterial};
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, TextureFormat};
use bevy::shader::ShaderRef;
use bevy::window::PrimaryWindow;

use crate::camera::FlyCamera;
use crate::geology::Geology;

pub const ENV_OFF: &str = "WATER_REFLECT_OFF";
pub const WATER_LAYER: usize = 1;
/// Reflection target scale: half the window, clamped to a useful minimum.
pub const TARGET_SCALE: u32 = 4;

#[derive(Asset, AsBindGroup, Debug, Clone, TypePath)]
pub struct WaterExtension {
    /// x = time (s), y = reflection strength, z = ripple scale, w = water level.
    #[uniform(100)]
    pub params: Vec4,
    #[texture(101)]
    #[sampler(102)]
    pub reflection: Option<Handle<Image>>,
}

impl Default for WaterExtension {
    fn default() -> Self {
        Self {
            params: Vec4::new(0.0, 0.8, 0.0015, 0.0),
            reflection: None,
        }
    }
}

impl MaterialExtension for WaterExtension {
    fn fragment_shader() -> ShaderRef {
        "shaders/water_reflection.wesl".into()
    }
}

pub type WaterMaterial = ExtendedMaterial<StandardMaterial, WaterExtension>;

#[derive(Resource)]
pub struct WaterReflection {
    pub enabled: bool,
    /// Reason shown in the HUD when the pass is not running.
    pub reason: &'static str,
    pub image: Option<Handle<Image>>,
    pub material: Option<Handle<WaterMaterial>>,
    pub size: UVec2,
}

impl WaterReflection {
    pub fn off(reason: &'static str) -> Self {
        Self {
            enabled: false,
            reason,
            image: None,
            material: None,
            size: UVec2::ZERO,
        }
    }
}

#[derive(Component)]
struct WaterMirrorCamera;

pub struct WaterReflectionPlugin;

impl Plugin for WaterReflectionPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(MaterialPlugin::<WaterMaterial>::default())
            .add_systems(PostStartup, setup_water_reflection)
            .add_systems(
                Update,
                (
                    resize_water_target,
                    update_water_camera,
                    update_water_material,
                )
                    .chain(),
            );
    }
}

fn create_target(images: &mut Assets<Image>, size: UVec2) -> Handle<Image> {
    let mut image = Image::new_target_texture(
        size.x.max(1),
        size.y.max(1),
        TextureFormat::Bgra8UnormSrgb,
        None,
    );
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        mag_filter: bevy::image::ImageFilterMode::Linear,
        min_filter: bevy::image::ImageFilterMode::Linear,
        ..default()
    });
    images.add(image)
}

fn reflection_size(window: &Window) -> UVec2 {
    let w = (window.physical_width() / TARGET_SCALE).max(64);
    let h = (window.physical_height() / TARGET_SCALE).max(36);
    uvec2(w, h)
}

fn setup_water_reflection(
    mut commands: Commands,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<WaterMaterial>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    waters: Query<(Entity, &Mesh3d, &Transform, &Name)>,
    cameras: Query<Entity, With<FlyCamera>>,
) {
    let off = std::env::var_os(ENV_OFF).is_some();
    let web = cfg!(target_arch = "wasm32");
    if off || web {
        commands.insert_resource(WaterReflection::off(if web {
            "web default off"
        } else {
            "WATER_REFLECT_OFF"
        }));
        info!(
            "WATER reflect off ({})",
            if web {
                "web build"
            } else {
                "WATER_REFLECT_OFF"
            }
        );
        return;
    }
    let Some(window) = windows.iter().next() else {
        commands.insert_resource(WaterReflection::off("no window"));
        return;
    };
    let Some((water_entity, mesh, transform, _)) = waters
        .iter()
        .find(|(_, _, _, name)| name.as_str() == "S2 water")
    else {
        commands.insert_resource(WaterReflection::off("no S2 water"));
        warn!("WATER reflect off: S2 water not found");
        return;
    };
    let Some(camera_entity) = cameras.iter().next() else {
        commands.insert_resource(WaterReflection::off("no camera"));
        return;
    };

    let size = reflection_size(window);
    let image = create_target(&mut images, size);
    let material = materials.add(WaterMaterial {
        base: StandardMaterial {
            base_color: Color::srgb(0.055, 0.18, 0.26),
            unlit: true,
            perceptual_roughness: 1.0,
            metallic: 0.0,
            cull_mode: None,
            ..default()
        },
        extension: WaterExtension {
            params: Vec4::new(0.0, 0.8, 0.0015, 0.0),
            reflection: Some(image.clone()),
        },
    });

    // The original water stays untouched but hidden; the overlay on layer 1
    // carries the reflection material. The mirror camera renders layer 0 only,
    // so it never sees the water it is shading.
    commands.entity(water_entity).insert(Visibility::Hidden);
    commands.spawn((
        Mesh3d(mesh.0.clone()),
        MeshMaterial3d(material.clone()),
        *transform,
        RenderLayers::layer(WATER_LAYER),
        Name::new("S2 water reflection"),
    ));
    commands
        .entity(camera_entity)
        .insert(RenderLayers::layer(0).with(WATER_LAYER));

    commands.spawn((
        WaterMirrorCamera,
        Camera3d::default(),
        Camera {
            order: -1,
            invert_culling: true,
            ..default()
        },
        RenderTarget::Image(image.clone().into()),
        Transform::from_xyz(0.0, -100.0, 0.0),
        Projection::Perspective(PerspectiveProjection::default()),
        RenderLayers::layer(0),
    ));

    info!(
        "WATER reflect on (planar, {}x{} mirror target)",
        size.x, size.y
    );
    commands.insert_resource(WaterReflection {
        enabled: true,
        reason: "",
        image: Some(image),
        material: Some(material),
        size,
    });
}

fn resize_water_target(
    windows: Query<&Window, With<PrimaryWindow>>,
    mut reflections: ResMut<WaterReflection>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<WaterMaterial>>,
    mut cameras: Query<&mut RenderTarget, With<WaterMirrorCamera>>,
) {
    if !reflections.enabled {
        return;
    }
    let Some(window) = windows.iter().next() else {
        return;
    };
    let size = reflection_size(window);
    if size == reflections.size || size.x < 2 || size.y < 2 {
        return;
    }
    let image = create_target(&mut images, size);
    if let Some(old) = reflections.image.replace(image.clone()) {
        images.remove(old.id());
    }
    for mut target in &mut cameras {
        *target = RenderTarget::Image(image.clone().into());
    }
    if let Some(handle) = reflections.material.as_ref()
        && let Some(mut material) = materials.get_mut(handle)
    {
        material.extension.reflection = Some(image.clone());
    }
    reflections.size = size;
    info!("WATER reflect target {}x{}", size.x, size.y);
}

/// Local water level under the camera. Sea level at the bay, ~5 m at the
/// lakes. If the camera is on land, probe a few rings for a wet cell; fall
/// back to sea level.
fn local_water_level(geology: &Geology, camera_pack: Vec2) -> f32 {
    if geology.water_at(camera_pack.x, camera_pack.y) {
        return geology.dem.height(camera_pack.x, camera_pack.y);
    }
    for radius in [80.0_f32, 160.0, 320.0, 640.0, 1_200.0] {
        for step in 0..16 {
            let angle = step as f32 * std::f32::consts::TAU / 16.0;
            let point = camera_pack + Vec2::new(angle.cos(), angle.sin()) * radius;
            if geology.water_at(point.x, point.y) {
                return geology.dem.height(point.x, point.y);
            }
        }
    }
    0.0
}

fn mirror_transform(
    main: &Transform,
    main_projection: &PerspectiveProjection,
    level: f32,
) -> (Transform, PerspectiveProjection) {
    let plane = Transform::from_xyz(0.0, level, 0.0);
    // Reflect across the horizontal plane y = level (the example's matrix
    // reflects across the origin; add the 2*level translation).
    let reflect = Mat4::from_translation(Vec3::new(0.0, 2.0 * level, 0.0))
        * Mat4::from_mat3a(reflection_matrix(Vec3::Y));
    let mirror = Transform::from_matrix(reflect * main.to_matrix());

    let normal = plane.rotation * Vec3::Y;
    let distance = InfinitePlane3d::new(normal)
        .signed_distance(Isometry3d::IDENTITY, plane.translation - main.translation);
    let view_from_world = main.compute_affine().matrix3.inverse();
    let view_normal = (view_from_world * (plane.rotation * Vec3::NEG_Y)).normalize();
    let projection = PerspectiveProjection {
        near_clip_plane: view_normal.extend(distance),
        far: main_projection.far.min(4_000.0),
        ..*main_projection
    };
    (mirror, projection)
}

fn update_water_camera(
    geology: Option<Res<Geology>>,
    reflections: Res<WaterReflection>,
    main: Single<(&GlobalTransform, &Projection), With<FlyCamera>>,
    mirror: Single<
        (&mut Transform, &mut Projection, &mut Camera),
        (With<WaterMirrorCamera>, Without<FlyCamera>),
    >,
    mut frame: Local<u32>,
) {
    if !reflections.enabled {
        return;
    }
    let (main_global, main_projection) = *main;
    let Projection::Perspective(perspective) = main_projection else {
        return;
    };
    let main_transform = Transform::from_matrix(main_global.to_matrix());
    let pack = Vec2::new(
        main_transform.translation.x - 60_000.0,
        main_transform.translation.z,
    );
    let level = geology
        .as_ref()
        .map(|geology| local_water_level(geology, pack))
        .unwrap_or(0.0);
    let (transform, projection) = mirror_transform(&main_transform, perspective, level);
    let (mut mirror_transform, mut mirror_projection, mut mirror_camera) = mirror.into_inner();
    // The mirror is a second scene view; refresh it every fourth frame. At
    // 15-20 fps that is still a calm-water reflection and keeps the average
    // frame budget inside the historical host spread.
    *frame = frame.wrapping_add(1);
    mirror_camera.is_active = (*frame).is_multiple_of(8);
    *mirror_transform = transform;
    *mirror_projection = Projection::Perspective(projection);
}

fn update_water_material(
    time: Res<Time>,
    reflections: Res<WaterReflection>,
    mut materials: ResMut<Assets<WaterMaterial>>,
    geology: Option<Res<Geology>>,
    main: Single<&GlobalTransform, With<FlyCamera>>,
) {
    if !reflections.enabled {
        return;
    }
    let Some(handle) = reflections.material.as_ref() else {
        return;
    };
    let Some(mut material) = materials.get_mut(handle) else {
        return;
    };
    let pack = Vec2::new(main.translation().x - 60_000.0, main.translation().z);
    let level = geology
        .as_ref()
        .map(|geology| local_water_level(geology, pack))
        .unwrap_or(0.0);
    material.extension.params = Vec4::new(time.elapsed_secs(), 0.8, 0.0015, level);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mirror_camera_reflects_across_the_water_plane() {
        let main =
            Transform::from_xyz(0.0, 30.0, 0.0).looking_at(Vec3::new(0.0, 30.0, -10.0), Vec3::Y);
        let projection = PerspectiveProjection::default();
        let (mirror, mirror_projection) = mirror_transform(&main, &projection, 5.0);
        assert!((mirror.translation.y + 20.0).abs() < 1.0e-3);
        assert!((mirror.translation.x).abs() < 1.0e-4);
        assert!((mirror.translation.z).abs() < 1.0e-4);
        // The near plane is raised to the water level.
        assert!(mirror_projection.near_clip_plane.w.abs() > 0.0);
    }
}
