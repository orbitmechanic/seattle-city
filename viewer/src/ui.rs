//! On-screen calendar/clock controls and status readout.

use bevy::{
    picking::hover::Hovered,
    prelude::*,
    ui_widgets::{Activate, Button},
};

use crate::blocks::BlockLights;
use crate::camera::{ControlLayout, FlyCamera, MIN_CAMERA_HEIGHT, SpeedMode};
use crate::clock::{ClockAction, SimClock};
use crate::cloud_shadow::{COVERAGE_CENTER, COVERAGE_WORLD_M, CloudCoverage};
use crate::environment::{Environment, fog_cull_distance};
use crate::stationing::{
    CivilCoordinate, StationToggle, Stationing, StationingConfig, StationingState, toggle_station,
};
use crate::tree_canopy::TreeCanopy;
use crate::tree_debug::{DebugMode, DebugView, DebugViewLabel};
use crate::trees::Trees;
use crate::weather::Weather;

#[derive(Component)]
pub struct StatusText;

#[derive(Component)]
pub struct CoveragePanel;

#[derive(Component)]
pub struct CoverageMarker;

#[derive(Component)]
pub struct CoverageText;

#[derive(Component)]
pub struct ControlsText;

#[derive(Component)]
pub struct StationText;

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub struct StationButton(pub StationToggle);

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockButton(pub ClockAction);

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub struct TreeToggleLabel(pub TreeToggle);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeToggle {
    Canopy,
    PixelLod,
}

fn button(base: &mut ChildSpawnerCommands, label: &str, action: ClockAction) {
    let mut entity = base.spawn((
        Button,
        ClockButton(action),
        Hovered::default(),
        Node {
            min_width: px(64),
            height: px(28),
            padding: UiRect::horizontal(px(8)),
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            border: UiRect::all(px(1)),
            border_radius: BorderRadius::all(px(5)),
            ..default()
        },
        BackgroundColor(Color::srgba(0.12, 0.17, 0.25, 0.92)),
        BorderColor::all(Color::srgba(0.45, 0.62, 0.82, 0.75)),
    ));
    entity.with_children(|p| {
        p.spawn((
            Text::new(label),
            TextFont {
                font_size: FontSize::Px(13.0),
                ..default()
            },
            TextColor(Color::srgb(0.88, 0.93, 1.0)),
        ));
    });
    entity.observe(move |_: On<Activate>, mut clock: ResMut<SimClock>| {
        clock.apply(action);
    });
}

fn station_button(base: &mut ChildSpawnerCommands, label: &str, toggle: StationToggle) {
    let mut entity = base.spawn((
        Button,
        StationButton(toggle),
        Hovered::default(),
        Node {
            min_width: px(88),
            height: px(28),
            padding: UiRect::horizontal(px(8)),
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            border: UiRect::all(px(1)),
            border_radius: BorderRadius::all(px(5)),
            ..default()
        },
        BackgroundColor(Color::srgba(0.12, 0.17, 0.25, 0.92)),
        BorderColor::all(Color::srgba(0.45, 0.62, 0.82, 0.75)),
    ));
    entity.with_children(|p| {
        p.spawn((
            Text::new(label),
            TextFont {
                font_size: FontSize::Px(12.0),
                ..default()
            },
            TextColor(Color::srgb(0.88, 0.93, 1.0)),
        ));
    });
    entity.observe(
        move |_: On<Activate>, mut config: ResMut<StationingConfig>| {
            toggle_station(&mut config, toggle);
        },
    );
}

