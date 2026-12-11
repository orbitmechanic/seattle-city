//! C1 gauntlet and capture harness (native, env-gated).
//!
//! `CANOPY_GAUNTLET=table|dash|captures` runs a scripted pose/config sequence
//! against the live viewer:
//!
//! - `table` — four matched-pose configs (proxies OFF, ON, ON+footprint LOD,
//!   ON at night) and a `canopy_perf_table.json` with avg/p50/p99.
//! - `dash` — two Mach-2 (650 m/s) crossings of the ring, samples every
//!   ~0.1 s and the bare-band recovery time in seconds.
//! - `captures` — the C1 album (Ballard aerial, Beacon Hill night carpet,
//!   dusk seam, footprint-LOD pair, stationing-panel UI check).
//!
//! The harness only stages poses, toggles the production resources and reads
//! `Time<Real>`; it does not fork the runtime. Every run is native-only in
//! practice (it writes files), and exits with AppExit::Success when done.

use std::path::PathBuf;

use bevy::prelude::*;
use bevy::render::view::screenshot::{Screenshot, save_to_disk};
use bevy::time::Real;
use serde_json::{Map, Value, json};

use crate::camera_authority::{StagedPose, stage_look_at};
use crate::citypack::STREAM_WORLD_OFFSET;
use crate::clock::SimClock;
use crate::geology::Geology;
use crate::tree_canopy::TreeCanopy;
use crate::tree_debug::{DebugMode, DebugView};
use crate::trees::Trees;
use crate::weather::{Weather, WeatherKind};

const DASH_SPEED: f32 = 650.0; // Mach 2 at sea level, the app's supersonic figure.
const MEASURE_SECS: f32 = 5.0;
const FILL_MAX_SECS: f32 = 60.0;
const CAPTURE_WAIT: f32 = 1.6;
const NIGHT_MINUTE: f64 = 22.0 * 60.0;
const DUSK_MINUTE: f64 = 19.25 * 60.0;

#[derive(Debug, Clone, Copy)]
struct Pose {
    label: &'static str,
    x: f32,
    z: f32,
    eye: f32,
    look: [f32; 3],
}

const BALLARD_AERIAL: Pose = Pose {
    label: "ballard_aerial",
    x: -3658.0,
    z: -6945.0,
    eye: 600.0,
    look: [-3900.0, -100.0, -6000.0],
};

/// The exact pose of the committed C1 perf table (eye 210, overcast). The C2
/// debug-OFF guard must be measured here, not at the newer capture pose.
const BALLARD_TABLE: Pose = Pose {
    label: "ballard_table",
    x: -3658.0,
    z: -6945.0,
    eye: 210.0,
    look: [-4200.0, 25.0, -6300.0],
};

const BEACON_NIGHT: Pose = Pose {
    label: "beacon_night",
    x: 1808.0,
    z: 3257.0,
    eye: 170.0,
    look: [1100.0, 15.0, 2350.0],
};

const SEAM_DUSK: Pose = Pose {
    label: "seam_dusk",
    x: -3658.0,
    z: -6945.0,
    eye: 350.0,
    look: [-4300.0, -50.0, -6000.0],
};

/// C2.1 V2 album: ~110 m over a treed slope near the seam, all tiers in frame.
const V2_SLOPE: Pose = Pose {
    label: "v2_slope",
    x: -2662.8,
    z: -4800.0,
    eye: 100.0,
    look: [-2662.8, 0.0, -5000.0],
};

/// C2.1 V1 album: low near the 1050 m boundary looking outward.
const V1_SEAM_LOW: Pose = Pose {
    label: "v1_seam_low",
    x: -2662.8,
    z: -4600.0,
    eye: 40.0,
    look: [-2662.8, 5.0, -5700.0],
};

const BALLARD_LOD: Pose = Pose {
    label: "ballard_lod",
    x: -3658.0,
    z: -6945.0,
    eye: 90.0,
    look: [-4300.0, 18.0, -6100.0],
};

/// Two adjacent frames either side of the 2 km low-deck snap boundary at
/// x = -4000, same world look target. The FBM pattern must not jump.
const SNAP_EDGE_A: Pose = Pose {
    label: "snap_edge_a",
    x: -3990.0,
    z: -6945.0,
    eye: 600.0,
    look: [-4300.0, -100.0, -6000.0],
};

const SNAP_EDGE_B: Pose = Pose {
    label: "snap_edge_b",
    x: -4010.0,
    z: -6945.0,
    eye: 600.0,
    look: [-4300.0, -100.0, -6000.0],
};

/// Sunbreak field captures: above the low deck, looking down across Ballard
/// and the ring of cells. The deck top and its holes share the frame with the
/// pools below.
const SUNBREAK_WIDE: Pose = Pose {
    label: "sunbreak_field",
    x: -3_658.0,
    z: -6_945.0,
    eye: 500.0,
    look: [-4_200.0, -50.0, -6_200.0],
};

/// High void view: the deck holes are the subject, the pools sit under them.
const SUNBREAK_VOIDS: Pose = Pose {
    label: "sunbreak_voids",
    x: -3_658.0,
    z: -6_945.0,
    eye: 900.0,
    look: [-4_200.0, 0.0, -6_300.0],
};

const SUN_LOW: Pose = Pose {
    label: "sun_low",
    x: -3658.0,
    z: -6945.0,
    eye: 180.0,
    look: [-5500.0, 250.0, -7800.0],
};

