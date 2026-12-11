//! Sunbreak field: a positive broken-cloud event.
//!
//! C5.4 replaces the single pool with a scattered field of 5–12 cells over a
//! 1–6 km ring. Each cell owns one unshadowed spot light (300–500 m footprint),
//! a seeded dapple, a staggered start/active/fade envelope and a per-cell wind
//! drift of ±20 %. The low cloud deck receives the active cell centres as a
//! 12-vec4 uniform array and erodes its opacity with a soft gaussian, so the
//! pool below visibly comes from a hole above.
//!
//! The state machine is pure and clock-driven. A field is armed after a 2–4
//! minute idle, cells start over the first 0–8 sim minutes (staggered fade-in),
//! plateau together, then fade out over a 20-minute window per cell. Weather
//! closing, the sun dropping, a storm, or `SUNBREAKS_OFF=1` interrupts every
//! cell gracefully; the kill switch fades all cells over ten real seconds.
//!
//! Eligibility is now the broken-cloud band: `0.50 <= cloud_cover <= 0.80`,
//! storms and precipitation disqualified, sun altitude above +8 deg. Full
//! overcast (the 0.82 lid) is too closed; fair (0.26) is too open.

use bevy::{camera::visibility::NoFrustumCulling, prelude::*};

use crate::camera::FlyCamera;
use crate::clock::SimClock;
use crate::environment::{Environment, SunLight};
use crate::geology::Geology;
use crate::weather::Weather;

pub const MIN_CELLS: usize = 5;
pub const MAX_CELLS: usize = 12;
pub const RING_MIN_M: f32 = 1_000.0;
pub const RING_MAX_M: f32 = 6_000.0;
pub const CELL_RADIUS_MIN_M: f32 = 150.0;
pub const CELL_RADIUS_MAX_M: f32 = 250.0;
/// Largest per-cell fade-in start offset. With the default 8 min the field
/// takes 28 sim minutes to be fully lit (8 + 20) and breathes through the
/// first and last half hour of its life.
pub const DEFAULT_STAGGER_MIN: f32 = 8.0;
pub const CELL_ACTIVE_MIN_MIN: f32 = 20.0;
pub const CELL_ACTIVE_MAX_MIN: f32 = 30.0;
pub const FADE_MIN: f32 = 20.0;
pub const IDLE_MIN: f32 = 2.0;
pub const IDLE_MAX_MIN: f32 = 4.0;
/// Real-time kill fade. Deliberately wall-clock: the sim may be paused or
/// running at 60x, and the switch must always take about ten seconds.
pub const KILL_FADE_SECS: f32 = 10.0;
pub const CLOUD_BASE_M: f32 = 800.0;
/// The field drifts at this fraction of the surface wind; the per-cell ±20 %
/// spread is applied on top. One lifetime crosses a few neighbourhoods.
pub const DRIFT_SCALE: f32 = 0.08;
pub const DRIFT_SPREAD: f32 = 0.20;
/// Lumens per cell at the 800 m cloud-base reference.
pub const DEFAULT_INTENSITY: f32 = 1_200_000_000_000.0;
pub const ENV_INTENSITY: &str = "SUNBREAK_INTENSITY";
pub const ENV_OFF: &str = "SUNBREAKS_OFF";
pub const ENV_SEED: &str = "SUNBREAK_SEED";
pub const ENV_IDLE_MIN: &str = "SUNBREAK_IDLE_MIN";
pub const ENV_ACTIVE_MIN: &str = "SUNBREAK_ACTIVE_MIN";
pub const ENV_STAGGER_MIN: &str = "SUNBREAK_STAGGER";
pub const ENV_CELLS: &str = "SUNBREAK_CELLS";
pub const ENV_FORCE_ACTIVE: &str = "SUNBREAK_FORCE_ACTIVE";
pub const ENV_ONE_SHOT: &str = "SUNBREAK_ONE_SHOT";
pub const ENV_TRACE: &str = "SUNBREAK_TRACE";
pub const ELIGIBLE_CLOUD_MIN: f32 = 0.50;
pub const ELIGIBLE_CLOUD_MAX: f32 = 0.80;
pub const ELIGIBLE_SUN_ALT: f32 = 8.0;
pub const ELIGIBLE_STORM_MAX: f32 = 0.35;
pub const ELIGIBLE_PRECIP_MAX: f32 = 0.05;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Dormant,
    FadingIn,
    Active,
    FadingOut,
}