fn tree_toggle_button(base: &mut ChildSpawnerCommands, label: &str, toggle: TreeToggle) {
    let mut entity = base.spawn((
        Button,
        Hovered::default(),
        Node {
            min_width: px(136),
            height: px(28),
            padding: UiRect::horizontal(px(8)),
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            border: UiRect::all(px(1)),
            border_radius: BorderRadius::all(px(5)),
            ..default()
        },
        BackgroundColor(Color::srgba(0.12, 0.17, 0.25, 0.92)),
        BorderColor::all(Color::srgba(0.45, 0.62, 0.82, 0.75)),
    ));
    entity.with_children(|p| {
        p.spawn((
            TreeToggleLabel(toggle),
            Text::new(label),
            TextFont {
                font_size: FontSize::Px(12.0),
                ..default()
            },
            TextColor(Color::srgb(0.88, 0.93, 1.0)),
        ));
    });
    entity.observe(
        move |_: On<Activate>,
              mut canopy: Option<ResMut<TreeCanopy>>,
              mut trees: Option<ResMut<Trees>>| {
            match toggle {
                TreeToggle::Canopy => {
                    if let Some(canopy) = canopy.as_mut()
                        && !canopy.hard_off
                    {
                        canopy.user_enabled = !canopy.user_enabled;
                    }
                }
                TreeToggle::PixelLod => {
                    if let Some(trees) = trees.as_mut() {
                        trees.footprint_lod = !trees.footprint_lod;
                    }
                }
            }
        },
    );
}

fn debug_view_button(base: &mut ChildSpawnerCommands) {
    let mut entity = base.spawn((
        Button,
        Hovered::default(),
        Node {
            min_width: px(136),
            height: px(28),
            padding: UiRect::horizontal(px(8)),
            justify_content: JustifyContent::Center,
            align_items: AlignItems::Center,
            border: UiRect::all(px(1)),
            border_radius: BorderRadius::all(px(5)),
            ..default()
        },
        BackgroundColor(Color::srgba(0.12, 0.17, 0.25, 0.92)),
        BorderColor::all(Color::srgba(0.45, 0.62, 0.82, 0.75)),
    ));
    entity.with_children(|p| {
        p.spawn((
            DebugViewLabel,
            Text::new("Debug view: OFF [\\]"),
            TextFont {
                font_size: FontSize::Px(12.0),
                ..default()
            },
            TextColor(Color::srgb(0.88, 0.93, 1.0)),
        ));
    });
    entity.observe(
        move |_: On<Activate>, mut view: Option<ResMut<DebugView>>| {
            if let Some(view) = view.as_mut() {
                view.mode = view.mode.next();
            }
        },
    );
}

/// Update the two checkbox labels every frame: the canopy count moves as tiles
/// stream. This is two Text writes, not a new instrument loop.
pub fn update_tree_toggles(
    canopy: Option<Res<TreeCanopy>>,
    trees: Option<Res<Trees>>,
    debug: Option<Res<DebugView>>,
    mut labels: Query<(&TreeToggleLabel, &mut Text)>,
    mut debug_labels: Query<(&DebugViewLabel, &mut Text), Without<TreeToggleLabel>>,
) {
    let canopy_on = canopy
        .as_ref()
        .map(|canopy| {
            canopy.active() && !trees.as_ref().map(|trees| trees.disabled).unwrap_or(false)
        })
        .unwrap_or(false);
    let canopy_columns = canopy.as_ref().map(|canopy| canopy.columns).unwrap_or(0);
    let pixel_lod = trees
        .as_ref()
        .map(|trees| trees.footprint_lod)
        .unwrap_or(false);
    for (label, mut text) in &mut labels {
        text.0 = match label.0 {
            TreeToggle::Canopy => format!(
                "{} Canopy proxies {canopy_columns}",
                if canopy_on { "[x]" } else { "[ ]" }
            ),
            TreeToggle::PixelLod => {
                format!("{} Footprint LOD", if pixel_lod { "[x]" } else { "[ ]" })
            }
        };
    }
    let label = debug
        .as_ref()
        .map(|debug| debug.mode.label())
        .unwrap_or(DebugMode::Off.label());
    for (_marker, mut text) in &mut debug_labels {
        text.0 = format!("Debug view: {label} [\\]");
    }
}

