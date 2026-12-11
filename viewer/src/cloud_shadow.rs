//! C5 world-space cloud coverage field.
//!
//! A CPU-generated R8 texture over a fixed 12 km world square. The field is the
//! same low-deck FBM/threshold the cloud discs sample, advected by the same
//! wind, so the shadow pass and the visible deck refer to one world-fixed
//! function. The texture is generated at a low, configurable rate; the C5
//! material extension samples it and scales direct sun / ambient.

use std::time::Instant;

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::pbr::{ExtendedMaterial, MaterialExtension, StandardMaterial};
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, Extent3d, TextureDimension, TextureFormat};
use bevy::shader::ShaderRef;

use crate::city_material::CityMaterial;
use crate::environment::Environment;
use crate::weather::Weather;

pub const COVERAGE_WORLD_M: f32 = 12_000.0;
/// Covers Ballard, Beacon Hill and the Wallingford slope; the camera can fly
/// past the edge and the texture clamps.
pub const COVERAGE_CENTER: Vec2 = Vec2::new(61_000.0, -2_000.0);
pub const COVERAGE_DEFAULT_SIZE: usize = 128;
pub const COVERAGE_DEFAULT_HZ: f32 = 10.0;
pub const COVERAGE_MIN_SIZE: usize = 64;
pub const COVERAGE_MAX_SIZE: usize = 512;
pub const COVERAGE_MIN_HZ: f32 = 1.0;
pub const COVERAGE_MAX_HZ: f32 = 30.0;
/// The low overcast deck these parameters were read from.
pub const COVERAGE_SCALE_M: f32 = 420.0;
pub const COVERAGE_DRIFT: Vec2 = Vec2::new(4.0, -6.0);

#[derive(Resource)]
pub struct CloudCoverage {
    pub image: Handle<Image>,
    pub size: usize,
    pub hz: f32,
    pub enabled: bool,
    pub last_update: f32,
    pub last_ms: f32,
    pub max_ms: f32,
    pub updates: u64,
    last_log: f32,
    lattice: Option<HashLattice>,
    pub build_ms: f32,
    pub max_build_ms: f32,
    pub lattice_builds: u64,
    pub data: Vec<u8>,
}

impl CloudCoverage {
    /// Sample the current R8 field at a world XZ point. Disabled/empty returns
    /// zero; the beam-coherence gate uses this.
    pub fn sample_at(&self, world: Vec2) -> f32 {
        if !self.enabled || self.data.is_empty() {
            return 0.0;
        }
        sample_coverage(&self.data, self.size, world)
    }

    /// xy = world centre, z = world size, w = enabled.
    pub fn params(&self) -> Vec4 {
        Vec4::new(
            COVERAGE_CENTER.x,
            COVERAGE_CENTER.y,
            COVERAGE_WORLD_M,
            if self.enabled { 1.0 } else { 0.0 },
        )
    }
}

/// Shared material extension for StandardMaterial consumers. Binding numbers
/// 100+ avoid the base StandardMaterial set (the city extension uses the same
/// convention).
#[derive(Asset, AsBindGroup, Debug, Clone, TypePath)]
pub struct CloudShadowExtension {
    #[uniform(100)]
    pub params: Vec4,
    #[texture(101)]
    #[sampler(102)]
    pub coverage: Option<Handle<Image>>,
}

impl Default for CloudShadowExtension {
    fn default() -> Self {
        Self {
            params: Vec4::ZERO,
            coverage: None,
        }
    }
}

impl MaterialExtension for CloudShadowExtension {
    fn fragment_shader() -> ShaderRef {
        "shaders/cloud_shadow.wesl".into()
    }
}

pub type CloudShadowMaterial = ExtendedMaterial<StandardMaterial, CloudShadowExtension>;

/// Extension parameters for a material created while the coverage resource is
/// available. Absent/off coverage produces a valid identity material.
pub fn shadow_extension(coverage: Option<&CloudCoverage>) -> CloudShadowExtension {
    match coverage {
        Some(coverage) => CloudShadowExtension {
            params: coverage.params(),
            coverage: Some(coverage.image.clone()),
        },
        None => CloudShadowExtension::default(),
    }
}

