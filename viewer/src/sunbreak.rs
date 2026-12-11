//! Sunbreak: a positive overcast-weather event.
//!
//! The state machine is pure and clock-driven. A sunbreak is a warm,
//! unshadowed pool of three spot lights that fades in over 20 sim minutes,
//! drifts with the wind, breathes with seeded dapple noise, and fades out over
//! 20 sim minutes. It is deliberately independent of the cloud-shadow
//! coverage texture.
//!
//! Spawn is gated on overcast-class weather with a sun above the horizon:
//! storms, rain, snow and night stay dormant. The pool is picked 1.5-4 km
//! ahead of the camera over loaded, dry terrain and snapped to the DEM.
//!
//! `SUNBREAKS_OFF=1` is the launch-time kill switch. It prevents any spawn and
//! fades an active pool over ten real seconds, so shutting the feature off can
//! never pop the scene. `SUNBREAK_INTENSITY` is the lumens at the 800 m cloud
//! base reference distance; the ground illuminance is held constant as the sun
//! lowers.

use bevy::{camera::visibility::NoFrustumCulling, prelude::*};

use crate::camera::FlyCamera;
use crate::clock::SimClock;
use crate::environment::{Environment, SunLight};
use crate::geology::Geology;
use crate::weather::Weather;

pub const FADE_MIN: f32 = 20.0;
pub const ACTIVE_MIN_MIN: f32 = 25.0;
pub const ACTIVE_MAX_MIN: f32 = 40.0;
pub const IDLE_MIN: f32 = 2.0;
pub const IDLE_MAX_MIN: f32 = 4.0;
/// Real-time kill fade. Deliberately wall-clock: the sim may be paused or
/// running at 60x, and the switch must always take about ten seconds.
pub const KILL_FADE_SECS: f32 = 10.0;
pub const CLOUD_BASE_M: f32 = 800.0;
pub const TARGET_MIN_M: f32 = 1_500.0;
pub const TARGET_MAX_M: f32 = 4_000.0;
/// The pool drifts at a fraction of the surface wind so one lifetime crosses a
/// couple of neighbourhoods rather than the whole city.
pub const DRIFT_SCALE: f32 = 0.08;
pub const SPOT_COUNT: usize = 3;
/// Lumens per spot at the 800 m cloud-base reference distance. Settled from
/// the Ballard overcast captures; see the C5.3 evidence.
pub const DEFAULT_INTENSITY: f32 = 500_000_000_000.0;
pub const ENV_INTENSITY: &str = "SUNBREAK_INTENSITY";
pub const ENV_OFF: &str = "SUNBREAKS_OFF";
pub const ENV_SEED: &str = "SUNBREAK_SEED";
pub const ENV_TARGET: &str = "SUNBREAK_TARGET";
pub const ENV_IDLE_MIN: &str = "SUNBREAK_IDLE_MIN";
pub const ENV_ACTIVE_MIN: &str = "SUNBREAK_ACTIVE_MIN";
pub const ENV_FORCE_ACTIVE: &str = "SUNBREAK_FORCE_ACTIVE";
pub const ENV_TRACE: &str = "SUNBREAK_TRACE";
pub const ELIGIBLE_CLOUD_COVER: f32 = 0.60;
pub const ELIGIBLE_SUN_ALT: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Dormant,
    FadingIn,
    Active,
    FadingOut,
}

#[derive(Clone, Debug)]
pub struct SunbreakModel {
    pub phase: Phase,
    /// Sim minutes inside the current envelope phase.
    pub phase_elapsed: f32,
    pub intensity: f32,
    pub active_duration: f32,
    pub idle_remaining: f32,
    pub seed: u32,
    /// Pack-relative ground target.
    pub target: Vec2,
    fade_duration: f32,
    /// Remaining real seconds of a kill fade; zero when not killing.
    kill_fade: f32,
    kill_from: f32,
}

impl SunbreakModel {
    pub fn new(seed: u32) -> Self {
        let mut rng = seed | 1;
        let idle = IDLE_MIN + rand01(&mut rng) * (IDLE_MAX_MIN - IDLE_MIN);
        Self {
            phase: Phase::Dormant,
            phase_elapsed: 0.0,
            intensity: 0.0,
            active_duration: ACTIVE_MIN_MIN,
            idle_remaining: idle,
            seed,
            target: Vec2::ZERO,
            fade_duration: FADE_MIN,
            kill_fade: 0.0,
            kill_from: 0.0,
        }
    }