fn controls_text(layout: ControlLayout, mode: SpeedMode) -> String {
    let gamepad = match layout {
        ControlLayout::VideoGame => {
            "GAMEPAD [VIDEO]: LStick move  |  RStick look  |  Back/M layout  |  RT boost  |  LT descend  |  A ascend"
        }
        ControlLayout::Drone => {
            "GAMEPAD [DRONE]: LStick yaw/throttle  |  RStick pitch/roll  |  Back/M layout  |  RT boost  |  LT descend  |  A ascend"
        }
    };
    let speed = format!(
        "SPEED MODE [{}] top {}: F / D-pad L/R cycles",
        mode.label(),
        mode.detail()
    );
    format!(
        "FLY: W A S D  |  Q/E down/up  |  hold RMB to look  |  Shift boost  |  wheel speed  |  arrows look\n\
         TIME: [ / ] day  |  - / = hour  |  ; / ' minute  |  , / . month  |  Space play/pause  |  B reverse  |  R reset\n\
         STATIONING: L lines  |  T 100-ft ticks  |  C coordinates  |  G cycles imagery / fronts / osm\n\
         WEATHER: V cycles clear / fair / overcast / rain / storm\n\
         {gamepad}\n\
         {speed}\n\
         FAST: accessories suspend above 520 u/s, speed lines show  |  AUDIO: click/key enables sound on web"
    )
}

pub fn update_controls_text(
    layout: Res<ControlLayout>,
    mode: Res<SpeedMode>,
    mut last: Local<Option<(ControlLayout, SpeedMode)>>,
    mut text: Query<&mut Text, With<ControlsText>>,
) {
    let state = (*layout, *mode);
    if *last == Some(state) {
        return;
    }
    *last = Some(state);
    for mut line in &mut text {
        line.0 = controls_text(*layout, *mode);
    }
}

pub fn spawn_coverage_panel(mut commands: Commands, coverage: Option<Res<CloudCoverage>>) {
    let Some(coverage) = coverage else {
        return;
    };
    // Capture-only controls: start visible and enlarge the map for the
    // alignment proof. They do not create a new system.
    let start_visible = std::env::var_os("COVERAGE_PANEL_ON").is_some();
    let panel_px = std::env::var("COVERAGE_PANEL_SIZE")
        .ok()
        .and_then(|value| value.parse::<f32>().ok())
        .unwrap_or(160.0)
        .clamp(120.0, 300.0);
    commands
        .spawn((
            CoveragePanel,
            Node {
                position_type: PositionType::Absolute,
                right: px(330),
                bottom: px(14),
                width: px(panel_px + 14.0),
                padding: UiRect::all(px(6)),
                flex_direction: FlexDirection::Column,
                row_gap: px(4),
                border: UiRect::all(px(1)),
                border_radius: BorderRadius::all(px(6)),
                ..default()
            },
            BackgroundColor(Color::srgba(0.015, 0.025, 0.05, 0.86)),
            BorderColor::all(Color::srgba(0.40, 0.58, 0.82, 0.55)),
            if start_visible {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            },
        ))
        .with_children(|p| {
            p.spawn(Node {
                width: px(panel_px),
                height: px(panel_px),
                position_type: PositionType::Relative,
                ..default()
            })
            .with_children(|image| {
                image.spawn((
                    ImageNode::new(coverage.image.clone()),
                    Node {
                        width: px(panel_px),
                        height: px(panel_px),
                        ..default()
                    },
                ));
                image.spawn((
                    CoverageMarker,
                    Node {
                        position_type: PositionType::Absolute,
                        left: px(0),
                        top: px(0),
                        width: px(6),
                        height: px(6),
                        ..default()
                    },
                    BackgroundColor(Color::srgb(0.0, 1.0, 1.0)),
                ));
            });
            p.spawn((
                CoverageText,
                Text::new("CLOUD SHADOW"),
                TextFont {
                    font_size: FontSize::Px(11.0),
                    ..default()
                },
                TextColor(Color::srgb(0.72, 0.82, 0.95)),
            ));
        });
}