pub fn shadow_material(
    base: StandardMaterial,
    coverage: Option<&CloudCoverage>,
) -> CloudShadowMaterial {
    CloudShadowMaterial {
        base,
        extension: shadow_extension(coverage),
    }
}

/// Bilinear-free nearest sample of the R8 field at a world XZ point.
pub fn sample_coverage(data: &[u8], size: usize, world: Vec2) -> f32 {
    if data.is_empty() || size == 0 {
        return 0.0;
    }
    let uv = (world - COVERAGE_CENTER) / COVERAGE_WORLD_M + Vec2::splat(0.5);
    let x = (uv.x.clamp(0.0, 1.0) * (size as f32 - 1.0)).round() as usize;
    let y = (uv.y.clamp(0.0, 1.0) * (size as f32 - 1.0)).round() as usize;
    data[y.min(size - 1) * size + x.min(size - 1)] as f32 / 255.0
}

/// A beam standing inside a shadow patch is a contract violation.
pub fn beam_occluded(sample: f32) -> bool {
    sample > 0.5
}

/// Direct-sun and ambient multipliers for a 0..1 coverage sample. The shader
/// uses the same formula; tests pin the bounds.
pub fn cloud_attenuation(sample: f32) -> (f32, f32) {
    let s = sample.clamp(0.0, 1.0);
    (1.0 - 0.75 * s, 1.0 - 0.25 * s)
}

pub struct CloudCoveragePlugin;

impl Plugin for CloudCoveragePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<CloudCoverage>()
            .add_systems(Update, (update_coverage, update_cloud_shadow_activity));
    }
}

fn env_size() -> usize {
    std::env::var("CLOUD_COVERAGE_SIZE")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(COVERAGE_DEFAULT_SIZE)
        .clamp(COVERAGE_MIN_SIZE, COVERAGE_MAX_SIZE)
}

fn env_hz() -> f32 {
    std::env::var("CLOUD_COVERAGE_HZ")
        .ok()
        .and_then(|value| value.parse::<f32>().ok())
        .unwrap_or(COVERAGE_DEFAULT_HZ)
        .clamp(COVERAGE_MIN_HZ, COVERAGE_MAX_HZ)
}

impl FromWorld for CloudCoverage {
    fn from_world(world: &mut World) -> Self {
        let size = env_size();
        let hz = env_hz();
        // Opt-in: CLOUD_SHADOWS=1 enables the dormant C5 machinery. The old
        // CLOUD_SHADOWS_OFF remains a compatibility override.
        let opt_in = std::env::var("CLOUD_SHADOWS").ok();
        let enabled = cloud_shadows_opt_in(opt_in.as_deref())
            && std::env::var_os("CLOUD_SHADOWS_OFF").is_none();
        let mut images = world.resource_mut::<Assets<Image>>();
        let data = vec![0u8; size * size];
        let mut image = Image::new(
            Extent3d {
                width: size as u32,
                height: size as u32,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            data,
            TextureFormat::R8Unorm,
            RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
        );
        image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
            address_mode_u: ImageAddressMode::ClampToEdge,
            address_mode_v: ImageAddressMode::ClampToEdge,
            mag_filter: ImageFilterMode::Linear,
            min_filter: ImageFilterMode::Linear,
            mipmap_filter: ImageFilterMode::Linear,
            ..default()
        });
        let image = images.add(image);
        info!(
            "CLOUD COVERAGE: {}x{} R8 over {:.0} m at ({:.0},{:.0}), {} Hz, shadows {}",
            size,
            size,
            COVERAGE_WORLD_M,
            COVERAGE_CENTER.x,
            COVERAGE_CENTER.y,
            hz,
            if enabled {
                "on"
            } else {
                "off (CLOUD_SHADOWS=1 to enable)"
            }
        );
        Self {
            image,
            size,
            hz,
            enabled,
            last_update: f32::NEG_INFINITY,
            last_ms: 0.0,
            max_ms: 0.0,
            updates: 0,
            last_log: f32::NEG_INFINITY,
            lattice: None,
            build_ms: 0.0,
            max_build_ms: 0.0,
            lattice_builds: 0,
            data: Vec::new(),
        }
    }
}