    fn roll_active(&mut self) {
        let mut rng = self.seed ^ 0x9E37_79B9;
        self.active_duration =
            ACTIVE_MIN_MIN + rand01(&mut rng) * (ACTIVE_MAX_MIN - ACTIVE_MIN_MIN);
    }

    fn enter_fade_out(&mut self, duration: f32) {
        let current = self.intensity.clamp(0.0, 1.0);
        let duration = duration.max(0.01);
        self.phase = Phase::FadingOut;
        self.fade_duration = duration;
        self.kill_fade = 0.0;
        self.kill_from = 0.0;
        // Cosine inverse keeps the envelope continuous when weather closes
        // mid fade-in: there is no step at the hand-over.
        self.phase_elapsed =
            (2.0 * current - 1.0).clamp(-1.0, 1.0).acos() / std::f32::consts::PI * duration;
    }

    fn enter_kill_fade(&mut self) {
        self.phase = Phase::FadingOut;
        self.kill_from = self.intensity.clamp(0.0, 1.0);
        self.kill_fade = KILL_FADE_SECS;
        self.fade_duration = FADE_MIN;
        self.phase_elapsed = 0.0;
    }

    /// Advance by signed sim minutes plus a real-time delta for the kill
    /// switch. Returns true on the Dormant -> FadingIn transition so the
    /// caller can choose a ground target.
    pub fn step(&mut self, dt_min: f32, dt_secs: f32, eligible: bool, kill: bool) -> bool {
        let clock_moving = dt_min.abs() >= 1.0e-4;
        let real_moving = dt_secs.abs() >= 1.0e-4;
        if !clock_moving && !real_moving {
            return false;
        }

        if kill && self.kill_fade <= 0.0 && matches!(self.phase, Phase::FadingIn | Phase::Active) {
            self.enter_kill_fade();
        } else if kill && self.kill_fade <= 0.0 && self.phase == Phase::FadingOut {
            // Shorten a normal weather fade when the switch is thrown.
            self.kill_from = self.intensity.clamp(0.0, 1.0);
            self.kill_fade = KILL_FADE_SECS;
        } else if !eligible
            && self.kill_fade <= 0.0
            && matches!(self.phase, Phase::FadingIn | Phase::Active)
        {
            self.enter_fade_out(FADE_MIN);
        }

        match self.phase {
            Phase::Dormant => {
                self.intensity = 0.0;
                if eligible && !kill && dt_min > 0.0 {
                    self.idle_remaining -= dt_min;
                    if self.idle_remaining <= 0.0 {
                        self.phase = Phase::FadingIn;
                        self.phase_elapsed = 0.0;
                        self.intensity = 0.0;
                        self.roll_active();
                        return true;
                    }
                }
                false
            }
            Phase::FadingIn => {
                if clock_moving {
                    self.phase_elapsed += dt_min;
                    if self.phase_elapsed <= 0.0 && dt_min < 0.0 {
                        self.phase = Phase::Dormant;
                        self.phase_elapsed = 0.0;
                        self.intensity = 0.0;
                    } else if self.phase_elapsed >= self.fade_duration {
                        self.phase = Phase::Active;
                        self.phase_elapsed = 0.0;
                        self.intensity = 1.0;
                    } else {
                        self.intensity = fade_in(self.phase_elapsed, self.fade_duration);
                    }
                }
                false
            }
            Phase::Active => {
                if clock_moving {
                    self.phase_elapsed += dt_min;
                    if self.phase_elapsed <= 0.0 && dt_min < 0.0 {
                        self.phase = Phase::FadingIn;
                        self.fade_duration = FADE_MIN;
                        self.phase_elapsed = FADE_MIN;
                        self.intensity = 1.0;
                    } else if self.phase_elapsed >= self.active_duration {
                        self.phase = Phase::FadingOut;
                        self.phase_elapsed = 0.0;
                        self.intensity = 1.0;
                        self.fade_duration = FADE_MIN;
                    } else {
                        self.intensity = 1.0;
                    }
                }
                false
            }
            Phase::FadingOut => {
                if self.kill_fade > 0.0 {
                    self.kill_fade = (self.kill_fade - dt_secs.max(0.0)).max(0.0);
                    self.intensity =
                        self.kill_from * (self.kill_fade / KILL_FADE_SECS).clamp(0.0, 1.0);
                    if self.kill_fade <= 0.0 {
                        self.phase = Phase::Dormant;
                        self.phase_elapsed = 0.0;
                        self.intensity = 0.0;
                    }
                } else if clock_moving {
                    self.phase_elapsed += dt_min;
                    if self.phase_elapsed <= 0.0 && dt_min < 0.0 {
                        self.phase = Phase::Active;
                        self.phase_elapsed = 0.0;
                        self.intensity = 1.0;
                    } else if self.phase_elapsed >= self.fade_duration {
                        self.phase = Phase::Dormant;
                        self.phase_elapsed = 0.0;
                        self.intensity = 0.0;
                    } else {
                        self.intensity = fade_out(self.phase_elapsed, self.fade_duration);
                    }
                }
                false
            }
        }
    }