pub fn toggle_coverage_panel(
    keys: Res<ButtonInput<KeyCode>>,
    mut panel: Query<&mut Visibility, With<CoveragePanel>>,
) {
    if !keys.just_pressed(KeyCode::F4) {
        return;
    }
    for mut visibility in &mut panel {
        *visibility = if *visibility == Visibility::Inherited {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        };
    }
}

pub fn update_coverage_panel(
    camera: Single<&Transform, With<FlyCamera>>,
    coverage: Option<Res<CloudCoverage>>,
    panel: Query<&Visibility, With<CoveragePanel>>,
    mut marker: Query<&mut Node, With<CoverageMarker>>,
    mut text: Query<&mut Text, With<CoverageText>>,
) {
    if panel
        .iter()
        .all(|visibility| *visibility != Visibility::Inherited)
    {
        return;
    }
    let Some(coverage) = coverage else {
        return;
    };
    // The coverage texture and shader use world XZ (the +60k stream offset),
    // so the marker must too; the text keeps the pack-relative CAM for reading.
    let cam_world = Vec2::new(camera.translation.x, camera.translation.z);
    let cam_pack = Vec2::new(cam_world.x - 60_000.0, cam_world.y);
    let uv = ((cam_world - COVERAGE_CENTER) / COVERAGE_WORLD_M + Vec2::splat(0.5))
        .clamp(Vec2::ZERO, Vec2::ONE);
    for mut node in &mut marker {
        node.left = Val::Percent(uv.x * 100.0);
        node.top = Val::Percent(uv.y * 100.0);
    }
    for mut line in &mut text {
        line.0 = format!(
            "CLOUD SHADOW {} {}x{} {} Hz
{:.1} ms  CAM {:.0},{:.0}",
            if coverage.enabled {
                "on"
            } else {
                "off (opt-in)"
            },
            coverage.size,
            coverage.size,
            coverage.hz,
            coverage.last_ms,
            cam_pack.x,
            cam_pack.y
        );
    }
}