/// C5 cloud shadows are dormant by default; `CLOUD_SHADOWS=1` opts in.
pub fn cloud_shadows_opt_in(value: Option<&str>) -> bool {
    value.is_some_and(|value| value != "0")
}

/// Night is a uniform-gated identity: params.w=0 so the material shader can
/// skip the coverage sample entirely.
pub fn cloud_shadow_active(daylight: f32, enabled: bool) -> f32 {
    if enabled && daylight > 0.05 { 1.0 } else { 0.0 }
}

fn update_cloud_shadow_activity(
    env: Res<Environment>,
    coverage: Option<Res<CloudCoverage>>,
    mut cloud_materials: ResMut<Assets<CloudShadowMaterial>>,
    mut city_materials: ResMut<Assets<CityMaterial>>,
    mut last: Local<(f32, usize, usize)>,
) {
    let active = cloud_shadow_active(
        env.daylight,
        coverage.is_some_and(|coverage| coverage.enabled),
    );
    let key = (active, cloud_materials.len(), city_materials.len());
    if *last == key {
        return;
    }
    *last = key;
    for (_, material) in cloud_materials.iter_mut() {
        material.extension.params.w = active;
    }
    for (_, material) in city_materials.iter_mut() {
        material.extension.cloud_params.w = active;
    }
}

fn update_coverage(
    time: Res<Time>,
    weather: Res<Weather>,
    env: Res<Environment>,
    mut coverage: Option<ResMut<CloudCoverage>>,
    mut images: ResMut<Assets<Image>>,
) {
    let Some(coverage) = coverage.as_mut() else {
        return;
    };
    if !coverage.enabled {
        return;
    }
    let now = time.elapsed_secs();
    if !coverage_due(coverage.last_update, now, coverage.hz) {
        return;
    }
    coverage.last_update = now;
    let wind_offset = wind_offset(weather.wind, weather.wind_kmh, COVERAGE_DRIFT, now);
    let threshold = coverage_threshold(weather.cloud_cover);
    // Sun-driven only: night is exactly zero, and a lightning flash suspends
    // the term so it cannot multiply the flash ambient.
    let sun_gate = env.daylight.clamp(0.0, 1.0) * (1.0 - weather.flash.clamp(0.0, 1.0));
    let (min, max) = coverage_bounds(
        COVERAGE_CENTER,
        COVERAGE_WORLD_M,
        COVERAGE_SCALE_M,
        wind_offset,
    );
    if coverage
        .lattice
        .as_ref()
        .is_none_or(|lattice| !lattice.covers(min, max))
    {
        let started = Instant::now();
        coverage.lattice = Some(HashLattice::build(min, max, 8));
        coverage.build_ms = started.elapsed().as_secs_f32() * 1000.0;
        coverage.max_build_ms = coverage.max_build_ms.max(coverage.build_ms);
        coverage.lattice_builds += 1;
        info!(
            "CLOUD COVERAGE: lattice rebuilt {:.2} ms (build {})",
            coverage.build_ms, coverage.lattice_builds
        );
    }
    let started = Instant::now();
    let bytes = render_coverage(
        coverage.size,
        COVERAGE_CENTER,
        COVERAGE_WORLD_M,
        COVERAGE_SCALE_M,
        wind_offset,
        threshold,
        sun_gate,
        coverage.lattice.as_ref().expect("coverage lattice"),
    );
    let field_max = bytes.iter().copied().max().unwrap_or(0);
    coverage.data = bytes.clone();
    let ms = started.elapsed().as_secs_f32() * 1000.0;
    coverage.last_ms = ms;
    coverage.max_ms = coverage.max_ms.max(ms);
    coverage.updates += 1;
    if let Some(mut image) = images.get_mut(&coverage.image) {
        image.data = Some(bytes);
    }
    if now - coverage.last_log >= 2.0 {
        coverage.last_log = now;
        info!(
            "CLOUD COVERAGE: render {:.2} ms (max {:.2} ms), field_max {}, lattice_build {:.2} ms (max {:.2} ms, builds {}) at {}x{} {} Hz, updates {}",
            coverage.last_ms,
            coverage.max_ms,
            field_max,
            coverage.build_ms,
            coverage.max_build_ms,
            coverage.lattice_builds,
            coverage.size,
            coverage.size,
            coverage.hz,
            coverage.updates
        );
    }
}