/// A pure spawn plan: everything a cell needs except the live geology.
#[derive(Clone, Debug)]
pub struct CellPlan {
    pub target: Vec2,
    pub radius: f32,
    pub drift_mult: f32,
    pub start_delay: f32,
    pub active_duration: f32,
    pub seed: u32,
}

#[derive(Clone, Debug)]
pub struct CellModel {
    pub phase: Phase,
    pub phase_elapsed: f32,
    pub intensity: f32,
    pub active_duration: f32,
    pub seed: u32,
    pub target: Vec2,
    pub radius: f32,
    pub drift_mult: f32,
    pub start_delay: f32,
    pub last_land: Vec2,
    /// True while this cell belongs to the current field; cleared when it
    /// finishes or is cancelled before it starts.
    armed: bool,
    fade_duration: f32,
    kill_fade: f32,
    kill_from: f32,
}

impl CellModel {
    fn from_plan(plan: CellPlan, force_active: bool) -> Self {
        let mut cell = Self {
            phase: Phase::Dormant,
            phase_elapsed: 0.0,
            intensity: 0.0,
            active_duration: plan.active_duration,
            seed: plan.seed,
            target: plan.target,
            radius: plan.radius,
            drift_mult: plan.drift_mult,
            start_delay: plan.start_delay,
            last_land: plan.target,
            armed: true,
            fade_duration: FADE_MIN,
            kill_fade: 0.0,
            kill_from: 0.0,
        };
        if force_active {
            cell.phase = Phase::Active;
            cell.phase_elapsed = 0.0;
            cell.intensity = 1.0;
            cell.start_delay = 0.0;
        }
        cell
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

    fn cancel(&mut self) {
        self.armed = false;
        self.phase = Phase::Dormant;
        self.phase_elapsed = 0.0;
        self.intensity = 0.0;
        self.start_delay = 0.0;
    }

    /// Advance one cell. Returns true the frame the cell starts its fade-in.
    pub fn step(&mut self, dt_min: f32, dt_secs: f32, eligible: bool, kill: bool) -> bool {
        if !self.armed {
            self.intensity = 0.0;
            return false;
        }
        let clock_moving = dt_min.abs() >= 1.0e-4;
        let real_moving = dt_secs.abs() >= 1.0e-4;
        if !clock_moving && !real_moving {
            return false;
        }

        if kill {
            if self.phase == Phase::Dormant || self.kill_fade > 0.0 {
                if self.phase == Phase::Dormant {
                    self.cancel();
                }
            } else {
                self.enter_kill_fade();
            }
        } else if !eligible {
            match self.phase {
                Phase::Dormant => {
                    if self.start_delay > 0.0 {
                        self.cancel();
                    }
                }
                Phase::FadingIn | Phase::Active => {
                    if self.kill_fade <= 0.0 {
                        self.enter_fade_out(FADE_MIN);
                    }
                }
                Phase::FadingOut => {}
            }
        }

        match self.phase {
            Phase::Dormant => {
                if kill || !eligible {
                    if self.start_delay > 0.0 {
                        self.cancel();
                    }
                    return false;
                }
                if self.start_delay > 0.0 {
                    self.start_delay -= dt_min;
                    if self.start_delay > 0.0 {
                        return false;
                    }
                }
                self.phase = Phase::FadingIn;
                self.phase_elapsed = 0.0;
                self.intensity = 0.0;
                true
            }
            Phase::FadingIn => {
                if clock_moving {
                    self.phase_elapsed += dt_min;
                    if self.phase_elapsed <= 0.0 && dt_min < 0.0 {
                        self.cancel();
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
                        self.cancel();
                    }
                } else if clock_moving {
                    self.phase_elapsed += dt_min;
                    if self.phase_elapsed <= 0.0 && dt_min < 0.0 {
                        self.phase = Phase::Active;
                        self.phase_elapsed = 0.0;
                        self.intensity = 1.0;
                    } else if self.phase_elapsed >= self.fade_duration {
                        self.cancel();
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
        if !self.armed || self.phase == Phase::Dormant {
            return;
        }
        self.target += wind * wind_kmh * dt_min * (1000.0 / 60.0) * DRIFT_SCALE * self.drift_mult;
    }
}

#[derive(Clone, Debug)]
pub struct FieldModel {
    pub cells: Vec<CellModel>,
    pub idle_remaining: f32,
    pub waiting: bool,
    pub spawn_count: u32,
    pub seed: u32,
    pub last_peak: f32,
    pub last_active: usize,
}

impl FieldModel {
    pub fn new(seed: u32) -> Self {
        let mut rng = seed | 1;
        Self {
            cells: Vec::new(),
            idle_remaining: roll_idle(&mut rng),
            waiting: true,
            spawn_count: 0,
            seed,
            last_peak: 0.0,
            last_active: 0,
        }
    }

    pub fn peak(&self) -> f32 {
        self.cells
            .iter()
            .map(|cell| cell.intensity)
            .fold(0.0, f32::max)
    }

    pub fn active(&self) -> usize {
        self.cells
            .iter()
            .filter(|cell| cell.intensity > 0.01)
            .count()
    }

    pub fn phase(&self) -> Phase {
        if self.cells.is_empty() {
            Phase::Dormant
        } else if self.cells.iter().any(|cell| cell.phase == Phase::Active) {
            Phase::Active
        } else if self.cells.iter().any(|cell| cell.phase == Phase::FadingOut) {
            Phase::FadingOut
        } else {
            Phase::FadingIn
        }
    }

    /// Advance the field. Returns true when the caller should populate a new
    /// field (the idle gap has elapsed).
    pub fn step(&mut self, dt_min: f32, dt_secs: f32, eligible: bool, kill: bool) -> bool {
        if kill || !eligible {
            for cell in &mut self.cells {
                if kill {
                    cell.step(dt_min, dt_secs, false, true);
                } else {
                    cell.step(dt_min, dt_secs, false, false);
                }
            }
        } else {
            for cell in &mut self.cells {
                cell.step(dt_min, dt_secs, true, false);
            }
        }
        self.last_peak = self.peak();
        self.last_active = self.active();
        if !self.cells.is_empty() && self.cells.iter().all(|cell| !cell.armed) {
            self.cells.clear();
            self.waiting = true;
            let mut rng = self.seed ^ self.spawn_count.wrapping_mul(0x9E37_79B9);
            self.idle_remaining = roll_idle(&mut rng);
        }
        if self.cells.is_empty() && eligible && !kill && dt_min > 0.0 {
            self.idle_remaining -= dt_min;
            if self.idle_remaining <= 0.0 {
                self.waiting = false;
                return true;
            }
        }
        false
    }

    pub fn populate(&mut self, plans: Vec<CellPlan>, force_active: bool) {
        // The field budget is a hard invariant: one spot per cell, 5-12.
        assert!(
            (MIN_CELLS..=MAX_CELLS).contains(&plans.len()),
            "sunbreak field must hold {}..={} cells, got {}",
            MIN_CELLS,
            MAX_CELLS,
            plans.len()
        );
        self.cells = plans
            .into_iter()
            .map(|plan| CellModel::from_plan(plan, force_active))
            .collect();
        self.spawn_count += 1;
        self.waiting = false;
        self.last_peak = self.peak();
        self.last_active = self.active();
    }

    /// 12 vec4s: x/z = world cell centre, w = radius, strength = envelope.
    pub fn voids(&self, world_offset: f32) -> [Vec4; MAX_CELLS] {
        let mut out = [Vec4::ZERO; MAX_CELLS];
        for (slot, cell) in out.iter_mut().zip(self.cells.iter()) {
            if cell.intensity <= 0.01 {
                continue;
            }
            *slot = Vec4::new(
                cell.target.x + world_offset,
                cell.target.y,
                (cell.radius * 2.4).max(1.0),
                cell.intensity.clamp(0.0, 1.0),
            );
        }
        out
    }
}

/// Soft gaussian deck erosion mirrored by `clouds.wesl`. At the centre the
/// hole removes `strength` of the deck opacity; at one radius it removes 61 %,
/// at two radii 14 %. Bounded to 0.95 so a cell never punches a perfectly hard
/// alpha-zero disc.
pub fn deck_erosion(distance: f32, radius: f32, strength: f32) -> f32 {
    let radius = radius.max(1.0);
    let x = distance / radius;
    ((-0.5 * x * x).exp() * strength.clamp(0.0, 1.0)).clamp(0.0, 0.95)
}

pub fn sunbreak_eligible(
    cloud_cover: f32,
    storm: f32,
    precipitation: f32,
    sun_altitude_deg: f32,
) -> bool {
    (ELIGIBLE_CLOUD_MIN..=ELIGIBLE_CLOUD_MAX).contains(&cloud_cover)
        && storm < ELIGIBLE_STORM_MAX
        && precipitation < ELIGIBLE_PRECIP_MAX
        && sun_altitude_deg > ELIGIBLE_SUN_ALT
}

/// Bounded 0.15..1.0 dapple for one cell.
///
/// Each cell blends a shared slow wave (seeded by the cell) with its own
/// 15-40 s and 24-60 s waves. Seeded and texture-free.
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

fn roll_idle(state: &mut u32) -> f32 {
    IDLE_MIN + rand01(state) * (IDLE_MAX_MIN - IDLE_MIN)
}

fn rand_u32(state: &mut u32) -> u32 {
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    *state
}

fn land_ok(geology: &Geology, point: Vec2) -> bool {
    geology.terrain_loaded_at(point.x, point.y) && !geology.water_at(point.x, point.y)
}

/// Build a field plan over the 1-6 km ring around `camera_pack`. `is_land`
/// rejects water (and, in play, prefers loaded tiles); the plan itself stays
/// pure and testable.
pub fn plan_field(
    seed: u32,
    camera_pack: Vec2,
    forward: Vec2,
    count: usize,
    stagger_max: f32,
    active_override: Option<f32>,
    mut is_land: impl FnMut(Vec2) -> bool,
) -> Vec<CellPlan> {
    let count = count.clamp(MIN_CELLS, MAX_CELLS);
    let mut rng = seed | 1;
    // The field lives in the forward 160-degree arc of the ring. A full 360
    // ring wastes half its cells behind the player and makes a forward capture
    // unreadable; the distance band is still 1-6 km around the camera.
    let forward = forward.normalize_or_zero();
    let base_angle = if forward.length_squared() > 0.0 {
        forward.y.atan2(forward.x)
    } else {
        0.0
    };
    let half_sector = if forward.length_squared() > 0.0 {
        80.0_f32.to_radians()
    } else {
        std::f32::consts::PI
    };
    let mut plans: Vec<CellPlan> = Vec::with_capacity(count);
    for _ in 0..count {
        let cell_seed = rand_u32(&mut rng);
        let mut target = camera_pack + forward * 2_000.0;
        let mut accepted = false;
        for _ in 0..64 {
            let angle = base_angle + (rand01(&mut rng) * 2.0 - 1.0) * half_sector;
            let distance = RING_MIN_M + rand01(&mut rng) * (RING_MAX_M - RING_MIN_M);
            let candidate = camera_pack + Vec2::new(angle.cos(), angle.sin()) * distance;
            let separated = plans
                .iter()
                .all(|other| other.target.distance(candidate) > 350.0);
            if separated && is_land(candidate) {
                target = candidate;
                accepted = true;
                break;
            }
        }
        if !accepted {
            // Deterministic land scan over the same arc. A cell must not be
            // left over water just because the random draw missed; the scan
            // picks the dry loaded point closest to the intended target.
            let mut best: Option<(f32, Vec2)> = None;
            for ai in 0..24 {
                let angle = base_angle - half_sector + (ai as f32 / 23.0) * 2.0 * half_sector;
                for di in 0..12 {
                    let distance = RING_MIN_M + (di as f32 / 11.0) * (RING_MAX_M - RING_MIN_M);
                    let candidate = camera_pack + Vec2::new(angle.cos(), angle.sin()) * distance;
                    if plans
                        .iter()
                        .all(|other| other.target.distance(candidate) > 350.0)
                        && is_land(candidate)
                    {
                        let score = candidate.distance(target);
                        if best.is_none_or(|(best_score, _)| score < best_score) {
                            best = Some((score, candidate));
                        }
                    }
                }
            }
            if let Some((_, point)) = best {
                target = point;
            }
        }
        plans.push(CellPlan {
            target,
            radius: CELL_RADIUS_MIN_M + rand01(&mut rng) * (CELL_RADIUS_MAX_M - CELL_RADIUS_MIN_M),
            drift_mult: 1.0 - DRIFT_SPREAD + rand01(&mut rng) * (2.0 * DRIFT_SPREAD),
            start_delay: rand01(&mut rng) * stagger_max.max(0.0),
            active_duration: active_override.unwrap_or(
                CELL_ACTIVE_MIN_MIN
                    + rand01(&mut rng) * (CELL_ACTIVE_MAX_MIN - CELL_ACTIVE_MIN_MIN),
            ),
            seed: cell_seed,
        });
    }
    plans
}

/// Keep a drifting cell over loaded, dry terrain. Returns the last good point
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
    pub field: FieldModel,
    pub lights: [Entity; MAX_CELLS],
    pub intensity_scale: f32,
    pub last_abs_min: f64,
    pub disabled: bool,
    pub trace: bool,
    last_trace: f32,
    cell_override: Option<usize>,
    stagger_override: Option<f32>,
    active_override: Option<f32>,
    force_active: bool,
    one_shot: bool,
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

fn env_usize(name: &str) -> Option<usize> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
}

fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|value| !matches!(value.trim(), "" | "0" | "false" | "off"))
}

fn setup_sunbreak(mut commands: Commands) {
    let intensity = env_f32(ENV_INTENSITY).unwrap_or(DEFAULT_INTENSITY);
    let disabled = std::env::var_os(ENV_OFF).is_some();
    let mut entities = [Entity::PLACEHOLDER; MAX_CELLS];
    for (index, slot) in entities.iter_mut().enumerate() {
        *slot = commands
            .spawn((
                SpotLight {
                    intensity: 0.0,
                    range: 3_500.0,
                    color: Color::srgb(1.0, 0.82, 0.62),
                    inner_angle: 0.10,
                    outer_angle: 0.30,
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
    let mut field = FieldModel::new(seed);
    if let Some(idle) = env_f32(ENV_IDLE_MIN) {
        field.idle_remaining = idle.max(0.0);
    }
    let force_active = env_flag(ENV_FORCE_ACTIVE);
    info!(
        "SUNBREAK: field {}..={} cells, {} spots allocated, intensity {:.0}, seed {}, {}",
        MIN_CELLS,
        MAX_CELLS,
        MAX_CELLS,
        intensity,
        seed,
        if disabled {
            "disabled"
        } else if force_active {
            "forced active"
        } else {
            "armed"
        }
    );
    commands.insert_resource(Sunbreak {
        field,
        lights: entities,
        intensity_scale: intensity,
        last_abs_min: f64::NAN,
        disabled,
        trace: env_flag(ENV_TRACE),
        last_trace: f32::NEG_INFINITY,
        cell_override: env_usize(ENV_CELLS),
        stagger_override: env_f32(ENV_STAGGER_MIN),
        active_override: env_f32(ENV_ACTIVE_MIN),
        force_active,
        one_shot: env_flag(ENV_ONE_SHOT),
    });
}

#[allow(clippy::too_many_arguments)]
fn update_sunbreak(
    clock: Res<SimClock>,
    weather: Res<Weather>,
    env: Res<Environment>,
    geology: Option<Res<Geology>>,
    camera: Single<&Transform, With<FlyCamera>>,
    sun: Single<&DirectionalLight, With<SunLight>>,
    mut sunbreak: Option<ResMut<Sunbreak>>,
    mut spots: Query<(&mut SpotLight, &mut Transform), Without<FlyCamera>>,
    time: Res<Time>,
) {
    let Some(sunbreak) = sunbreak.as_mut() else {
        return;
    };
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
        .field
        .step(dt_min, time.delta_secs(), eligible, kill);

    if (spawned || sunbreak.force_active) && !kill {
        if sunbreak.one_shot && sunbreak.field.spawn_count > 0 && !sunbreak.force_active {
            sunbreak.field.idle_remaining = f32::INFINITY;
        } else {
            let center = Vec2::new(camera.translation.x - 60_000.0, camera.translation.z);
            let mut rng = sunbreak
                .field
                .seed
                .wrapping_add(sunbreak.field.spawn_count.wrapping_mul(0x9E37_79B9))
                | 1;
            let count = sunbreak.cell_override.unwrap_or_else(|| {
                MIN_CELLS + (rand01(&mut rng) * (MAX_CELLS - MIN_CELLS + 1) as f32) as usize
            });
            let count = count.clamp(MIN_CELLS, MAX_CELLS);
            let stagger = sunbreak
                .stagger_override
                .unwrap_or(DEFAULT_STAGGER_MIN)
                .clamp(0.0, 12.0);
            let forward = Vec2::new(camera.forward().x, camera.forward().z);
            let plans = plan_field(
                sunbreak
                    .field
                    .seed
                    .wrapping_add(sunbreak.field.spawn_count.wrapping_mul(0x85EB_CA77)),
                center,
                forward,
                count,
                stagger,
                sunbreak.active_override,
                |point| {
                    geology
                        .as_ref()
                        .map(|geology| land_ok(geology, point))
                        .unwrap_or(true)
                },
            );
            let force_active = sunbreak.force_active;
            sunbreak.field.populate(plans, force_active);
            sunbreak.force_active = false;
            let targets: Vec<[f32; 2]> = sunbreak
                .field
                .cells
                .iter()
                .map(|cell| [cell.target.x, cell.target.y])
                .collect();
            info!(
                "SUNBREAK: field {} cells, {} spots active (budget {}..={}), spawn {}, targets {:?}",
                sunbreak.field.cells.len(),
                sunbreak.field.active(),
                MIN_CELLS,
                MAX_CELLS,
                sunbreak.field.spawn_count,
                targets
            );
        }
    }

    if let Some(geology) = geology.as_ref() {
        for cell in &mut sunbreak.field.cells {
            cell.drift(weather.wind, weather.wind_kmh, dt_min);
            let clamped = clamp_to_land(geology, cell.target, cell.last_land);
            cell.target = clamped;
            cell.last_land = clamped;
        }
    }

    let sun_dir = env.sun_dir.normalize_or_zero();
    let sin_alt = sun_dir.y.max(0.1);
    for (slot, cell) in sunbreak.field.cells.iter().enumerate().take(MAX_CELLS) {
        let entity = sunbreak.lights[slot];
        let Ok((mut light, mut transform)) = spots.get_mut(entity) else {
            continue;
        };
        if cell.intensity <= 0.001 || sun_dir.y <= 0.05 {
            light.intensity = 0.0;
            continue;
        }
        let target_world = Vec3::new(
            cell.target.x + 60_000.0,
            geology
                .as_ref()
                .map(|geology| geology.dem.height(cell.target.x, cell.target.y))
                .unwrap_or(0.0),
            cell.target.y,
        );
        let distance = (CLOUD_BASE_M - target_world.y) / sin_alt;
        let base = target_world + sun_dir * distance;
        let outer = (cell.radius / distance).atan().clamp(0.18, 0.55);
        *transform = Transform::from_translation(base).looking_at(target_world, Vec3::Y);
        let dapple = dapple(cell.seed, slot, time.elapsed_secs());
        let distance_scale = (distance / CLOUD_BASE_M).powi(2).clamp(0.5, 8.0);
        light.color = sun.color;
        light.range = (distance * 2.2).clamp(3_000.0, 12_000.0);
        light.inner_angle = outer * 0.45;
        light.outer_angle = outer;
        light.intensity = cell.intensity * dapple * sunbreak.intensity_scale * distance_scale;
    }
    for slot in sunbreak.field.cells.len()..MAX_CELLS {
        let entity = sunbreak.lights[slot];
        if let Ok((mut light, _)) = spots.get_mut(entity) {
            light.intensity = 0.0;
        }
    }

    if sunbreak.trace && sunbreak.field.active() > 0 {
        let now = time.elapsed_secs();
        if now - sunbreak.last_trace >= 2.0 {
            sunbreak.last_trace = now;
            let active = sunbreak.field.active();
            let peak = sunbreak.field.peak();
            let first = sunbreak.field.cells.first();
            info!(
                "SUNBREAK TRACE field {} cells {} active peak {:.2} first target {:?} phase {:?}",
                sunbreak.field.cells.len(),
                active,
                peak,
                first.map(|cell| cell.target),
                first.map(|cell| cell.phase)
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(count: usize) -> Vec<CellPlan> {
        plan_field(
            12345,
            Vec2::ZERO,
            Vec2::X,
            count,
            DEFAULT_STAGGER_MIN,
            Some(25.0),
            |_| true,
        )
    }

    fn field(count: usize, force_active: bool) -> FieldModel {
        let mut field = FieldModel::new(12345);
        field.populate(plan(count), force_active);
        field
    }

    #[test]
    fn field_size_and_ring_are_budgeted() {
        for count in [MIN_CELLS, 8, MAX_CELLS] {
            let plans = plan(count);
            assert_eq!(plans.len(), count);
            for p in &plans {
                let d = p.target.length();
                assert!((RING_MIN_M..=RING_MAX_M).contains(&d), "ring {d}");
                assert!((CELL_RADIUS_MIN_M..=CELL_RADIUS_MAX_M).contains(&p.radius));
                assert!((0.8..=1.2).contains(&p.drift_mult));
                assert!((0.0..=DEFAULT_STAGGER_MIN).contains(&p.start_delay));
            }
        }
    }

    #[test]
    fn field_caps_at_twelve_cells() {
        let plans = plan(MAX_CELLS + 5);
        assert_eq!(plans.len(), MAX_CELLS);
        let mut f = FieldModel::new(1);
        f.populate(plans, true);
        assert_eq!(f.cells.len(), MAX_CELLS);
    }

    #[test]
    fn lifecycle_staggers_then_ends() {
        let mut f = field(8, false);
        // All cells are dormant at spawn; the earliest delay is <= 8 min.
        assert!(f.cells.iter().all(|cell| cell.phase == Phase::Dormant));
        let mut elapsed = 0.0;
        let mut started = 0;
        while elapsed < 9.0 {
            f.step(0.5, 0.0, true, false);
            elapsed += 0.5;
            started = f
                .cells
                .iter()
                .filter(|cell| cell.phase != Phase::Dormant)
                .count();
        }
        assert!(started >= 1, "staggered cells must start");
        assert!(started <= f.cells.len());
        // Run through the whole field; every cell finishes and the field empties.
        let mut ended = false;
        for _ in 0..400 {
            f.step(0.5, 0.0, true, false);
            if f.cells.is_empty() {
                ended = true;
                assert!(f.waiting);
                break;
            }
        }
        assert!(ended, "field must end");
    }

    #[test]
    fn cells_at_different_ages_breathe() {
        let plans = plan(8);
        let delays: Vec<f32> = plans.iter().map(|p| p.start_delay).collect();
        assert!(
            delays.iter().any(|d| *d > 1.0),
            "staggered start delays expected"
        );
        let mut f = FieldModel::new(12345);
        f.populate(plans, false);
        for _ in 0..12 {
            f.step(1.0, 0.0, true, false);
        }
        let intensities: Vec<f32> = f.cells.iter().map(|c| c.intensity).collect();
        let min = intensities.iter().cloned().fold(f32::INFINITY, f32::min);
        let max = intensities.iter().cloned().fold(0.0, f32::max);
        assert!(max - min > 0.2, "field must breathe: {intensities:?}");
    }

    #[test]
    fn eligibility_band_is_broken_cloud() {
        assert!(sunbreak_eligible(0.50, 0.0, 0.0, 40.0));
        assert!(sunbreak_eligible(0.65, 0.0, 0.0, 40.0));
        assert!(sunbreak_eligible(0.80, 0.0, 0.0, 40.0));
        assert!(!sunbreak_eligible(0.49, 0.0, 0.0, 40.0));
        assert!(!sunbreak_eligible(0.81, 0.0, 0.0, 40.0));
        assert!(!sunbreak_eligible(0.65, 0.6, 0.0, 40.0));
        assert!(!sunbreak_eligible(0.65, 0.0, 0.3, 40.0));
        assert!(!sunbreak_eligible(0.65, 0.0, 0.0, 5.0));
    }

    #[test]
    fn kill_fades_every_cell_over_real_seconds() {
        let mut f = field(8, true);
        assert_eq!(f.active(), 8);
        f.step(0.0, 0.1, true, true);
        assert!(f.active() >= 1);
        f.step(0.0, KILL_FADE_SECS, true, true);
        assert_eq!(f.active(), 0);
        assert!(f.cells.is_empty());
        // No new field while the switch is held.
        for _ in 0..20 {
            f.step(1.0, 1.0, true, true);
        }
        assert!(f.cells.is_empty());
    }

    #[test]
    fn interrupt_fades_cells_without_a_step() {
        let mut f = field(8, true);
        f.step(1.0, 0.0, true, false);
        let before: Vec<f32> = f.cells.iter().map(|c| c.intensity).collect();
        f.step(0.1, 0.0, false, false);
        for (cell, before) in f.cells.iter().zip(before) {
            assert!(cell.intensity <= before + 1.0e-5);
            assert!((cell.intensity - before).abs() < 0.05, "no pop");
        }
    }

    #[test]
    fn drift_is_wind_plus_minus_twenty_percent() {
        let plans = plan(8);
        for p in &plans {
            assert!((0.8..=1.2).contains(&p.drift_mult));
        }
        let mut fast = CellModel::from_plan(plans[0].clone(), true);
        let mut slow = fast.clone();
        fast.drift_mult = 1.2;
        slow.drift_mult = 0.8;
        fast.drift(Vec2::X, 10.0, 10.0);
        slow.drift(Vec2::X, 10.0, 10.0);
        let ratio =
            (fast.target - plans[0].target).length() / (slow.target - plans[0].target).length();
        assert!((ratio - 1.5).abs() < 1.0e-3);
    }

    #[test]
    fn voids_are_bounded_and_centred_on_cells() {
        let f = field(7, true);
        let voids = f.voids(60_000.0);
        assert_eq!(voids.len(), MAX_CELLS);
        for (void, cell) in voids.iter().zip(f.cells.iter()) {
            assert!((void.x - (cell.target.x + 60_000.0)).abs() < 1.0e-2);
            assert!((void.y - cell.target.y).abs() < 1.0e-2);
            assert!(void.w > 0.0 && void.w <= 1.0);
            assert!(void.z >= CELL_RADIUS_MIN_M);
        }
        for void in &voids[f.cells.len()..] {
            assert_eq!(*void, Vec4::ZERO);
        }
    }

    #[test]
    fn deck_erosion_is_a_soft_gaussian() {
        assert!((deck_erosion(0.0, 200.0, 0.8) - 0.8).abs() < 1.0e-6);
        assert!((deck_erosion(0.0, 200.0, 1.0) - 0.95).abs() < 1.0e-6);
        assert!((deck_erosion(200.0, 200.0, 1.0) - 0.6065).abs() < 1.0e-3);
        assert!(deck_erosion(600.0, 200.0, 1.0) < 0.02);
        assert_eq!(deck_erosion(0.0, 200.0, 0.0), 0.0);
        assert!(deck_erosion(0.0, 1.0, 2.0) <= 0.95);
        assert!(deck_erosion(300.0, 200.0, 1.0) < deck_erosion(100.0, 200.0, 1.0));
    }

    #[test]
    fn twelve_spots_are_created_unshadowed() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.add_systems(Startup, setup_sunbreak);
        app.update();
        let mut query = app.world_mut().query::<&SpotLight>();
        let lights: Vec<_> = query.iter(app.world()).collect();
        assert_eq!(lights.len(), MAX_CELLS);
        assert!(lights.iter().all(|light| !light.shadow_maps_enabled));
    }
}