    /// Wind advection in metres per sim minute.
    pub fn drift(&mut self, wind: Vec2, wind_kmh: f32, dt_min: f32) {
        if self.phase == Phase::Dormant {
            return;
        }
        self.target += wind * wind_kmh * dt_min * (1000.0 / 60.0) * DRIFT_SCALE;
    }
}

pub fn sunbreak_eligible(
    cloud_cover: f32,
    storm: f32,
    precipitation: f32,
    sun_altitude_deg: f32,
) -> bool {
    cloud_cover >= ELIGIBLE_CLOUD_COVER
        && storm < 0.35
        && precipitation < 0.05
        && sun_altitude_deg > ELIGIBLE_SUN_ALT
}

/// Bounded 0.15..1.0 dapple for one cluster member.
///
/// Each member blends a shared slow wave (so the pool breathes together) with
/// its own 15-40 s and 24-60 s waves (so the three spots are not identical).
/// Seeded and texture-free.
pub fn dapple(seed: u32, member: usize, time_secs: f32) -> f32 {
    let h = seed
        .wrapping_mul(0x9E37_79B1)
        .wrapping_add((member as u32).wrapping_mul(0x85EB_CA77));
    let common_period = 26.0 + (seed % 19) as f32;
    let common_phase = (seed % 628) as f32 * 0.01;
    let p1 = 15.0 + (h % 26) as f32;
    let p2 = 24.0 + ((h >> 8) % 37) as f32;
    let ph1 = ((h >> 16) % 628) as f32 * 0.01;
    let ph2 = ((h >> 4) % 628) as f32 * 0.01;
    let common =
        0.5 + 0.5 * (time_secs * std::f32::consts::TAU / common_period + common_phase).sin();
    let a = 0.5 + 0.5 * (time_secs * std::f32::consts::TAU / p1 + ph1).sin();
    let b = 0.5 + 0.5 * (time_secs * std::f32::consts::TAU / p2 + ph2).sin();
    0.15 + 0.85 * (0.5 * common + 0.3 * a + 0.2 * b)
}

fn fade_in(t: f32, duration: f32) -> f32 {
    0.5 - 0.5 * (std::f32::consts::PI * (t / duration).clamp(0.0, 1.0)).cos()
}

fn fade_out(t: f32, duration: f32) -> f32 {
    0.5 + 0.5 * (std::f32::consts::PI * (t / duration).clamp(0.0, 1.0)).cos()
}

fn rand01(state: &mut u32) -> f32 {
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    (*state >> 8) as f32 / 16_777_216.0
}

fn land_ok(geology: &Geology, point: Vec2) -> bool {
    geology.terrain_loaded_at(point.x, point.y) && !geology.water_at(point.x, point.y)
}