/// The integer hash lattice, reused across updates. The wind offset moves
/// slowly, so a lattice built with a margin lasts many minutes.
struct HashLattice {
    origin: IVec2,
    width: usize,
    height: usize,
    values: Vec<f32>,
}

impl HashLattice {
    fn build(min: Vec2, max: Vec2, margin: i32) -> Self {
        let origin = IVec2::new(
            min.x.floor() as i32 - 1 - margin,
            min.y.floor() as i32 - 1 - margin,
        );
        let max_i = IVec2::new(
            max.x.ceil() as i32 + 1 + margin,
            max.y.ceil() as i32 + 1 + margin,
        );
        let width = (max_i.x - origin.x + 1).max(1) as usize;
        let height = (max_i.y - origin.y + 1).max(1) as usize;
        let mut values = vec![0.0_f32; width * height];
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8);
        let rows = height.div_ceil(threads);
        std::thread::scope(|scope| {
            for (chunk_index, chunk) in values.chunks_mut(rows * width).enumerate() {
                scope.spawn(move || {
                    for (local_y, row) in chunk.chunks_mut(width).enumerate() {
                        let y = origin.y + (chunk_index * rows + local_y) as i32;
                        for (x, slot) in row.iter_mut().enumerate() {
                            let wx = (origin.x + x as i32) as f32;
                            *slot = hash21(Vec2::new(wx, y as f32));
                        }
                    }
                });
            }
        });
        Self {
            origin,
            width,
            height,
            values,
        }
    }

    fn covers(&self, min: Vec2, max: Vec2) -> bool {
        let lo = IVec2::new(min.x.floor() as i32 - 1, min.y.floor() as i32 - 1);
        let hi = IVec2::new(max.x.ceil() as i32 + 1, max.y.ceil() as i32 + 1);
        lo.x >= self.origin.x
            && lo.y >= self.origin.y
            && hi.x < self.origin.x + self.width as i32
            && hi.y < self.origin.y + self.height as i32
    }
}

fn wind_offset(wind: Vec2, wind_kmh: f32, drift: Vec2, seconds: f32) -> Vec2 {
    (wind * (wind_kmh * 0.02) + drift) * seconds * 0.0016
}

fn coverage_threshold(cover: f32) -> f32 {
    0.80 - cover.clamp(0.0, 1.0) * 0.65
}

/// World-square FBM bounds covering every octave of both FBM calls. An affine
/// map's extrema are at the corners.
fn coverage_bounds(center: Vec2, world_size: f32, scale: f32, wind_offset: Vec2) -> (Vec2, Vec2) {
    let half = world_size * 0.5;
    let corners = [
        Vec2::new(center.x - half, center.y - half),
        Vec2::new(center.x + half, center.y - half),
        Vec2::new(center.x - half, center.y + half),
        Vec2::new(center.x + half, center.y + half),
    ];
    let p_corners: Vec<Vec2> = corners
        .iter()
        .map(|world| *world / scale + wind_offset)
        .collect();
    let args = [
        p_corners.iter().map(|p| *p * 1.45).collect::<Vec<_>>(),
        p_corners
            .iter()
            .map(|p| *p * 3.2 + Vec2::new(11.3, 7.1))
            .collect::<Vec<_>>(),
    ];
    let mut min = Vec2::splat(f32::INFINITY);
    let mut max = Vec2::splat(f32::NEG_INFINITY);
    for arg_corners in &args {
        for &arg in arg_corners {
            let mut point = arg;
            for _ in 0..3 {
                min = Vec2::new(min.x.min(point.x), min.y.min(point.y));
                max = Vec2::new(max.x.max(point.x), max.y.max(point.y));
                point = point * 2.03 + Vec2::new(1.7, 9.2);
            }
        }
    }
    (min, max)
}