pub fn spawn_ui(mut commands: Commands) {
    // Evidence captures can skip the instrument overlays with PILOT_CLEAN=1.
    if std::env::var_os("PILOT_CLEAN").is_some() {
        return;
    }
    // top-left status panel
    commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                top: px(14),
                left: px(14),
                padding: UiRect::all(px(12)),
                flex_direction: FlexDirection::Column,
                row_gap: px(4),
                border: UiRect::all(px(1)),
                border_radius: BorderRadius::all(px(8)),
                ..default()
            },
            BackgroundColor(Color::srgba(0.015, 0.025, 0.05, 0.82)),
            BorderColor::all(Color::srgba(0.40, 0.58, 0.82, 0.55)),
        ))
        .with_children(|p| {
            p.spawn((
                StatusText,
                Text::new("SEATTLE"),
                TextFont {
                    font_size: FontSize::Px(17.0),
                    ..default()
                },
                TextColor(Color::srgb(0.95, 0.97, 1.0)),
            ));
        });

    // top-right calendar / clock panel
    commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                top: px(14),
                right: px(14),
                width: px(300),
                padding: UiRect::all(px(10)),
                flex_direction: FlexDirection::Column,
                row_gap: px(6),
                border: UiRect::all(px(1)),
                border_radius: BorderRadius::all(px(8)),
                ..default()
            },
            BackgroundColor(Color::srgba(0.015, 0.025, 0.05, 0.82)),
            BorderColor::all(Color::srgba(0.40, 0.58, 0.82, 0.55)),
        ))
        .with_children(|p| {
            p.spawn((
                Text::new("CALENDAR / CLOCK"),
                TextFont {
                    font_size: FontSize::Px(13.0),
                    ..default()
                },
                TextColor(Color::srgb(0.62, 0.76, 0.95)),
            ));
            p.spawn(Node {
                flex_direction: FlexDirection::Row,
                flex_wrap: FlexWrap::Wrap,
                column_gap: px(6),
                row_gap: px(6),
                ..default()
            })
            .with_children(|row| {
                button(row, "- 1 day", ClockAction::Day(-1));
                button(row, "+ 1 day", ClockAction::Day(1));
                button(row, "- 1 hr", ClockAction::Hour(-1));
                button(row, "+ 1 hr", ClockAction::Hour(1));
                button(row, "- 5 min", ClockAction::Minute(-5));
                button(row, "+ 5 min", ClockAction::Minute(5));
                button(row, "- 1 mo", ClockAction::Month(-1));
                button(row, "+ 1 mo", ClockAction::Month(1));
                button(row, "play / pause", ClockAction::TogglePlay);
                button(row, "reverse", ClockAction::Reverse);
                button(row, "reset", ClockAction::Reset);
            });
        });

    // stationing / civil-coordinate panel
    commands
        .spawn((
            Node {
                position_type: PositionType::Absolute,
                top: px(230),
                right: px(14),
                width: px(300),
                padding: UiRect::all(px(10)),
                flex_direction: FlexDirection::Column,
                row_gap: px(6),
                border: UiRect::all(px(1)),
                border_radius: BorderRadius::all(px(8)),
                ..default()
            },
            BackgroundColor(Color::srgba(0.015, 0.025, 0.05, 0.85)),
            BorderColor::all(Color::srgba(0.40, 0.58, 0.82, 0.55)),
        ))
        .with_children(|p| {
            p.spawn((
                Text::new("STATIONING / CIVIL COORDINATES"),
                TextFont {
                    font_size: FontSize::Px(12.0),
                    ..default()
                },
                TextColor(Color::srgb(0.62, 0.76, 0.95)),
            ));
            p.spawn(Node {
                flex_direction: FlexDirection::Row,
                flex_wrap: FlexWrap::Wrap,
                column_gap: px(6),
                row_gap: px(6),
                ..default()
            })
            .with_children(|row| {
                station_button(row, "lines [L]", StationToggle::Lines);
                station_button(row, "ticks [T]", StationToggle::Ticks);
                station_button(row, "coords [C]", StationToggle::Coords);
                station_button(row, "set [G]", StationToggle::Set);
            });
            p.spawn(Node {
                flex_direction: FlexDirection::Row,
                flex_wrap: FlexWrap::Wrap,
                column_gap: px(6),
                row_gap: px(6),
                ..default()
            })
            .with_children(|row| {
                tree_toggle_button(row, "Canopy proxies", TreeToggle::Canopy);
                tree_toggle_button(row, "Footprint LOD", TreeToggle::PixelLod);
            });
            p.spawn(Node {
                flex_direction: FlexDirection::Row,
                flex_wrap: FlexWrap::Wrap,
                column_gap: px(6),
                row_gap: px(6),
                ..default()
            })
            .with_children(|row| {
                debug_view_button(row);
            });
            p.spawn((
                StationText,
                Text::new("Station array loading…"),
                TextFont {
                    font_size: FontSize::Px(11.0),
                    ..default()
                },
                TextColor(Color::srgba(0.82, 0.88, 0.97, 0.95)),
            ));
        });

    // bottom-left help
    commands.spawn((
        ControlsText,
        Text::new(controls_text(
            ControlLayout::VideoGame,
            SpeedMode::default(),
        )),
        TextFont {
            font_size: FontSize::Px(13.0),
            ..default()
        },
        TextColor(Color::srgba(0.80, 0.86, 0.95, 0.92)),
        Node {
            position_type: PositionType::Absolute,
            bottom: px(12),
            left: px(14),
            width: px(500),
            padding: UiRect::all(px(8)),
            border_radius: BorderRadius::all(px(6)),
            ..default()
        },
        BackgroundColor(Color::srgba(0.015, 0.025, 0.05, 0.70)),
    ));
}