pub fn pick_target(camera_pack: Vec2, seed: u32, geology: &Geology, forward: Vec2) -> Vec2 {
    let mut rng = seed ^ 0xA53C_9E11;
    let forward = forward.normalize_or_zero();
    for _ in 0..32 {
        let angle = rand01(&mut rng) * std::f32::consts::TAU;
        let distance = TARGET_MIN_M + rand01(&mut rng) * (TARGET_MAX_M - TARGET_MIN_M);
        let candidate = camera_pack + Vec2::new(angle.cos(), angle.sin()) * distance;
        let toward = (candidate - camera_pack).normalize_or_zero();
        if forward.length_squared() > 0.0 && toward.dot(forward) < 0.75 {
            continue;
        }
        if land_ok(geology, candidate) {
            return candidate;
        }
    }
    // Fallback: walk the view ray for the first loaded dry point. A pool must
    // never spawn over water just because the random draw missed.
    for step in 1..=8 {
        let candidate = camera_pack + forward * (step as f32 * 500.0);
        if forward.length_squared() > 0.0 && land_ok(geology, candidate) {
            return candidate;
        }
    }
    camera_pack + forward * 2_000.0
}

/// Keep a drifting pool over loaded, dry terrain. Returns the last good point
/// when no nearby sample qualifies.
pub fn clamp_to_land(geology: &Geology, target: Vec2, fallback: Vec2) -> Vec2 {
    if land_ok(geology, target) {
        return target;
    }
    for radius in [150.0_f32, 300.0, 450.0, 600.0] {
        for step in 0..8 {
            let angle = step as f32 * std::f32::consts::TAU / 8.0;
            let candidate = target + Vec2::new(angle.cos(), angle.sin()) * radius;
            if land_ok(geology, candidate) {
                return candidate;
            }
        }
    }
    fallback
}

#[derive(Resource)]
pub struct Sunbreak {
    pub model: SunbreakModel,
    pub lights: [Entity; SPOT_COUNT],
    pub intensity_scale: f32,
    pub last_abs_min: f64,
    pub spawn_count: u32,
    pub disabled: bool,
    forced_target: Option<Vec2>,
    forced_active_min: Option<f32>,
    last_land: Vec2,
    needs_target: bool,
    trace: bool,
    last_trace: f32,
}

pub struct SunbreakPlugin;

impl Plugin for SunbreakPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, setup_sunbreak)
            .add_systems(Update, update_sunbreak);
    }
}

fn env_f32(name: &str) -> Option<f32> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<f32>().ok())
}

fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|value| !matches!(value.trim(), "" | "0" | "false" | "off"))
}

fn parse_target(value: &str) -> Option<Vec2> {
    let mut parts = value.split(',').map(|part| part.trim().parse::<f32>());
    let x = parts.next()?.ok()?;
    let z = parts.next()?.ok()?;
    Some(Vec2::new(x, z))
}

fn setup_sunbreak(mut commands: Commands) {
    let intensity = env_f32(ENV_INTENSITY).unwrap_or(DEFAULT_INTENSITY);
    let disabled = std::env::var_os(ENV_OFF).is_some();
    let mut entities = [Entity::PLACEHOLDER; SPOT_COUNT];
    for (index, slot) in entities.iter_mut().enumerate() {
        *slot = commands
            .spawn((
                SpotLight {
                    intensity: 0.0,
                    range: 3_500.0,
                    color: Color::srgb(1.0, 0.82, 0.62),
                    inner_angle: 0.16,
                    outer_angle: 0.34,
                    shadow_maps_enabled: false,
                    ..default()
                },
                Transform::from_xyz(0.0, 800.0, 0.0),
                // Spot lights are frustum-culled by their range sphere; a
                // cloud-base light whose pool is 2 km ahead can sit just
                // outside that sphere and silently stop lighting the frame.
                NoFrustumCulling,
                Name::new(format!("sunbreak spot {index}")),
            ))
            .id();
    }
    let seed = std::env::var(ENV_SEED)
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(0x51A7_5EED);
    let mut model = SunbreakModel::new(seed);
    if let Some(idle) = env_f32(ENV_IDLE_MIN) {
        model.idle_remaining = idle.max(0.0);
    }
    let forced_active = env_flag(ENV_FORCE_ACTIVE);
    if forced_active && !disabled {
        model.phase = Phase::Active;
        model.phase_elapsed = 0.0;
        model.intensity = 1.0;
    }
    let forced_target = std::env::var(ENV_TARGET)
        .ok()
        .and_then(|value| parse_target(&value));
    info!(
        "SUNBREAK: {} spots, intensity {:.0}, seed {}, {}, target {:?}",
        SPOT_COUNT,
        intensity,
        seed,
        if disabled {
            "disabled"
        } else if forced_active {
            "forced active"
        } else {
            "armed"
        },
        forced_target
    );
    commands.insert_resource(Sunbreak {
        model,
        lights: entities,
        intensity_scale: intensity,
        last_abs_min: f64::NAN,
        spawn_count: 0,
        disabled,
        forced_target,
        forced_active_min: env_f32(ENV_ACTIVE_MIN),
        last_land: Vec2::ZERO,
        needs_target: forced_active,
        trace: env_flag(ENV_TRACE),
        last_trace: f32::NEG_INFINITY,
    });
}