#[derive(Debug, Clone, Copy)]
enum Action {
    Pose(Pose),
    Clock(f64),
    Canopy(bool),
    SunbreakOff,
    Footprint(bool),
    Fov(f32),
    Weather(WeatherKind),
    CloudCover(f32),
    Wait(f32),
    WaitStable {
        max: f32,
    },
    Measure {
        name: &'static str,
        secs: f32,
    },
    ClockSweep {
        from: f64,
        to: f64,
        secs: f32,
        name: &'static str,
    },
    Capture(&'static str),
    Dash {
        name: &'static str,
        secs: f32,
        dir: f32,
        reset: bool,
    },
    Recover {
        max: f32,
    },
    Debug(DebugMode),
    Stress {
        secs: f32,
        cycle: bool,
    },
    ForceWindow,
    Finish,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Table,
    Dash,
    Captures,
    Debug,
    Pair,
    LightBake,
    GlowPair,
    GlowCaptures,
    GlowDusk,
    LodFlip,
    DeckAnchor,
    CloudPair,
    CloudCaptures,
    Sunbreak,
}

impl Mode {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "table" => Some(Self::Table),
            "dash" => Some(Self::Dash),
            "captures" => Some(Self::Captures),
            "debug" => Some(Self::Debug),
            "pair" => Some(Self::Pair),
            "lightbake" => Some(Self::LightBake),
            "glowpair" => Some(Self::GlowPair),
            "glowcaptures" => Some(Self::GlowCaptures),
            "glowdusk" => Some(Self::GlowDusk),
            "lodflip" => Some(Self::LodFlip),
            "deckanchor" => Some(Self::DeckAnchor),
            "cloudpair" => Some(Self::CloudPair),
            "cloudcaptures" => Some(Self::CloudCaptures),
            "sunbreak" => Some(Self::Sunbreak),
            _ => None,
        }
    }

    fn report_name(self) -> &'static str {
        match self {
            Self::Table => "canopy_perf_table.json",
            Self::Dash => "canopy_perf_dash.json",
            Self::Captures => "canopy_captures.json",
            Self::Debug => "canopy_debug_perf.json",
            Self::Pair => "canopy_perf_c3.json",
            Self::LightBake => "canopy_lightbake.json",
            Self::GlowPair => "canopy_glow_pair.json",
            Self::GlowCaptures => "canopy_glow_captures.json",
            Self::GlowDusk => "canopy_glow_dusk.json",
            Self::LodFlip => "canopy_lod_decision.json",
            Self::DeckAnchor => "canopy_deck_anchor.json",
            Self::CloudPair => "canopy_cloud_pair.json",
            Self::CloudCaptures => "canopy_cloud_captures.json",
            Self::Sunbreak => "canopy_sunbreak.json",
        }
    }
}

#[derive(Resource)]
struct Gauntlet {
    mode: Mode,
    actions: Vec<Action>,
    index: usize,
    entered: bool,
    elapsed: f32,
    samples: Vec<f32>,
    results: Map<String, Value>,
    stable_elapsed: f32,
    last_columns: usize,
    last_tiles: usize,
    steady_columns: usize,
    pos: Pose,
    dash_min: usize,
    dash_peak_ms: f32,
    dash_samples: Vec<Value>,
    recovery_s: f32,
    recovery_armed: bool,
    window_forced: bool,
    stress_mode_timer: f32,
    stress_min: usize,
    stress_changes: u32,
}

pub struct CanopyGauntletPlugin;

impl Plugin for CanopyGauntletPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, gauntlet_setup)
            .add_systems(Update, gauntlet_step);
    }
}