pub fn handle_calendar_keys(keys: Res<ButtonInput<KeyCode>>, mut clock: ResMut<SimClock>) {
    if keys.just_pressed(KeyCode::BracketLeft) {
        clock.apply(ClockAction::Day(-1));
    }
    if keys.just_pressed(KeyCode::BracketRight) {
        clock.apply(ClockAction::Day(1));
    }
    if keys.just_pressed(KeyCode::Minus) {
        clock.apply(ClockAction::Hour(-1));
    }
    if keys.just_pressed(KeyCode::Equal) {
        clock.apply(ClockAction::Hour(1));
    }
    if keys.just_pressed(KeyCode::Semicolon) {
        clock.apply(ClockAction::Minute(-5));
    }
    if keys.just_pressed(KeyCode::Quote) {
        clock.apply(ClockAction::Minute(5));
    }
    if keys.just_pressed(KeyCode::Comma) {
        clock.apply(ClockAction::Month(-1));
    }
    if keys.just_pressed(KeyCode::Period) {
        clock.apply(ClockAction::Month(1));
    }
    if keys.just_pressed(KeyCode::Space) {
        clock.apply(ClockAction::TogglePlay);
    }
    if keys.just_pressed(KeyCode::KeyB) {
        clock.apply(ClockAction::Reverse);
    }
    if keys.just_pressed(KeyCode::KeyR) {
        clock.apply(ClockAction::Reset);
    }
}

pub fn update_status(
    clock: Res<SimClock>,
    env: Res<Environment>,
    weather: Res<Weather>,
    blocks: Res<BlockLights>,
    mode: Res<SpeedMode>,
    camera: Single<(&Transform, &FlyCamera), With<FlyCamera>>,
    mut status: Query<&mut Text, With<StatusText>>,
) {
    let Some(mut text) = status.iter_mut().next() else {
        return;
    };
    let phase = if env.moon_illumination > 0.92 {
        "full".to_string()
    } else if env.moon_illumination > 0.55 {
        "gibbous".to_string()
    } else if env.moon_illumination > 0.15 {
        "quarter".to_string()
    } else {
        "crescent".to_string()
    };
    let (transform, fly) = *camera;
    let pos = transform.translation;
    let cull = fog_cull_distance(env.fog_visibility);
    text.0 = format!(
        "SEATTLE  -  {}\n\
         {}   {}\n\
         Sun   alt {:+.1} deg   az {:05.1}\n\
         Moon  alt {:+.1} deg   az {:05.1}   {} {:.0}%\n\
         Twilight {:0.2}  ({:.0} min)   lit {}/{}\n\
         Penumbra #{}   {} flicker / {} fade\n\
         FULL FLOOR GEOMETRY  1.53M tris   cull {:.1} km\n\
         Fog vis {:.1} km   Camera  x {:.0}  y {:.0}  z {:.0}   (floor {:.1})\n\
         Weather {:<12} cloud {:>3.0}%  precip {:>3.0}%  wind {:>3.0} km/h  {:>5.1} C\n\
         {} x{:.0}   speed {:.0} u/s   mode {}",
        if env.night { "NIGHT" } else { "DAY" },
        clock.date_label(),
        clock.time_label(),
        env.sun.altitude_deg,
        env.sun.azimuth_deg,
        env.moon.altitude_deg,
        env.moon.azimuth_deg,
        phase,
        env.moon_illumination * 100.0,
        blocks.progress,
        blocks.twilight_span_min,
        blocks.lit_count,
        blocks.block_count,
        blocks.penumbra_id,
        blocks.flicker_count,
        blocks.fade_count,
        cull / 1000.0,
        env.fog_visibility / 1000.0,
        pos.x,
        pos.y,
        pos.z,
        MIN_CAMERA_HEIGHT,
        weather.target.label(),
        weather.cloud_cover * 100.0,
        weather.precipitation * 100.0,
        weather.wind_kmh,
        weather.temperature_c,
        if clock.playing {
            if clock.speed < 0.0 {
                "PLAY REV"
            } else {
                "PLAY FWD"
            }
        } else if clock.speed < 0.0 {
            "|| REV"
        } else {
            "|| FWD"
        },
        clock.speed.abs(),
        fly.speed,
        mode.label(),
    );
}