#[allow(clippy::too_many_arguments)]
fn render_coverage(
    size: usize,
    center: Vec2,
    world_size: f32,
    scale: f32,
    wind_offset: Vec2,
    threshold: f32,
    sun_gate: f32,
    lattice: &HashLattice,
) -> Vec<u8> {
    let size = size.max(1);
    let step = world_size / size as f32;
    let half = world_size * 0.5;
    let mut out = vec![0u8; size * size];
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 8);
    let rows = size.div_ceil(threads);
    std::thread::scope(|scope| {
        for (chunk_index, chunk) in out.chunks_mut(rows * size).enumerate() {
            scope.spawn(move || {
                for (local_y, row) in chunk.chunks_mut(size).enumerate() {
                    let y = chunk_index * rows + local_y;
                    let world_z = center.y - half + (y as f32 + 0.5) * step;
                    for (x, slot) in row.iter_mut().enumerate() {
                        let world_x = center.x - half + (x as f32 + 0.5) * step;
                        let p = Vec2::new(world_x, world_z) / scale + wind_offset;
                        let n = fbm_grid(p * 1.45, lattice) * 0.72
                            + fbm_grid(p * 3.2 + Vec2::new(11.3, 7.1), lattice) * 0.28;
                        let s = smoothstep(threshold, threshold + 0.16, n) * sun_gate;
                        *slot = (s * 255.0).round().clamp(0.0, 255.0) as u8;
                    }
                }
            });
        }
    });
    out
}