#[allow(clippy::too_many_arguments)]
fn update_sunbreak(
    clock: Res<SimClock>,
    weather: Res<Weather>,
    env: Res<Environment>,
    geology: Option<Res<Geology>>,
    camera: Single<(&Transform, &Camera, &GlobalTransform), (With<FlyCamera>, Without<SpotLight>)>,
    sun: Single<&DirectionalLight, With<SunLight>>,
    mut sunbreak: Option<ResMut<Sunbreak>>,
    mut spots: Query<(&mut SpotLight, &mut Transform), Without<FlyCamera>>,
    time: Res<Time>,
) {
    let Some(sunbreak) = sunbreak.as_mut() else {
        return;
    };
    let (camera_transform, camera_camera, camera_global) = *camera;
    let abs_min = clock.date.julian_day() as f64 * 1440.0 + clock.minute_of_day;
    let dt_min = if sunbreak.last_abs_min.is_nan() {
        0.0
    } else {
        ((abs_min - sunbreak.last_abs_min) as f32).clamp(-120.0, 120.0)
    };
    sunbreak.last_abs_min = abs_min;
    let eligible = sunbreak_eligible(
        weather.cloud_cover,
        weather.storm,
        weather.precipitation,
        env.sun.altitude_deg,
    );
    let kill = sunbreak.disabled;
    let spawned = sunbreak
        .model
        .step(dt_min, time.delta_secs(), eligible, kill);
    sunbreak.model.drift(weather.wind, weather.wind_kmh, dt_min);

    if spawned || sunbreak.needs_target {
        let center = Vec2::new(
            camera_transform.translation.x - 60_000.0,
            camera_transform.translation.z,
        );
        let forward = Vec2::new(camera_transform.forward().x, camera_transform.forward().z);
        let target = sunbreak.forced_target.unwrap_or_else(|| {
            geology
                .as_ref()
                .map(|geology| pick_target(center, sunbreak.model.seed, geology, forward))
                .unwrap_or(center + forward.normalize_or_zero() * 2_000.0)
        });
        sunbreak.model.target = target;
        sunbreak.last_land = target;
        sunbreak.needs_target = false;
        if let Some(active) = sunbreak.forced_active_min {
            sunbreak.model.active_duration = active;
        }
        if spawned {
            sunbreak.spawn_count += 1;
            info!(
                "SUNBREAK: spawn {} at ({:.0},{:.0}), phase {:?}, active {:.1} min",
                sunbreak.spawn_count,
                target.x,
                target.y,
                sunbreak.model.phase,
                sunbreak.model.active_duration
            );
        }
    }
    if sunbreak.model.phase != Phase::Dormant
        && let Some(geology) = geology.as_ref()
    {
        let clamped = clamp_to_land(geology, sunbreak.model.target, sunbreak.last_land);
        sunbreak.model.target = clamped;
        sunbreak.last_land = clamped;
    }

    let intensity = sunbreak.model.intensity;
    let target_world = Vec3::new(
        sunbreak.model.target.x + 60_000.0,
        geology
            .as_ref()
            .map(|geology| {
                geology
                    .dem
                    .height(sunbreak.model.target.x, sunbreak.model.target.y)
            })
            .unwrap_or(0.0),
        sunbreak.model.target.y,
    );
    let sun_dir = env.sun_dir.normalize_or_zero();
    let sin_alt = sun_dir.y.max(0.1);
    let distance = (CLOUD_BASE_M - target_world.y) / sin_alt;
    let base = target_world + sun_dir * distance;
    let right = sun_dir.cross(Vec3::Y).normalize_or_zero();
    let offsets = [-160.0, 0.0, 160.0];
    for (member, (mut light, mut transform)) in spots.iter_mut().enumerate() {
        if intensity <= 0.001 || sun_dir.y <= 0.05 {
            light.intensity = 0.0;
            continue;
        }
        let offset = right * offsets[member % SPOT_COUNT];
        let position = base + offset;
        let aim = target_world + offset * 0.5;
        *transform = Transform::from_translation(position).looking_at(aim, Vec3::Y);
        let dapple = dapple(sunbreak.model.seed, member, time.elapsed_secs());
        // Same ground illuminance at any sun altitude: the source is further
        // away from the ground when the hole is up-sun at a low sun.
        let distance_scale = (distance / CLOUD_BASE_M).powi(2).clamp(0.5, 8.0);
        light.color = sun.color;
        light.range = (distance * 2.2).clamp(3_000.0, 12_000.0);
        light.intensity = intensity * dapple * sunbreak.intensity_scale * distance_scale;
    }
    if sunbreak.trace && sunbreak.model.phase != Phase::Dormant {
        let now = time.elapsed_secs();
        if now - sunbreak.last_trace >= 2.0 {
            sunbreak.last_trace = now;
            if let Some((light, transform)) = spots.iter().next() {
                let viewport = camera_camera.world_to_viewport(camera_global, target_world);
                let to_target = (target_world - camera_transform.translation).normalize_or_zero();
                info!(
                    "SUNBREAK TRACE {:?} model {:.2} light {:.3e} range {:.0} at ({:.0},{:.0},{:.0}) target ({:.0},{:.0},{:.0}) viewport {:?} dot {:.2} sun_y {:.2}",
                    sunbreak.model.phase,
                    intensity,
                    light.intensity,
                    light.range,
                    transform.translation.x,
                    transform.translation.y,
                    transform.translation.z,
                    target_world.x,
                    target_world.y,
                    target_world.z,
                    viewport,
                    to_target
                        .dot(camera_transform.forward().as_vec3())
                        .clamp(-1.0, 1.0),
                    sun_dir.y
                );
            }
        }
    }
    let _ = &sunbreak.lights;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spawned(seed: u32) -> SunbreakModel {
        let mut model = SunbreakModel::new(seed);
        model.idle_remaining = 0.0;
        assert!(model.step(0.1, 0.0, true, false), "spawn");
        model
    }

    #[test]
    fn lifecycle_walks_in_out() {
        let mut model = spawned(7);
        assert_eq!(model.phase, Phase::FadingIn);
        model.step(10.0, 0.0, true, false);
        assert!((model.intensity - 0.5).abs() < 0.05);
        model.step(10.0, 0.0, true, false);
        assert_eq!(model.phase, Phase::Active);
        assert!((model.intensity - 1.0).abs() < 1.0e-5);
        let active = model.active_duration;
        model.step(active, 0.0, true, false);
        assert_eq!(model.phase, Phase::FadingOut);
        assert!((model.intensity - 1.0).abs() < 1.0e-5);
        model.step(FADE_MIN, 0.0, true, false);
        assert_eq!(model.phase, Phase::Dormant);
        assert_eq!(model.intensity, 0.0);
    }

    #[test]
    fn envelope_is_smooth_at_the_seams() {
        let mut model = spawned(21);
        // Continuous at the fade-in -> active seam.
        model.step(FADE_MIN - 0.01, 0.0, true, false);
        let before = model.intensity;
        model.step(0.02, 0.0, true, false);
        assert!((model.intensity - before).abs() < 1.0e-3);
        // And at active -> fade-out.
        model.step(model.active_duration - 0.01, 0.0, true, false);
        let before = model.intensity;
        model.step(0.02, 0.0, true, false);
        assert!((model.intensity - before).abs() < 1.0e-3);
    }

    #[test]
    fn graceful_interrupts_never_pop() {
        let mut model = spawned(11);
        model.step(10.0, 0.0, true, false);
        let before = model.intensity;
        model.step(0.1, 0.0, false, false);
        assert_eq!(model.phase, Phase::FadingOut);
        assert!(model.intensity <= before + 1.0e-5);
        assert!((model.intensity - before).abs() < 0.02, "smooth hand-over");
        model.step(20.0, 0.0, false, false);
        assert_eq!(model.phase, Phase::Dormant);

        let mut model = spawned(12);
        model.step(FADE_MIN, 0.0, true, false);
        model.step(1.0, 0.0, true, false);
        model.step(0.1, 0.0, false, false);
        assert_eq!(model.phase, Phase::FadingOut);
        assert!(model.intensity < 1.0);
    }

    #[test]
    fn reverse_time_reverses_lifecycle() {
        let mut model = spawned(13);
        model.step(FADE_MIN, 0.0, true, false);
        model.step(1.0, 0.0, true, false);
        model.step(-1.0, 0.0, true, false);
        assert_eq!(model.phase, Phase::FadingIn);
        model.step(-FADE_MIN, 0.0, true, false);
        assert_eq!(model.phase, Phase::Dormant);
    }

    #[test]
    fn eligibility_matrix() {
        assert!(sunbreak_eligible(0.82, 0.0, 0.0, 40.0));
        assert!(sunbreak_eligible(0.62, 0.0, 0.0, 12.0));
        assert!(!sunbreak_eligible(0.26, 0.0, 0.0, 40.0));
        assert!(!sunbreak_eligible(0.82, 0.6, 0.0, 40.0));
        assert!(!sunbreak_eligible(0.82, 0.0, 0.3, 40.0));
        assert!(!sunbreak_eligible(0.82, 0.0, 0.0, 5.0));
        assert!(!sunbreak_eligible(0.0, 0.0, 0.0, 0.0));
    }

    #[test]
    fn dapple_is_bounded_correlated_and_varies() {
        let mut spans = [0.0_f32; SPOT_COUNT];
        for (member, span) in spans.iter_mut().enumerate() {
            let mut min = f32::INFINITY;
            let mut max = f32::NEG_INFINITY;
            for step in 0..240 {
                let value = dapple(0x51A7_5EED, member, step as f32 * 0.5);
                assert!((0.1..=1.0).contains(&value));
                min = min.min(value);
                max = max.max(value);
            }
            *span = max - min;
            assert!(*span > 0.2, "member {member} must breathe");
        }
        // The three spots are not identical at any single instant.
        for step in 0..60 {
            let t = step as f32 * 2.0;
            let a = dapple(0x51A7_5EED, 0, t);
            let b = dapple(0x51A7_5EED, 1, t);
            let c = dapple(0x51A7_5EED, 2, t);
            assert!((a - b).abs() > 1.0e-5 || (b - c).abs() > 1.0e-5);
        }
    }

    #[test]
    fn drift_follows_wind() {
        let mut model = spawned(1);
        let before = model.target;
        model.drift(Vec2::X, 12.0, 10.0);
        let expected = 12.0 * 10.0 * (1000.0 / 60.0) * DRIFT_SCALE;
        assert!((model.target - before - Vec2::X * expected).length() < 1.0e-3);
    }

    #[test]
    fn kill_fades_over_real_seconds_without_pop() {
        let mut model = spawned(5);
        model.step(FADE_MIN, 0.0, true, false);
        model.step(1.0, 0.0, true, false);
        let before = model.intensity;
        model.step(0.0, 0.1, true, true);
        assert_eq!(model.phase, Phase::FadingOut);
        assert!((model.intensity - before).abs() < 0.02, "no pop");
        model.step(0.0, KILL_FADE_SECS / 2.0, true, true);
        assert!((model.intensity - before * 0.5).abs() < 0.02);
        model.step(0.0, KILL_FADE_SECS, true, true);
        assert_eq!(model.phase, Phase::Dormant);
        assert_eq!(model.intensity, 0.0);
        // A kill switch never spawns.
        model.step(1.0, 1.0, true, true);
        assert_eq!(model.phase, Phase::Dormant);
    }

    #[test]
    fn three_unshadowed_spots_are_created() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_systems(Startup, setup_sunbreak);
        app.update();
        let mut query = app.world_mut().query::<&SpotLight>();
        let lights: Vec<_> = query.iter(app.world()).collect();
        assert_eq!(lights.len(), SPOT_COUNT);
        assert!(lights.iter().all(|light| !light.shadow_maps_enabled));
    }
}