pub fn update_station_text(
    config: Res<StationingConfig>,
    stationing: Res<Stationing>,
    state: Res<StationingState>,
    mut text: Query<&mut Text, With<StationText>>,
) {
    let Some(mut text) = text.iter_mut().next() else {
        return;
    };
    let selected = stationing.set(config.set);
    let coords = state.coords(config.set);
    let lines_state = if config.show_lines { "ON" } else { "OFF" };
    let ticks_state = if config.show_ticks { "ON" } else { "OFF" };
    let coords_state = if config.show_coords { "ON" } else { "OFF" };
    let mut out = format!(
        "set {} [G]   lines {lines_state}   ticks {ticks_state}\n\
         coords {coords_state}   {} lines / {:.1} mi   array {}\n\
         OFF: negative left / positive right (up-station)\n",
        config.set.label(),
        selected.lines.len(),
        selected.total_length_ft / 5280.0,
        coords.len()
    );
    if config.show_coords && !coords.is_empty() {
        let mut nearest: Vec<&CivilCoordinate> = coords.iter().collect();
        nearest.sort_by(|a, b| a.plan_distance_ft.total_cmp(&b.plan_distance_ft));
        for c in nearest.iter().take(3) {
            out.push_str(&format!(
                "{}  STA {:.1}  OFF {:+.1}  EL {:+.1}\n",
                c.line_id, c.station_ft, c.offset_ft, c.elevation_ft
            ));
        }
        if let Some(c) = nearest.first() {
            out.push_str(&format!(
                "nearest tangent STA {:.1} @ EL {:.1} ft   dSTA {:+.1}\n",
                c.tangent_station_ft, c.tangent_elevation_ft, c.station_from_tangent_ft
            ));
        }
    } else if !config.show_coords {
        out.push_str("camera civil-coordinate array hidden\n");
    }
    text.0 = out;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::astro::Date;
    use bevy::app::Update;

    fn key_app() -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.insert_resource(ButtonInput::<KeyCode>::default());
        app.insert_resource(SimClock::default());
        app.add_systems(Update, handle_calendar_keys);
        app
    }

    #[test]
    fn bracket_right_advances_the_calendar() {
        let mut app = key_app();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::BracketRight);
        app.update();
        let clock = app.world().resource::<SimClock>();
        assert_eq!(clock.date, Date::new(2026, 6, 22));
    }

    #[test]
    fn equal_advances_the_clock() {
        let mut app = key_app();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::Equal);
        app.update();
        let clock = app.world().resource::<SimClock>();
        assert_eq!(clock.datetime().hour(), 13);
    }

    #[test]
    fn button_activate_changes_the_clock() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins);
        app.insert_resource(SimClock::default());
        app.add_systems(Startup, spawn_ui);
        app.update();
        let entity = {
            let mut q = app
                .world_mut()
                .query_filtered::<Entity, With<ClockButton>>();
            q.iter(app.world())
                .find(|e| {
                    app.world()
                        .get::<ClockButton>(*e)
                        .is_some_and(|b| b.0 == ClockAction::Day(1))
                })
                .expect("day + button")
        };
        app.world_mut().trigger(Activate { entity });
        let clock = app.world().resource::<SimClock>();
        assert_eq!(clock.date, Date::new(2026, 6, 22));
    }

    #[test]
    fn space_toggles_playback() {
        let mut app = key_app();
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::Space);
        app.update();
        assert!(app.world().resource::<SimClock>().playing);
    }
}