fn gauntlet_setup(mut commands: Commands) {
    let Some(raw) = std::env::var("CANOPY_GAUNTLET").ok() else {
        return;
    };
    let Some(mode) = Mode::parse(&raw) else {
        warn!(
            "CANOPY_GAUNTLET: unknown mode '{raw}' (table|dash|captures|debug|pair|lightbake|glowpair|glowcaptures|glowdusk|lodflip|deckanchor|cloudpair|cloudcaptures|sunbreak)"
        );
        return;
    };
    let actions = match mode {
        Mode::Table => vec![
            Action::Pose(BALLARD_TABLE),
            Action::Clock(12.0 * 60.0),
            Action::Canopy(false),
            Action::Wait(4.0),
            Action::Measure {
                name: "off",
                secs: MEASURE_SECS,
            },
            Action::Canopy(true),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Measure {
                name: "on",
                secs: MEASURE_SECS,
            },
            Action::Footprint(true),
            Action::Wait(1.0),
            Action::Measure {
                name: "footprint",
                secs: MEASURE_SECS,
            },
            Action::Clock(NIGHT_MINUTE),
            Action::Wait(2.0),
            Action::Measure {
                name: "night",
                secs: MEASURE_SECS,
            },
            Action::Finish,
        ],
        Mode::Dash => vec![
            Action::Pose(BALLARD_AERIAL),
            Action::Clock(12.0 * 60.0),
            Action::Canopy(true),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Dash {
                name: "outbound",
                secs: 8.0,
                dir: 1.0,
                reset: true,
            },
            Action::Dash {
                name: "inbound",
                secs: 8.0,
                dir: -1.0,
                reset: false,
            },
            Action::Recover { max: 30.0 },
            Action::Finish,
        ],
        Mode::Captures => vec![
            Action::Pose(BALLARD_AERIAL),
            Action::Clock(12.0 * 60.0),
            Action::Weather(WeatherKind::Clear),
            Action::Canopy(true),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("canopy_ballard_aerial.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(BEACON_NIGHT),
            Action::Clock(NIGHT_MINUTE),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Capture("canopy_carpet_night.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(SEAM_DUSK),
            Action::Clock(DUSK_MINUTE),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Capture("canopy_seam_dusk.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(BALLARD_LOD),
            Action::Clock(12.0 * 60.0),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Footprint(false),
            Action::Wait(1.0),
            Action::Capture("canopy_lod_off.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Footprint(true),
            Action::Wait(1.0),
            Action::Capture("canopy_lod_on.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Capture("canopy_ui_check.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Finish,
        ],
        Mode::Debug => vec![
            Action::Pose(BALLARD_TABLE),
            Action::Clock(12.0 * 60.0),
            Action::Canopy(true),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Measure {
                name: "debug_off",
                secs: MEASURE_SECS,
            },
            Action::Debug(DebugMode::Ring),
            Action::Wait(0.8),
            Action::Measure {
                name: "v0",
                secs: MEASURE_SECS,
            },
            Action::Debug(DebugMode::Stream),
            Action::Wait(0.5),
            Action::Measure {
                name: "v1",
                secs: MEASURE_SECS,
            },
            Action::Debug(DebugMode::Lod),
            Action::Wait(0.5),
            Action::Measure {
                name: "v2",
                secs: MEASURE_SECS,
            },
            Action::Stress {
                secs: 12.0,
                cycle: false,
            },
            Action::Stress {
                secs: 12.0,
                cycle: true,
            },
            Action::Debug(DebugMode::Off),
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Weather(WeatherKind::Clear),
            Action::Clock(12.0 * 60.0),
            Action::Pose(BALLARD_AERIAL),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Debug(DebugMode::Ring),
            Action::Wait(1.0),
            Action::Capture("dbg_v0_ring_heatmap.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(V1_SEAM_LOW),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Debug(DebugMode::Stream),
            Action::Wait(0.6),
            Action::Capture("dbg_v1_tile_stream.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(V2_SLOPE),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Debug(DebugMode::Lod),
            Action::Wait(0.6),
            Action::Capture("dbg_v2_lod_codes.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(SEAM_DUSK),
            Action::Clock(12.0 * 60.0),
            Action::Weather(WeatherKind::Clear),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Debug(DebugMode::Stream),
            Action::Wait(0.6),
            Action::Capture("dbg_seam_annulus.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Finish,
        ],
        Mode::Pair => vec![
            Action::Pose(BALLARD_TABLE),
            Action::Clock(12.0 * 60.0),
            Action::Canopy(true),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Measure {
                name: "ballard_day",
                secs: MEASURE_SECS,
            },
            Action::Clock(NIGHT_MINUTE),
            Action::Wait(2.0),
            Action::Measure {
                name: "ballard_night",
                secs: MEASURE_SECS,
            },
            Action::Pose(V2_SLOPE),
            Action::Clock(12.0 * 60.0),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Measure {
                name: "wallingford_day",
                secs: MEASURE_SECS,
            },
            Action::Clock(NIGHT_MINUTE),
            Action::Wait(2.0),
            Action::Measure {
                name: "wallingford_night",
                secs: MEASURE_SECS,
            },
            Action::Finish,
        ],
        Mode::LightBake => vec![
            Action::Canopy(true),
            Action::Pose(V2_SLOPE),
            Action::Clock(12.0 * 60.0),
            Action::Weather(WeatherKind::Overcast),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("lightbake_day_wallingford.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(BEACON_NIGHT),
            Action::Clock(NIGHT_MINUTE),
            Action::Weather(WeatherKind::Clear),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Wait(2.0),
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("lightbake_night_carpet.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(SEAM_DUSK),
            Action::Clock(DUSK_MINUTE),
            Action::Weather(WeatherKind::Fair),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Wait(1.0),
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("lightbake_dusk_seam.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Finish,
        ],
        Mode::GlowPair => vec![
            Action::Canopy(true),
            Action::Pose(BALLARD_TABLE),
            Action::Clock(12.0 * 60.0),
            Action::Weather(WeatherKind::Overcast),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Measure {
                name: "ballard_day",
                secs: MEASURE_SECS,
            },
            Action::Pose(BEACON_NIGHT),
            Action::Clock(NIGHT_MINUTE),
            Action::Weather(WeatherKind::Clear),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Wait(2.0),
            Action::Measure {
                name: "beacon_night",
                secs: MEASURE_SECS,
            },
            Action::Pose(SEAM_DUSK),
            Action::Clock(DUSK_MINUTE),
            Action::Weather(WeatherKind::Fair),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::ClockSweep {
                from: DUSK_MINUTE,
                to: 19.625 * 60.0,
                secs: 6.0,
                name: "dusk_sweep",
            },
            Action::Finish,
        ],
        Mode::GlowCaptures => vec![
            Action::Canopy(true),
            Action::Pose(V2_SLOPE),
            Action::Clock(12.0 * 60.0),
            Action::Weather(WeatherKind::Overcast),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("glowday_identity.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(BEACON_NIGHT),
            Action::Clock(NIGHT_MINUTE),
            Action::Weather(WeatherKind::Clear),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Wait(2.0),
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("glownight_carpet.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(V2_SLOPE),
            Action::Clock(NIGHT_MINUTE),
            Action::Weather(WeatherKind::Clear),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Wait(2.0),
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("glownight_wallingford.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(SEAM_DUSK),
            Action::Clock(DUSK_MINUTE),
            Action::Weather(WeatherKind::Fair),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Wait(1.0),
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("glowdusk_identity.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::ClockSweep {
                from: DUSK_MINUTE,
                to: 19.625 * 60.0,
                secs: 6.0,
                name: "dusk_sweep",
            },
            Action::Wait(0.5),
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("glowdusk_transition.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Finish,
        ],
        Mode::GlowDusk => vec![
            Action::Canopy(true),
            Action::Pose(SEAM_DUSK),
            Action::Clock(DUSK_MINUTE),
            Action::Weather(WeatherKind::Fair),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Wait(1.0),
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("glowdusk_identity.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::ClockSweep {
                from: DUSK_MINUTE,
                to: 19.625 * 60.0,
                secs: 6.0,
                name: "dusk_sweep",
            },
            Action::Wait(0.5),
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("glowdusk_transition.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Finish,
        ],
        Mode::LodFlip => vec![
            Action::Canopy(true),
            Action::Pose(V2_SLOPE),
            Action::Clock(12.0 * 60.0),
            Action::Weather(WeatherKind::Clear),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::ForceWindow,
            Action::Footprint(false),
            Action::Debug(DebugMode::Lod),
            Action::Wait(1.0),
            Action::Capture("lodflip_distancelod.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Footprint(true),
            Action::Wait(1.0),
            Action::Capture("lodflip_footprintlod.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Debug(DebugMode::Off),
            Action::Footprint(false),
            Action::Wait(1.0),
            Action::Capture("lodflip_scene_distance.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Footprint(true),
            Action::Wait(1.0),
            Action::Capture("lodflip_scene_footprint.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Fov(25.0),
            Action::Footprint(false),
            Action::Wait(1.0),
            Action::Measure {
                name: "zoom25_dist",
                secs: MEASURE_SECS,
            },
            Action::Footprint(true),
            Action::Wait(1.0),
            Action::Measure {
                name: "zoom25_fp",
                secs: MEASURE_SECS,
            },
            Action::Fov(100.0),
            Action::Footprint(false),
            Action::Wait(1.0),
            Action::Measure {
                name: "wide100_dist",
                secs: MEASURE_SECS,
            },
            Action::Footprint(true),
            Action::Wait(1.0),
            Action::Measure {
                name: "wide100_fp",
                secs: MEASURE_SECS,
            },
            Action::Fov(70.0),
            Action::Finish,
        ],
        Mode::DeckAnchor => vec![
            Action::Canopy(true),
            Action::Pose(BALLARD_AERIAL),
            Action::Clock(12.0 * 60.0),
            Action::Weather(WeatherKind::Overcast),
            Action::Wait(3.0),
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("decksnap_ballard.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(V2_SLOPE),
            Action::Clock(12.0 * 60.0),
            Action::Weather(WeatherKind::Fair),
            Action::Wait(3.0),
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("decksnap_slope.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(BEACON_NIGHT),
            Action::Clock(NIGHT_MINUTE),
            Action::Weather(WeatherKind::Clear),
            Action::Wait(3.0),
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("decksnap_beacon.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(SNAP_EDGE_A),
            Action::Clock(12.0 * 60.0),
            Action::Weather(WeatherKind::Overcast),
            Action::Wait(3.0),
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("decksnap_wrap_a.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(SNAP_EDGE_B),
            Action::Wait(2.0),
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("decksnap_wrap_b.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(V2_SLOPE),
            Action::Clock(12.0 * 60.0),
            Action::Weather(WeatherKind::Fair),
            Action::Wait(3.0),
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("decksnap_top.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Finish,
        ],
        Mode::CloudPair => vec![
            Action::Canopy(true),
            Action::Pose(BALLARD_AERIAL),
            Action::Clock(12.0 * 60.0),
            Action::Weather(WeatherKind::Fair),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Measure {
                name: "ballard_fair_day",
                secs: MEASURE_SECS,
            },
            Action::Weather(WeatherKind::Overcast),
            Action::Wait(2.0),
            Action::Measure {
                name: "ballard_overcast_day",
                secs: MEASURE_SECS,
            },
            Action::Pose(V2_SLOPE),
            Action::Weather(WeatherKind::Fair),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Measure {
                name: "slope_fair_day",
                secs: MEASURE_SECS,
            },
            Action::Weather(WeatherKind::Overcast),
            Action::Wait(2.0),
            Action::Measure {
                name: "slope_overcast_day",
                secs: MEASURE_SECS,
            },
            Action::Pose(BEACON_NIGHT),
            Action::Clock(NIGHT_MINUTE),
            Action::Weather(WeatherKind::Clear),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Wait(2.0),
            Action::Measure {
                name: "beacon_night",
                secs: MEASURE_SECS,
            },
            Action::Finish,
        ],
        Mode::CloudCaptures => vec![
            Action::Canopy(true),
            Action::Pose(BALLARD_AERIAL),
            Action::Clock(12.0 * 60.0),
            Action::Weather(WeatherKind::Overcast),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("cloudshadows_ballard.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(V2_SLOPE),
            Action::Weather(WeatherKind::Fair),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("cloudshadows_slope.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(BEACON_NIGHT),
            Action::Clock(NIGHT_MINUTE),
            Action::Weather(WeatherKind::Clear),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Wait(2.0),
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("cloudshadows_night_identity.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(SUN_LOW),
            Action::Clock(17.5 * 60.0),
            Action::Weather(WeatherKind::Fair),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("cloudshadows_beams.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Pose(V2_SLOPE),
            Action::Clock(12.0 * 60.0),
            Action::Weather(WeatherKind::Fair),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("cloudshadows_drift_0.png"),
            Action::Wait(4.0),
            Action::Capture("cloudshadows_drift_1.png"),
            Action::Wait(4.0),
            Action::Capture("cloudshadows_drift_2.png"),
            Action::Wait(4.0),
            Action::Capture("cloudshadows_drift_3.png"),
            Action::Wait(4.0),
            Action::Capture("cloudshadows_drift_4.png"),
            Action::Wait(4.0),
            Action::Capture("cloudshadows_drift_5.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Finish,
        ],
        Mode::Sunbreak => vec![
            // C5.4 field protocol. The field is seeded and pinned so every
            // frame is reproducible:
            //   SUNBREAK_IDLE_MIN=0 SUNBREAK_CELLS=8 SUNBREAK_STAGGER=10
            //   SUNBREAK_ACTIVE_MIN=25 SUNBREAK_SEED=12345
            //   SUNBREAK_ONE_SHOT=1 (no respawn while the first field fades)
            //   SUNBREAK_INTENSITY=1200000000000 (the default)
            Action::Canopy(true),
            Action::Pose(SUNBREAK_WIDE),
            Action::Clock(12.0 * 60.0),
            Action::CloudCover(0.65),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::ForceWindow,
            Action::Wait(0.8),
            // Staggered fade-in: early cells are half lit, late cells dormant.
            Action::ClockSweep {
                from: 12.0 * 60.0,
                to: 12.0 * 60.0 + 12.0,
                secs: 2.0,
                name: "sb_in",
            },
            Action::Wait(0.5),
            Action::Capture("sunbreak_breathing_a.png"),
            // All cells have started and faded in by +30 min.
            Action::ClockSweep {
                from: 12.0 * 60.0 + 12.0,
                to: 12.0 * 60.0 + 34.0,
                secs: 3.0,
                name: "sb_full",
            },
            Action::Wait(0.5),
            Action::Capture("sunbreak_field_wide.png"),
            Action::Pose(SUNBREAK_VOIDS),
            Action::Wait(2.0),
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("sunbreak_voids_above.png"),
            // Staggered fade-out: the early cells are already gone, the late
            // cells are still near full (active 25 min, starts 0-10 min).
            Action::Pose(SUNBREAK_WIDE),
            Action::ClockSweep {
                from: 12.0 * 60.0 + 34.0,
                to: 13.0 * 60.0 + 8.0,
                secs: 3.0,
                name: "sb_out",
            },
            Action::Wait(0.6),
            Action::Capture("sunbreak_breathing_b.png"),
            Action::SunbreakOff,
            Action::ClockSweep {
                from: 13.0 * 60.0 + 8.0,
                to: 13.0 * 60.0 + 50.0,
                secs: 1.0,
                name: "sb_off",
            },
            Action::Pose(BEACON_NIGHT),
            Action::Clock(NIGHT_MINUTE),
            Action::Weather(WeatherKind::Clear),
            Action::WaitStable { max: FILL_MAX_SECS },
            Action::Wait(2.0),
            Action::ForceWindow,
            Action::Wait(0.6),
            Action::Capture("sunbreak_night_identity.png"),
            Action::Wait(CAPTURE_WAIT),
            Action::Finish,
        ],
    };
    info!("CANOPY_GAUNTLET: mode {raw}, {} actions", actions.len());
    commands.insert_resource(Gauntlet {
        mode,
        actions,
        index: 0,
        entered: false,
        elapsed: 0.0,
        samples: Vec::new(),
        results: Map::new(),
        stable_elapsed: 0.0,
        last_columns: usize::MAX,
        last_tiles: usize::MAX,
        steady_columns: 0,
        pos: BALLARD_AERIAL,
        dash_min: usize::MAX,
        dash_peak_ms: 0.0,
        dash_samples: Vec::new(),
        recovery_s: 0.0,
        recovery_armed: false,
        window_forced: false,
        stress_mode_timer: 0.0,
        stress_min: usize::MAX,
        stress_changes: 0,
    });
}

/// The screenshots must be 1440x900. On this Hyprland desktop the viewer opens
/// tiled into half the monitor (941x1030), so the first capture floats and
/// resizes the game window through `hyprctl`; other environments simply ignore
/// the missing command.
fn force_capture_window() {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::process::Command;
        let clients = Command::new("hyprctl").args(["clients", "-j"]).output();
        let Ok(clients) = clients else {
            return;
        };
        let Ok(list) = serde_json::from_slice::<Value>(&clients.stdout) else {
            return;
        };
        let Some(client) = list.as_array().and_then(|clients| {
            clients.iter().find(|client| {
                client["title"]
                    .as_str()
                    .is_some_and(|title| title.contains("Manhattan"))
            })
        }) else {
            return;
        };
        let Some(address) = client["address"].as_str().map(str::to_string) else {
            return;
        };
        let floating = client["floating"].as_bool().unwrap_or(false);
        // Hyprland 0.56 is Lua-only: dispatchers return tables and must be
        // fed to hl.dispatch. Plain `hyprctl dispatch` no longer works.
        let _ = Command::new("hyprctl")
            .args([
                "eval",
                &format!("hl.dispatch(hl.dsp.focus({{ window = 'address:{address}' }}))"),
            ])
            .status();
        if !floating {
            let _ = Command::new("hyprctl")
                .args([
                    "eval",
                    "hl.dispatch(hl.dsp.window.float({ action = \"toggle\" }))",
                ])
                .status();
        }
        let _ = Command::new("hyprctl")
            .args([
                "eval",
                "hl.dispatch(hl.dsp.window.resize({ x = 1440, y = 900 }))",
            ])
            .status();
        let _ = Command::new("hyprctl")
            .args(["eval", "hl.dispatch(hl.dsp.window.center())"])
            .status();
        let size = Command::new("hyprctl")
            .args(["clients", "-j"])
            .output()
            .ok()
            .and_then(|output| serde_json::from_slice::<Value>(&output.stdout).ok())
            .and_then(|list| {
                list.as_array().and_then(|clients| {
                    clients
                        .iter()
                        .find(|client| client["address"].as_str() == Some(address.as_str()))
                        .and_then(|client| client["size"].as_array().cloned())
                })
            });
        let ok = size
            .as_ref()
            .and_then(|size| Some((size.first()?.as_u64()?, size.get(1)?.as_u64()?)))
            == Some((1440, 900));
        if ok {
            info!("CANOPY GAUNTLET: capture window size 1440x900");
        } else {
            warn!("CANOPY GAUNTLET: capture window is {size:?}, expected 1440x900");
        }
    }
}

fn gauntlet_step(world: &mut World) {
    let Some(mut state) = world.remove_resource::<Gauntlet>() else {
        return;
    };
    let dt = world
        .get_resource::<Time<Real>>()
        .map(|time| time.delta_secs())
        .unwrap_or(0.0)
        .min(0.25);
    let frame_ms = dt * 1000.0;
    let Some(action) = state.actions.get(state.index).copied() else {
        finish(world, &mut state);
        world.insert_resource(state);
        return;
    };
    if !state.entered {
        enter(world, &mut state, action, dt);
        state.entered = true;
        state.elapsed = 0.0;
    }
    state.elapsed += dt;

    match action {
        Action::Pose(_)
        | Action::Clock(_)
        | Action::Canopy(_)
        | Action::SunbreakOff
        | Action::Footprint(_)
        | Action::Fov(_)
        | Action::Weather(_)
        | Action::CloudCover(_)
        | Action::Debug(_)
        | Action::ForceWindow => {
            advance(&mut state);
        }
        Action::Wait(secs) => {
            if state.elapsed >= secs {
                advance(&mut state);
            }
        }
        Action::WaitStable { max } => {
            let (columns, tiles) = live_counts(world);
            // At the 24k cap the admission/drop churn moves the column count
            // by a handful per frame; that is steady state, not growth.
            let settled =
                columns.abs_diff(state.last_columns) <= 64 && tiles.abs_diff(state.last_tiles) == 0;
            if settled && state.last_columns != usize::MAX {
                state.stable_elapsed += dt;
            } else {
                state.stable_elapsed = 0.0;
                state.last_columns = columns;
                state.last_tiles = tiles;
            }
            if state.stable_elapsed >= 2.0 || state.elapsed >= max {
                state.steady_columns = columns;
                info!(
                    "CANOPY GAUNTLET: settled columns={} tiles={} after {:.1}s",
                    columns, tiles, state.elapsed
                );
                advance(&mut state);
            }
        }
        Action::Measure { name, secs } => {
            state.samples.push(frame_ms);
            if state.elapsed >= secs {
                let (columns, tiles) = live_counts(world);
                let (avg_fps, p50, p99) = summary(&state.samples);
                state.results.insert(
                    name.to_string(),
                    json!({
                        "avg_fps": round1(avg_fps),
                        "p50_ms": round2(p50),
                        "p99_ms": round2(p99),
                        "samples": state.samples.len(),
                        "columns": columns,
                        "tiles": tiles,
                    }),
                );
                info!(
                    "CANOPY GAUNTLET: {name} avg {avg_fps:.1} fps p50 {p50:.1} ms p99 {p99:.1} ms columns {columns} tiles {tiles}"
                );
                advance(&mut state);
            }
        }
        Action::ClockSweep {
            from,
            to,
            secs,
            name,
        } => {
            let t = (state.elapsed / secs.max(0.001)).clamp(0.0, 1.0);
            if let Some(mut clock) = world.get_resource_mut::<SimClock>() {
                clock.minute_of_day = from + (to - from) * t as f64;
            }
            state.samples.push(frame_ms);
            if state.elapsed >= secs {
                let (avg_fps, p50, p99) = summary(&state.samples);
                let max_ms = state.samples.iter().copied().fold(0.0_f32, f32::max);
                state.results.insert(
                    name.to_string(),
                    json!({
                        "avg_fps": round1(avg_fps),
                        "p50_ms": round2(p50),
                        "p99_ms": round2(p99),
                        "max_ms": round2(max_ms),
                        "samples": state.samples.len(),
                        "from_minute": from,
                        "to_minute": to,
                    }),
                );
                info!(
                    "CANOPY GAUNTLET: {name} avg {avg_fps:.1} fps p50 {p50:.1} ms p99 {p99:.1} max {max_ms:.1} ms"
                );
                advance(&mut state);
            }
        }
        Action::Capture(_) => {
            if state.elapsed >= CAPTURE_WAIT {
                advance(&mut state);
            }
        }
        Action::Dash {
            name,
            secs,
            dir,
            reset: _,
        } => {
            state.pos.x += dir * DASH_SPEED * dt;
            stage_pose(world, state.pos, Some(400.0));
            let (columns, _tiles) = live_counts(world);
            state.dash_min = state.dash_min.min(columns);
            state.dash_peak_ms = state.dash_peak_ms.max(frame_ms);
            if state.dash_samples.len() < 400 {
                state.dash_samples.push(json!({
                    "t": round1(state.elapsed),
                    "columns": columns,
                }));
            }
            if state.elapsed >= secs {
                state.results.insert(
                    format!("{name}_dash"),
                    json!({
                        "min_columns": if state.dash_min == usize::MAX { 0 } else { state.dash_min },
                        "p99_ms": round2(state.dash_peak_ms),
                        "samples": state.dash_samples,
                    }),
                );
                info!(
                    "CANOPY GAUNTLET: {name} min columns {}, peak {:.1} ms",
                    if state.dash_min == usize::MAX {
                        0
                    } else {
                        state.dash_min
                    },
                    state.dash_peak_ms
                );
                state.dash_min = usize::MAX;
                state.dash_peak_ms = 0.0;
                state.dash_samples.clear();
                advance(&mut state);
            }
        }
        Action::Recover { max } => {
            let (columns, _tiles) = live_counts(world);
            let target = ((state.steady_columns as f32) * 0.9) as usize;
            if !state.recovery_armed {
                state.recovery_armed = true;
                state.recovery_s = 0.0;
            }
            if columns >= target || state.elapsed >= max {
                state.recovery_s = state.elapsed;
                state.results.insert(
                    "recovery".to_string(),
                    json!({
                        "steady_columns": state.steady_columns,
                        "target_columns": target,
                        "end_columns": columns,
                        "recovery_s": round2(state.recovery_s),
                    }),
                );
                info!(
                    "CANOPY GAUNTLET: recovery {:.2}s ({} -> {} of {} steady)",
                    state.recovery_s, target, columns, state.steady_columns
                );
                advance(&mut state);
            }
        }
        Action::Stress { secs, cycle } => {
            state.pos.x += DASH_SPEED * dt;
            stage_pose(world, state.pos, Some(400.0));
            if cycle {
                state.stress_mode_timer += dt;
                if state.stress_mode_timer >= 2.0 {
                    state.stress_mode_timer = 0.0;
                    state.stress_changes += 1;
                    if let Some(mut view) = world.get_resource_mut::<DebugView>() {
                        view.mode = view.mode.next();
                    }
                }
            }
            let (columns, _tiles) = live_counts(world);
            state.stress_min = state.stress_min.min(columns);
            state.samples.push(frame_ms);
            if state.elapsed >= secs {
                let (avg_fps, p50, p99) = summary(&state.samples);
                let max_ms = state.samples.iter().copied().fold(0.0, f32::max);
                let name = if cycle { "stress_debug" } else { "stress_off" };
                state.results.insert(
                    name.to_string(),
                    json!({
                        "avg_fps": round1(avg_fps),
                        "p50_ms": round2(p50),
                        "p99_ms": round2(p99),
                        "max_ms": round2(max_ms),
                        "min_columns": if state.stress_min == usize::MAX { 0 } else { state.stress_min },
                        "mode_changes": state.stress_changes,
                        "samples": state.samples.len(),
                    }),
                );
                info!(
                    "CANOPY GAUNTLET: {name} avg {avg_fps:.1} fps p50 {p50:.1} p99 {p99:.1} max {max_ms:.1} ms modes {}",
                    state.stress_changes
                );
                if let Some(mut view) = world.get_resource_mut::<DebugView>() {
                    view.mode = DebugMode::Off;
                }
                advance(&mut state);
            }
        }
        Action::Finish => finish(world, &mut state),
    }

    if state.index >= state.actions.len() {
        // finish() already wrote and requested exit; keep the resource coherent.
    }
    world.insert_resource(state);
}

fn enter(world: &mut World, state: &mut Gauntlet, action: Action, dt: f32) {
    match action {
        Action::Pose(pose) => {
            state.pos = pose;
            stage_pose(world, pose, None);
            state.stable_elapsed = 0.0;
            state.last_columns = usize::MAX;
            state.last_tiles = usize::MAX;
        }
        Action::Clock(minute) => {
            if let Some(mut clock) = world.get_resource_mut::<SimClock>() {
                clock.minute_of_day = minute;
            }
        }
        Action::Canopy(on) => {
            if let Some(mut canopy) = world.get_resource_mut::<TreeCanopy>() {
                canopy.user_enabled = on;
            }
        }
        Action::SunbreakOff => {
            if let Some(mut sunbreak) = world.get_resource_mut::<crate::sunbreak::Sunbreak>() {
                sunbreak.disabled = true;
            }
        }
        Action::Footprint(on) => {
            if let Some(mut trees) = world.get_resource_mut::<Trees>() {
                trees.footprint_lod = on;
            }
        }
        Action::Fov(degrees) => {
            if let Ok(mut projection) = world
                .query_filtered::<&mut Projection, With<crate::camera::FlyCamera>>()
                .single_mut(world)
                && let Projection::Perspective(perspective) = &mut *projection
            {
                perspective.fov = degrees.to_radians();
            }
        }
        Action::Weather(kind) => {
            if let Some(mut weather) = world.get_resource_mut::<Weather>() {
                weather.auto = false;
                weather.force(kind);
            }
        }
        Action::CloudCover(cover) => {
            if let Some(mut weather) = world.get_resource_mut::<Weather>() {
                weather.auto = false;
                weather.forced_cover = Some(cover);
                weather.cloud_cover = cover;
                weather.precipitation = 0.0;
                weather.storm = 0.0;
                weather.target = WeatherKind::Overcast;
            }
        }
        Action::Dash { reset: true, .. } => {
            state.pos = BALLARD_AERIAL;
            state.dash_min = usize::MAX;
            state.dash_peak_ms = 0.0;
            state.dash_samples.clear();
            state.recovery_armed = false;
            let _ = dt;
        }
        Action::Dash { reset: false, .. } => {
            state.dash_min = usize::MAX;
            state.dash_peak_ms = 0.0;
            state.dash_samples.clear();
            state.recovery_armed = false;
        }
        Action::Recover { .. } => {
            state.recovery_armed = false;
        }
        Action::Capture(name) => {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("captures")
                .join(name);
            info!("CANOPY GAUNTLET: capture {}", path.display());
            world
                .spawn(Screenshot::primary_window())
                .observe(save_to_disk(path));
            if let Some(list) = state
                .results
                .entry("captures".to_string())
                .or_insert_with(|| json!([]))
                .as_array_mut()
            {
                list.push(json!(name));
            }
        }
        Action::Debug(kind) => {
            if let Some(mut view) = world.get_resource_mut::<DebugView>() {
                view.mode = kind;
            }
        }
        Action::Stress { .. } => {
            state.pos = BALLARD_AERIAL;
            state.samples.clear();
            state.stress_mode_timer = 0.0;
            state.stress_min = usize::MAX;
            state.stress_changes = 1;
            if let Some(mut view) = world.get_resource_mut::<DebugView>() {
                view.mode = DebugMode::Off;
            }
        }
        Action::ForceWindow => {
            force_capture_window();
            state.window_forced = true;
        }
        Action::Measure { .. } => {
            state.samples.clear();
        }
        Action::ClockSweep { from, .. } => {
            state.samples.clear();
            if let Some(mut clock) = world.get_resource_mut::<SimClock>() {
                clock.minute_of_day = from;
            }
        }
        _ => {}
    }
}

fn advance(state: &mut Gauntlet) {
    state.index += 1;
    state.entered = false;
    state.elapsed = 0.0;
    state.stable_elapsed = 0.0;
    state.last_columns = usize::MAX;
    state.last_tiles = usize::MAX;
    state.samples.clear();
}

fn stage_pose(world: &mut World, pose: Pose, look_ahead: Option<f32>) {
    let Some(geology) = world.get_resource::<Geology>() else {
        return;
    };
    let ground = geology.dem.height(pose.x, pose.z);
    let look = match look_ahead {
        Some(ahead) => [pose.x + ahead, 0.0, pose.z],
        None => pose.look,
    };
    let Some(mut staged) = world.get_resource_mut::<StagedPose>() else {
        return;
    };
    stage_look_at(
        &mut staged,
        "canopy_gauntlet",
        Vec3::new(STREAM_WORLD_OFFSET + pose.x, ground + pose.eye, pose.z),
        Vec3::new(STREAM_WORLD_OFFSET + look[0], ground + look[1], look[2]),
        pose.label,
    );
}

fn live_counts(world: &World) -> (usize, usize) {
    world
        .get_resource::<TreeCanopy>()
        .map(|canopy| (canopy.columns, canopy.tile_count()))
        .unwrap_or((0, 0))
}

fn summary(samples: &[f32]) -> (f32, f32, f32) {
    if samples.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let avg_ms = samples.iter().sum::<f32>() / samples.len() as f32;
    let mut sorted = samples.to_vec();
    sorted.sort_by(f32::total_cmp);
    let pick = |p: f32| {
        let index = ((sorted.len() - 1) as f32 * p).round() as usize;
        sorted[index.min(sorted.len() - 1)]
    };
    (1000.0 / avg_ms.max(0.001), pick(0.50), pick(0.99))
}

fn round1(value: f32) -> f32 {
    (value * 10.0).round() / 10.0
}

fn round2(value: f32) -> f32 {
    (value * 100.0).round() / 100.0
}

fn finish(world: &mut World, state: &mut Gauntlet) {
    if state.results.contains_key("finished") {
        return;
    }
    state.results.insert("finished".to_string(), json!(true));
    state.results.insert(
        "mode".to_string(),
        json!(match state.mode {
            Mode::Table => "table",
            Mode::Dash => "dash",
            Mode::Captures => "captures",
            Mode::Debug => "debug",
            Mode::Pair => "pair",
            Mode::LightBake => "lightbake",
            Mode::GlowPair => "glowpair",
            Mode::GlowCaptures => "glowcaptures",
            Mode::GlowDusk => "glowdusk",
            Mode::LodFlip => "lodflip",
            Mode::DeckAnchor => "deckanchor",
            Mode::CloudPair => "cloudpair",
            Mode::CloudCaptures => "cloudcaptures",
            Mode::Sunbreak => "sunbreak",
        }),
    );
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("datasets/seattle")
        .join(state.mode.report_name());
    let body = serde_json::to_string_pretty(&Value::Object(state.results.clone()))
        .unwrap_or_else(|_| "{}".to_string());
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(error) = std::fs::write(&path, body + "\n") {
        warn!("CANOPY GAUNTLET: write {}: {error}", path.display());
    } else {
        info!("CANOPY GAUNTLET: wrote {}", path.display());
    }
    world.write_message(AppExit::Success);
}