/// Generate the R8 field. Pure and deterministic for a fixed size/center/time
/// and weather state.
#[allow(clippy::too_many_arguments)]
pub fn generate_coverage(
    size: usize,
    center: Vec2,
    world_size: f32,
    scale: f32,
    drift: Vec2,
    wind: Vec2,
    wind_kmh: f32,
    cover: f32,
    seconds: f32,
    sun_gate: f32,
) -> Vec<u8> {
    let wind_offset = wind_offset(wind, wind_kmh, drift, seconds);
    let threshold = coverage_threshold(cover);
    let (min, max) = coverage_bounds(center, world_size, scale, wind_offset);
    let lattice = HashLattice::build(min, max, 1);
    render_coverage(
        size,
        center,
        world_size,
        scale,
        wind_offset,
        threshold,
        sun_gate,
        &lattice,
    )
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn hash21(p: Vec2) -> f32 {
    let value = (p.x * 127.1 + p.y * 311.7).sin() * 43758.545;
    value - value.floor()
}

fn value_noise_grid(p: Vec2, lattice: &HashLattice) -> f32 {
    let i = p.floor();
    let f = p - i;
    let u = f * f * (Vec2::splat(3.0) - 2.0 * f);
    let ix = i.x as i32 - lattice.origin.x;
    let iy = i.y as i32 - lattice.origin.y;
    let idx = |x: i32, y: i32| (y as usize) * lattice.width + x as usize;
    let a = lattice.values[idx(ix, iy)];
    let b = lattice.values[idx(ix + 1, iy)];
    let c = lattice.values[idx(ix, iy + 1)];
    let d = lattice.values[idx(ix + 1, iy + 1)];
    let x = a + (b - a) * u.x;
    let y = c + (d - c) * u.x;
    x + (y - x) * u.y
}

fn fbm_grid(mut point: Vec2, lattice: &HashLattice) -> f32 {
    let mut value = 0.0;
    let mut amplitude = 0.5;
    for _ in 0..3 {
        value += amplitude * value_noise_grid(point, lattice);
        point = point * 2.03 + Vec2::new(1.7, 9.2);
        amplitude *= 0.5;
    }
    value
}

/// Pure update gate used by the resource and the rate test.
pub fn coverage_due(last: f32, now: f32, hz: f32) -> bool {
    now - last >= 1.0 / hz.max(0.001)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(seconds: f32, cover: f32) -> Vec<u8> {
        generate_coverage(
            32,
            Vec2::ZERO,
            12_000.0,
            COVERAGE_SCALE_M,
            COVERAGE_DRIFT,
            Vec2::new(0.3, -0.2),
            14.0,
            cover,
            seconds,
            1.0,
        )
    }

    #[test]
    fn coverage_is_deterministic() {
        assert_eq!(sample(12.0, 0.82), sample(12.0, 0.82));
    }

    #[test]
    fn coverage_moves_with_time_and_weather() {
        assert_ne!(sample(12.0, 0.82), sample(13.0, 0.82));
        assert_ne!(sample(12.0, 0.82), sample(12.0, 0.40));
    }

    #[test]
    fn coverage_values_are_bounded() {
        let data = sample(12.0, 0.82);
        assert_eq!(data.len(), 32 * 32);
        assert!(data.iter().any(|value| *value > 0));
    }

    #[test]
    fn cloud_shadows_default_off() {
        assert!(!cloud_shadows_opt_in(None));
        assert!(!cloud_shadows_opt_in(Some("0")));
        assert!(cloud_shadows_opt_in(Some("1")));
        assert!(cloud_shadows_opt_in(Some("true")));
    }

    #[test]
    fn night_activity_is_uniform_zero() {
        assert_eq!(cloud_shadow_active(0.0, true), 0.0);
        assert_eq!(cloud_shadow_active(0.04, true), 0.0);
        assert_eq!(cloud_shadow_active(1.0, false), 0.0);
        assert_eq!(cloud_shadow_active(0.5, true), 1.0);
    }

    #[test]
    fn attenuation_bounds() {
        for sample in [0.0, 0.25, 0.5, 0.75, 1.0] {
            let (sun, ambient) = cloud_attenuation(sample);
            assert!((0.25 - 1.0e-6..=1.0).contains(&sun));
            assert!((0.75 - 1.0e-6..=1.0).contains(&ambient));
        }
        assert_eq!(cloud_attenuation(0.0), (1.0, 1.0));
        assert_eq!(cloud_attenuation(1.0), (0.25, 0.75));
        assert_eq!(cloud_attenuation(2.0), cloud_attenuation(1.0));
        assert_eq!(CloudShadowExtension::default().params, Vec4::ZERO);
    }

    #[test]
    fn coverage_sampling_and_beam_threshold() {
        let data = [0u8, 64, 128, 255];
        let size = 2;
        let min = COVERAGE_CENTER - Vec2::splat(COVERAGE_WORLD_M * 0.5);
        let max = COVERAGE_CENTER + Vec2::splat(COVERAGE_WORLD_M * 0.5);
        assert!(sample_coverage(&data, size, min) < 0.01);
        assert!(sample_coverage(&data, size, max) > 0.99);
        assert!(!beam_occluded(0.40));
        assert!(beam_occluded(0.60));
    }

    #[test]
    fn coverage_is_zero_at_night() {
        let data = generate_coverage(
            32,
            Vec2::ZERO,
            12_000.0,
            COVERAGE_SCALE_M,
            COVERAGE_DRIFT,
            Vec2::new(0.3, -0.2),
            14.0,
            0.82,
            12.0,
            0.0,
        );
        assert!(data.iter().all(|value| *value == 0));
    }

    #[test]
    fn update_rate_is_respected() {
        let hz = 10.0;
        let last = 5.0;
        assert!(!coverage_due(last, last + 0.05, hz));
        assert!(coverage_due(last, last + 0.1001, hz));
    }
}
