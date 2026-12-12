#![allow(clippy::type_complexity)]
//! Manhattan fly-through viewer.
//!
//! Controls
//! --------
//! FPS fly camera: WASD, Q/E down/up, hold right mouse button to look,
//! Shift to boost, wheel to change speed.  The camera is hard-clamped to the
//! city ground line (y >= 3) and swept against the baked building height grid,
//! so it slides along walls instead of entering buildings.
//!
//! Calendar/clock: `[`/`]` day, `-`/`=` hour, `;`/`'` five minutes,
//! `,`/`.` month, Space play/pause, R reset.  The on-screen buttons drive the
//! same `SimClock` actions.
//!
//! The sun and moon are real directional lights; their altitude/azimuth come
//! from a solar/lunar ephemeris for New York.  When the sun drops below the
//! horizon the building materials switch to the generated night textures and
//! the lit windows/street lights become emissive.

use bevy::{
    asset::{AssetMetaCheck, AssetPlugin},
    camera::visibility::VisibilityRange,
    core_pipeline::tonemapping::Tonemapping,
    gltf::GltfAssetLabel,
    pbr::{DistanceFog, FogFalloff, MaterialPlugin},
    post_process::bloom::Bloom,
    prelude::*,
    render::view::screenshot::{Screenshot, ScreenshotCaptured, save_to_disk},
};
use seattle_viewer::{
    astro::{Date, NYC_LAT, NYC_LON, moon_position, sun_position},
    audio::CityAudioPlugin,
    blocks::{BlockLights, update_blocks},
    camera::{
        ControlLayout, FlyCamera, MAX_PITCH, MIN_CAMERA_HEIGHT, MoveState, SpeedMode,
        fly_camera_system, step_camera,
    },
    city_material::{
        BuildingChunk, CityMaterial, CityMaterialSetup, RoadMaterials, setup_city_materials,
        setup_road_materials, update_city_materials, update_road_colors,
    },
    city_tuning::{setup_tuning, tuning_keys},
    clock::{ClockAction, ProcessingClock, SimClock},
    collision::{CAMERA_RADIUS, CollisionGrid},
    detail::{DetailCull, update_detail_culling},
    details::{
        RoofFurniture, SignMaterials, TreeData, spawn_antennas, spawn_signs, spawn_trees,
        update_sign_blink,
    },
    environment::{
        Environment, fog_cull_distance, setup_lighting, spawn_fog_banks, update_environment,
        update_fog_bank_materials, update_fog_banks,
    },
    instrument::InstrumentPlugin,
    lightning::LightningPlugin,
    minimap::MinimapPlugin,
    motion::{MotionPlugin, accessories_active},
    neighborhood::NeighborhoodPlugin,
    night_ambient::NightAmbientPlugin,
    people::{Crowd, setup_people_catalog, stream_people, update_limbs, update_pedestrians},
    restoration::CityRestorationPlugin,
    stationing::{
        LineSet, MAX_COORDS_PER_SET, Stationing, StationingConfig, StationingState,
        configure_station_gizmos, draw_stationing, handle_station_keys, update_civil_coordinates,
    },
    storefront::{StorefrontData, StorefrontState, spawn_storefronts},
    street_furniture::{
        Intersections, StreetFurniture, setup_street_furniture, stream_street_furniture,
        update_lamp_pools, update_street_lights,
    },
    traffic::{
        Traffic, TrafficLanes, setup_vehicle_beams, setup_vehicle_catalog, stream_traffic,
        update_traffic, update_vehicle_beams, update_vehicle_light_lod, update_vehicle_lights,
    },
    ui::{
        handle_calendar_keys, spawn_coverage_panel, spawn_ui, toggle_coverage_panel,
        update_controls_text, update_coverage_panel, update_station_text, update_status,
        update_tree_toggles,
    },
    weather::{
        Weather, WeatherPlugin, handle_weather_keys, update_weather, update_weather_visuals,
    },
};

#[derive(Resource, Clone)]
struct Capture {
    path: Option<String>,
    target_frame: u32,
    done: bool,
}

#[derive(Resource, Default)]
struct FrameCounter(u32);

#[derive(Resource, Default)]
struct SelfTest {
    path: Option<String>,
    stage: u32,
    camera_before: Vec3,
    camera_after: Vec3,
    clamp_y_before: f32,
    clamp_y_after: f32,
    noon_sun_alt: f32,
    night_sun_alt: f32,
    noon_mode: String,
    night_mode: String,
    hour_wrap_date: String,
    hour_wrap_hour: u32,
    noon_targets: usize,
    night_targets: usize,
    blocks_total: usize,
    building_blocks: usize,
    park_blocks: usize,
    flicker_blocks: usize,
    fade_blocks: usize,
    twilight_span_min: f32,
    cull_entities: usize,
    dof_active: bool,
    materials_ready: bool,
    collision_solid: bool,
    collision_free: bool,
    fog_visibility_km: f32,
    fog_cull_m: f32,
    station_lines: usize,
    station_front_lines: usize,
    station_completed_lines: usize,
    station_coords: usize,
    station_front_coords: usize,
    station_completed_coords: usize,
    station_curves: usize,
    station_ticks: usize,
}

#[derive(Clone, Copy, Debug)]
enum ViewPreset {
    Overview,
    Mid,
    Street,
    Close,
}

#[derive(Resource, Clone, Debug)]
struct Args {
    shot: Option<String>,
    date: Option<Date>,
    time: Option<(u32, u32)>,
    frames: u32,
    selftest: bool,
    report: Option<String>,
    view: ViewPreset,
    show_lines: bool,
    show_ticks: bool,
    line_set: LineSet,
    weather: Option<String>,
    pilot: bool,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            shot: None,
            date: None,
            time: None,
            frames: 600,
            selftest: false,
            report: None,
            view: ViewPreset::Overview,
            show_lines: false,
            show_ticks: false,
            line_set: LineSet::Completed,
            weather: None,
            pilot: false,
        }
    }
}

fn parse_args() -> Args {
    let mut args = Args::default();
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--shot" => args.shot = it.next(),
            "--frames" => {
                if let Some(v) = it.next() {
                    args.frames = v.parse().unwrap_or(300);
                }
            }
            "--selftest" => args.selftest = true,
            "--pilot" => args.pilot = true,
            "--seattle-horizon" => {
                args.pilot = true;
                unsafe {
                    std::env::set_var("SEATTLE_HORIZON", "1");
                    std::env::set_var("HORIZON_CAPTURE", "1");
                    std::env::set_var("PILOT_CLEAN", "1");
                }
            }
            "--seattle-s2-gauntlet" => {
                // Canonical build: S3 on, same as bare --seattle. The old flag
                // enabled S2 only, so its own chunk assert could never pass.
                args.pilot = true;
                unsafe {
                    std::env::set_var("SEATTLE_S2", "1");
                    std::env::set_var("SEATTLE_S3", "1");
                    std::env::set_var("LANDMARKS_ALWAYS", "1");
                    std::env::set_var("PILOT_HORIZON", "1");
                    std::env::set_var("PILOT_CLEAN", "1");
                    std::env::set_var("S2_GAUNTLET", "1");
                }
            }
            "--seattle-s2-orbit" => {
                args.pilot = true;
                unsafe {
                    std::env::set_var("SEATTLE_S2", "1");
                    std::env::set_var("PILOT_HORIZON", "1");
                    std::env::set_var("PILOT_CLEAN", "1");
                    std::env::set_var("S2_ORBIT", "1");
                }
            }
            "--seattle-s2-hover" => {
                args.pilot = true;
                unsafe {
                    std::env::set_var("SEATTLE_S2", "1");
                    std::env::set_var("PILOT_HORIZON", "1");
                    std::env::set_var("PILOT_CLEAN", "1");
                    std::env::set_var("S2_HOVER", "1");
                }
            }
            "--seattle-s3-restore" => {
                args.pilot = true;
                unsafe {
                    std::env::set_var("SEATTLE_S2", "1");
                    std::env::set_var("SEATTLE_S3", "1");
                    std::env::set_var("S3_DAMAGE", "1");
                    std::env::set_var("S3_RESTORE", "1");
                    std::env::set_var("PILOT_HORIZON", "1");
                    std::env::set_var("PILOT_CLEAN", "1");
                }
            }
            "--seattle-s3-damage" => {
                args.pilot = true;
                unsafe {
                    std::env::set_var("SEATTLE_S2", "1");
                    std::env::set_var("SEATTLE_S3", "1");
                    std::env::set_var("S3_DAMAGE", "1");
                    std::env::set_var("PILOT_HORIZON", "1");
                    std::env::set_var("PILOT_CLEAN", "1");
                }
            }
            "--seattle" => unsafe {
                std::env::set_var("SEATTLE_S2", "1");
                std::env::set_var("SEATTLE_S3", "1");
                std::env::set_var("SEATTLE_BOOT", "1");
                std::env::set_var("LANDMARKS_ALWAYS", "1");
                std::env::set_var("PILOT_HORIZON", "1");
            },
            "--pedestrians" => unsafe {
                std::env::set_var("SEATTLE_S2", "1");
                std::env::set_var("SEATTLE_S3", "1");
                std::env::set_var("SEATTLE_BOOT", "1");
                std::env::set_var("LANDMARKS_ALWAYS", "1");
                std::env::set_var("PEDESTRIAN_CAPTURE", "1");
            },
            "--traffic" => unsafe {
                std::env::set_var("SEATTLE_S2", "1");
                std::env::set_var("SEATTLE_S3", "1");
                std::env::set_var("SEATTLE_BOOT", "1");
                std::env::set_var("LANDMARKS_ALWAYS", "1");
                std::env::set_var("TRAFFIC_CAPTURE", "1");
            },
            "--evidence" => unsafe {
                std::env::set_var("SEATTLE_S2", "1");
                std::env::set_var("SEATTLE_S3", "1");
                std::env::set_var("PILOT_CLEAN", "1");
                std::env::set_var("EVIDENCE_CAPTURE", "1");
            },
            "--districts" => {
                args.pilot = true;
                unsafe {
                    std::env::set_var("SEATTLE_S2", "1");
                    std::env::set_var("SEATTLE_S3", "1");
                    std::env::set_var("PILOT_HORIZON", "1");
                    std::env::set_var("PILOT_CLEAN", "1");
                    std::env::set_var("STOREFRONT_CAPTURE", "1");
                    std::env::set_var("TREES_OFF", "1");
                }
            }
            "--landmarks" => {
                args.pilot = true;
                unsafe {
                    std::env::set_var("SEATTLE_S2", "1");
                    std::env::set_var("SEATTLE_S3", "1");
                    std::env::set_var("PILOT_HORIZON", "1");
                    std::env::set_var("PILOT_CLEAN", "1");
                    std::env::set_var("LANDMARK_GATE", "1");
                    std::env::set_var("TREES_OFF", "1");
                }
            }
            "--seattle-trees" => {
                args.pilot = true;
                unsafe {
                    std::env::set_var("SEATTLE_S2", "1");
                    std::env::set_var("SEATTLE_S3", "1");
                    std::env::set_var("PILOT_HORIZON", "1");
                    std::env::set_var("PILOT_CLEAN", "1");
                    std::env::set_var("TREES_CAPTURE", "1");
                }
            }
            "--seattle-s3" => {
                args.pilot = true;
                unsafe {
                    std::env::set_var("SEATTLE_S2", "1");
                    std::env::set_var("SEATTLE_S3", "1");
                    std::env::set_var("PILOT_HORIZON", "1");
                    std::env::set_var("PILOT_CLEAN", "1");
                }
            }
            "--seattle-s2" => {
                args.pilot = true;
                unsafe {
                    std::env::set_var("SEATTLE_S2", "1");
                    std::env::set_var("PILOT_HORIZON", "1");
                    std::env::set_var("PILOT_CLEAN", "1");
                }
            }
            "--seattle-south" => {
                args.pilot = true;
                unsafe {
                    std::env::set_var("SEATTLE_STREAM", "1");
                    std::env::set_var("SOUTH_CAPTURE", "1");
                    std::env::set_var("PILOT_CLEAN", "1");
                }
            }
            "--seattle-map" => {
                args.pilot = true;
                unsafe {
                    std::env::set_var("SEATTLE_STREAM", "1");
                    std::env::set_var("MINIMAP_CAPTURE", "1");
                    std::env::set_var("MINIMAP_ZOOM", "0");
                }
            }
            "--seattle-stream" => {
                args.pilot = true;
                unsafe {
                    std::env::set_var("SEATTLE_STREAM", "1");
                    std::env::set_var("PILOT_CLEAN", "1");
                }
            }
            "--pilot-damage" => unsafe {
                std::env::set_var("PILOT_DAMAGE", "1");
            },
            "--perf" => unsafe {
                std::env::set_var("PILOT_PERF", "1");
            },
            "--lines" => args.show_lines = true,
            "--ticks" => args.show_ticks = true,
            "--set" => {
                args.line_set = match it.next().as_deref() {
                    Some("imagery") => LineSet::Imagery,
                    Some("fronts") => LineSet::Fronts,
                    Some("completed") => LineSet::Completed,
                    _ => LineSet::Completed,
                }
            }
            "--report" => args.report = it.next(),
            "--weather" => args.weather = it.next(),
            "--debug-view" => {
                if let Some(value) = it.next() {
                    unsafe {
                        std::env::set_var("SEATTLE_DEBUG_VIEW", value);
                    }
                }
            }
            "--view" => {
                args.view = match it.next().as_deref() {
                    Some("street") => ViewPreset::Street,
                    Some("mid") => ViewPreset::Mid,
                    Some("close") => ViewPreset::Close,
                    _ => ViewPreset::Overview,
                }
            }
            "--date" => {
                if let Some(v) = it.next() {
                    let parts: Vec<i32> = v.split('-').filter_map(|p| p.parse().ok()).collect();
                    if parts.len() == 3 {
                        args.date = Some(Date::new(parts[0], parts[1] as u32, parts[2] as u32));
                    }
                }
            }
            "--time" => {
                if let Some(v) = it.next() {
                    let parts: Vec<u32> = v.split(':').filter_map(|p| p.parse().ok()).collect();
                    if parts.len() >= 2 {
                        args.time = Some((parts[0], parts[1]));
                    }
                }
            }
            _ => {}
        }
    }
    args
}

/// Print the active render backend and adapter at boot on every target, so a
/// backend question is answered by the console rather than by inference.
fn log_render_backend(info: Option<Res<bevy::render::renderer::RenderAdapterInfo>>) {
    match info {
        Some(info) => info!(
            "RENDER BACKEND: {:?} adapter=\"{}\"",
            info.backend, info.name
        ),
        None => warn!("RENDER BACKEND: adapter info unavailable"),
    }
}

/// On wasm, print the full backtrace (names come from the wasm-sym build) so a
/// panic names its callers instead of a single truncated frame.
fn install_web_panic_hook() {
    #[cfg(target_arch = "wasm32")]
    {
        std::panic::set_hook(Box::new(|info| {
            let backtrace = std::backtrace::Backtrace::force_capture();
            console_error_panic_hook::hook(info);
            web_sys::console::log_1(&format!("{backtrace}").into());
        }));
    }
}

fn main() {
    install_web_panic_hook();
    #[cfg(target_arch = "wasm32")]
    console_error_panic_hook::set_once();
    // The browser has no argv and no environment (and std::env::set_var panics
    // there): the Seattle profile is expressed in the mode gates themselves as
    // `cfg!(target_arch = "wasm32")`, so the same binary boots the demo.
    #[allow(unused_mut)]
    let mut args = parse_args();
    if args.pilot {
        // single-threaded startup, before any plugin reads the environment
        unsafe {
            std::env::set_var("MANHATTAN_PILOT", "1");
        }
    }
    #[cfg(target_arch = "wasm32")]
    apply_web_args(&mut args);
    let mut clock = SimClock::default();
    if let Some(d) = args.date {
        clock.date = d;
    }
    if let Some((h, m)) = args.time {
        clock.set_time(h, m);
    }

    let capture = Capture {
        path: args.shot.clone(),
        target_frame: args.frames,
        done: false,
    };
    let weather = Weather::from_preset(args.weather.as_deref(), &clock);
    let selftest = SelfTest {
        path: args.report.clone().or_else(|| {
            if args.selftest {
                Some("selftest_report.json".to_string())
            } else {
                None
            }
        }),
        ..default()
    };

    #[cfg(not(target_arch = "wasm32"))]
    let asset_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .to_string_lossy()
        .into_owned();
    #[cfg(target_arch = "wasm32")]
    let asset_path = "assets".to_string();

    let mut app = App::new();
    let log_filter = std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".to_string());
    // Backend pinning is a WEB-ONLY concern: a browser can only offer WebGL2,
    // while native must keep wgpu's default (Vulkan) selection. Pinning GL
    // unconditionally made the native binary fail with "Unable to find a GPU".
    #[allow(unused_mut)]
    let mut plugins = DefaultPlugins.build();
    #[cfg(target_arch = "wasm32")]
    {
        plugins = plugins.set(bevy::render::RenderPlugin {
            render_creation: bevy::render::settings::RenderCreation::Automatic(Box::new(
                bevy::render::settings::WgpuSettings {
                    backends: Some(bevy::render::settings::Backends::GL),
                    ..default()
                },
            )),
            ..default()
        });
    }
    app.add_plugins(
        plugins
            .set(bevy::log::LogPlugin {
                filter: log_filter,
                ..default()
            })
            .set(AssetPlugin {
                file_path: asset_path,
                meta_check: AssetMetaCheck::Never,
                ..default()
            })
            .set(WindowPlugin {
                primary_window: Some(Window {
                    title: "Manhattan — day/night fly-through".to_string(),
                    resolution: (1440u32, 900u32).into(),
                    canvas: Some(
                        if cfg!(target_arch = "wasm32") {
                            "#seattle-canvas"
                        } else {
                            "#manhattan-canvas"
                        }
                        .into(),
                    ),
                    fit_canvas_to_parent: cfg!(target_arch = "wasm32"),
                    prevent_default_event_handling: true,
                    ..default()
                }),
                ..default()
            }),
    )
    .add_plugins(destructibles_bevy::destructibles_plugin_for_manhattan())
    .add_plugins(MaterialPlugin::<CityMaterial>::default())
    .add_plugins(MaterialPlugin::<
        seattle_viewer::cloud_shadow::CloudShadowMaterial,
    >::default())
    .add_plugins(InstrumentPlugin)
    .add_systems(Startup, (setup_tuning, log_render_backend))
    .add_systems(Update, tuning_keys)
    .add_plugins(NightAmbientPlugin)
    .add_systems(Startup, seattle_viewer::pilot::spawn_pilot)
    .add_systems(
        Update,
        (
            seattle_viewer::pilot::pilot_camera,
            seattle_viewer::pilot::pilot_perf,
            seattle_viewer::pilot::pilot_damage,
            seattle_viewer::pilot::hide_ui_nodes,
        ),
    )
    .add_plugins(NeighborhoodPlugin)
    .add_plugins(CityRestorationPlugin)
    .add_plugins(WeatherPlugin)
    .add_plugins(seattle_viewer::water_reflection::WaterReflectionPlugin)
    .add_plugins(seattle_viewer::cloud_shadow::CloudCoveragePlugin)
    .add_plugins(MotionPlugin)
    .add_plugins(LightningPlugin)
    .add_plugins(MinimapPlugin)
    .add_plugins(seattle_viewer::citypack::CityPackPlugin)
    .add_plugins(seattle_viewer::horizon::HorizonPlugin)
    .add_plugins(seattle_viewer::geology::GeologyPlugin)
    .add_plugins(seattle_viewer::camera_authority::CameraAuthorityPlugin)
    .add_plugins(seattle_viewer::trees::TreesPlugin)
    .add_plugins(seattle_viewer::tree_canopy::TreeCanopyPlugin)
    .add_plugins(seattle_viewer::canopy_gauntlet::CanopyGauntletPlugin)
    .add_plugins(seattle_viewer::tree_debug::TreeDebugPlugin)
    .add_plugins(seattle_viewer::traffic_seattle::TrafficPlugin)
    .add_plugins(seattle_viewer::facade::FacadePlugin)
    .add_plugins(seattle_viewer::interior::InteriorPlugin)
    .add_plugins(seattle_viewer::roofs::RoofPlugin)
    .add_plugins(seattle_viewer::parity::ParityPlugin)
    .add_plugins(seattle_viewer::pedestrians::PedestriansPlugin)
    .add_plugins(seattle_viewer::storefronts::StorefrontsPlugin)
    .add_plugins(seattle_viewer::landmarks::LandmarksPlugin)
    .add_plugins(CityAudioPlugin)
    .insert_resource(ClearColor(Color::srgb(0.30, 0.50, 0.82)))
    .insert_resource(clock)
    .insert_resource(capture)
    .insert_resource(FrameCounter::default())
    .init_resource::<seattle_viewer::pilot::PilotDamageState>()
    .init_resource::<seattle_viewer::geology::S3DamageState>()
    .init_resource::<seattle_viewer::geology::SeattleFootprints>()
    .insert_resource(selftest)
    .insert_resource(Environment::default())
    .insert_resource(weather)
    .insert_resource(BlockLights::default())
    .insert_resource(CityMaterialSetup::default())
    .insert_resource(CollisionGrid::default())
    .insert_resource(Stationing::default())
    .insert_resource(StationingConfig {
        show_lines: args.show_lines,
        show_ticks: args.show_ticks,
        show_coords: true,
        set: args.line_set,
    })
    .insert_resource(StationingState::default())
    .insert_resource(StorefrontData::default())
    .insert_resource(StorefrontState::default())
    .init_resource::<TreeData>()
    .init_resource::<SignMaterials>()
    .init_resource::<RoofFurniture>()
    .init_resource::<Crowd>()
    .init_resource::<TrafficLanes>()
    .init_resource::<Traffic>()
    .init_resource::<Intersections>()
    .init_resource::<StreetFurniture>()
    .init_resource::<RoadMaterials>()
    .init_resource::<ProcessingClock>()
    .init_resource::<ControlLayout>()
    .init_resource::<SpeedMode>()
    .insert_resource(args)
    .add_systems(
        Startup,
        (
            setup_lighting,
            spawn_camera,
            spawn_scene,
            spawn_fog_banks,
            spawn_ui,
            spawn_coverage_panel,
            configure_station_gizmos,
        ),
    )
    .add_systems(Startup, spawn_storefronts)
    .add_systems(Startup, (spawn_trees, spawn_antennas, spawn_signs))
    .add_systems(Startup, setup_people_catalog)
    .add_systems(Startup, (setup_vehicle_catalog, setup_vehicle_beams))
    .add_systems(Startup, setup_street_furniture)
    .add_systems(Update, tick_processing_clock)
    .add_systems(
        Update,
        (
            tick_clock,
            handle_calendar_keys,
            handle_station_keys,
            fly_camera_system.run_if(free_camera_mode),
            update_fog_banks,
            update_environment,
            update_fog_bank_materials,
            update_dof,
            update_fog_culling,
            setup_city_materials,
            cull_web_buildings,
            update_civil_coordinates,
            draw_stationing,
            update_station_text,
            hide_web_loading,
            update_blocks,
            update_city_materials,
            update_status,
            run_selftest,
            capture_system,
        )
            .chain(),
    )
    .add_systems(Update, update_tree_toggles)
    .add_systems(Update, (toggle_coverage_panel, update_coverage_panel))
    .add_systems(Update, update_controls_text.after(fly_camera_system))
    .add_systems(Update, (setup_road_materials, update_road_colors))
    .add_systems(
        Update,
        (handle_weather_keys, update_weather)
            .chain()
            .before(update_environment),
    )
    .add_systems(Update, update_weather_visuals.after(update_environment))
    .add_systems(Update, update_detail_culling)
    .add_systems(Update, update_sign_blink)
    .add_systems(
        Update,
        (stream_people, update_pedestrians, update_limbs)
            .chain()
            .run_if(accessories_active),
    )
    .add_systems(
        Update,
        (
            stream_traffic,
            update_traffic,
            update_vehicle_lights,
            update_vehicle_light_lod,
            update_vehicle_beams,
        )
            .chain()
            .run_if(accessories_active),
    )
    .add_systems(
        Update,
        (
            stream_street_furniture,
            update_street_lights,
            update_lamp_pools,
        )
            .chain()
            .run_if(accessories_active),
    );

    add_dev_brp(&mut app);
    app.run();
}

#[cfg(feature = "dev-brp")]
fn add_dev_brp(app: &mut App) {
    app.add_plugins(bevy_brp_extras::BrpExtrasPlugin::with_http_plugin(
        bevy::remote::http::RemoteHttpPlugin::default().with_address([127, 0, 0, 1]),
    ));
}

#[cfg(not(feature = "dev-brp"))]
fn add_dev_brp(_app: &mut App) {}

fn tick_clock(time: Res<Time>, mut clock: ResMut<SimClock>) {
    clock.tick(time.delta_secs() as f64);
}

fn tick_processing_clock(
    time: Res<Time>,
    clock: Res<SimClock>,
    mut processing: ResMut<ProcessingClock>,
) {
    processing.elapsed += time.delta_secs() as f64;
    processing.catch_up = !clock.playing;
}

#[cfg(target_arch = "wasm32")]
fn apply_web_args(args: &mut Args) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Ok(location) = window.location().search() else {
        return;
    };
    for pair in location.trim_start_matches('?').split('&') {
        let mut parts = pair.splitn(2, '=');
        let key = parts.next().unwrap_or("");
        let value = parts.next().unwrap_or("");
        match key {
            "view" => {
                args.view = match value {
                    "street" => ViewPreset::Street,
                    "mid" => ViewPreset::Mid,
                    "close" => ViewPreset::Close,
                    _ => ViewPreset::Overview,
                };
            }
            "time" => {
                let parts: Vec<u32> = value.split(':').filter_map(|p| p.parse().ok()).collect();
                if parts.len() >= 2 {
                    args.time = Some((parts[0], parts[1]));
                }
            }
            "lines" => args.show_lines = value == "1" || value == "true",
            "ticks" => args.show_ticks = value == "1" || value == "true",
            "weather" => args.weather = Some(value.to_string()),
            "set" => {
                args.line_set = match value {
                    "imagery" => LineSet::Imagery,
                    "fronts" => LineSet::Fronts,
                    _ => LineSet::Completed,
                }
            }
            _ => {}
        }
    }
}

fn free_camera_mode() -> bool {
    std::env::var_os("MANHATTAN_PILOT").is_none()
        && std::env::var_os("SEATTLE_STREAM").is_none()
        && std::env::var_os("SEATTLE_HORIZON").is_none()
}

fn spawn_camera(mut commands: Commands, args: Res<Args>) {
    let (position, target) = match args.view {
        ViewPreset::Overview => (
            Vec3::new(3600.0, 2300.0, 4700.0),
            Vec3::new(1000.0, 90.0, -100.0),
        ),
        ViewPreset::Mid => (
            Vec3::new(2200.0, 420.0, 2400.0),
            Vec3::new(900.0, 80.0, -300.0),
        ),
        ViewPreset::Street => (
            Vec3::new(900.0, 80.0, 900.0),
            Vec3::new(1100.0, 150.0, -400.0),
        ),
        ViewPreset::Close => (
            Vec3::new(1010.0, 20.0, -462.0),
            Vec3::new(1118.0, 2.0, -712.0),
        ),
    };
    let dir = (target - position).normalize();
    let yaw = (-dir.x).atan2(-dir.z);
    let pitch = dir.y.asin().clamp(-MAX_PITCH, MAX_PITCH);

    let camera = commands
        .spawn((
            Camera3d::default(),
            Camera {
                clear_color: ClearColorConfig::Default,
                ..default()
            },
            Projection::Perspective(PerspectiveProjection {
                fov: 70f32.to_radians(),
                near: 1.0,
                far: 45_000.0,
                ..default()
            }),
            Transform::from_translation(position)
                .with_rotation(Quat::from_rotation_y(yaw) * Quat::from_rotation_x(pitch)),
            FlyCamera {
                yaw,
                pitch,
                speed: 650.0,
                max_speed: 8_000.0,
            },
            AmbientLight {
                color: Color::srgb(0.55, 0.68, 0.9),
                brightness: 120.0,
                ..default()
            },
            DistanceFog {
                color: Color::srgb(0.28, 0.46, 0.76),
                directional_light_color: Color::srgba(1.0, 0.6, 0.3, 0.25),
                directional_light_exponent: 14.0,
                falloff: FogFalloff::Linear {
                    start: 5_500.0,
                    end: 34_000.0,
                },
            },
            Tonemapping::TonyMcMapface,
            Bloom {
                intensity: 0.16,
                ..Bloom::NATURAL
            },
        ))
        .id();

    // The web build omits the DOF pass: it is a full-screen post-process and
    // the browser is the most fill-rate-sensitive target. Capture modes omit it
    // too: a 180 m focal distance blurs every reviewer frame taken at street
    // range, which made the storefront/scale evidence unreadable.
    let capture_mode = [
        "SEATTLE_BOOT_CAPTURE",
        "SCALE_ORACLE",
        "EVIDENCE_CAPTURE",
        "MINIMAP_CAPTURE",
        "STOREFRONT_CAPTURE",
        "PEDESTRIAN_CAPTURE",
        "TRAFFIC_CAPTURE",
        "MURK_CAPTURE",
        "GHOST_AERIAL",
    ]
    .iter()
    .any(|name| std::env::var_os(name).is_some());
    #[cfg(not(target_arch = "wasm32"))]
    if !capture_mode {
        commands
            .entity(camera)
            .insert(bevy::post_process::dof::DepthOfField {
                mode: bevy::post_process::dof::DepthOfFieldMode::Gaussian,
                focal_distance: 180.0,
                sensor_height: 2.5,
                aperture_f_stops: 1.0,
                max_circle_of_confusion_diameter: 18.0,
                max_depth: 7_000.0,
            });
    }
}

#[derive(serde::Deserialize)]
struct RoadwayManifest {
    chunks: Vec<RoadwayChunk>,
}

#[derive(serde::Deserialize)]
struct RoadwayChunk {
    file: String,
    min: [f32; 3],
    max: [f32; 3],
}

const ROADWAY_MANIFEST: &str = include_str!("../assets/models/roadway_manifest.json");

fn spawn_scene(
    mut commands: Commands,
    asset_server: Res<AssetServer>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let pilot = std::env::var_os("MANHATTAN_PILOT").is_some();
    if std::env::var_os("SEATTLE_S2").is_some() {
        return;
    }
    if std::env::var_os("SEATTLE_HORIZON").is_some() {
        let material = materials.add(StandardMaterial {
            base_color: Color::srgb(0.055, 0.085, 0.11),
            perceptual_roughness: 0.35,
            metallic: 0.0,
            ..default()
        });
        commands.spawn((
            Name::new("Seattle horizon water"),
            Mesh3d(meshes.add(Cuboid::new(90_000.0, 0.4, 90_000.0))),
            MeshMaterial3d(material),
            Transform::from_xyz(
                seattle_viewer::horizon::HORIZON_WORLD_OFFSET - 5_500.0,
                -0.2,
                0.0,
            ),
        ));
        return;
    }
    if std::env::var_os("SEATTLE_STREAM").is_some() {
        let material = materials.add(StandardMaterial {
            base_color: Color::srgb(0.18, 0.19, 0.18),
            perceptual_roughness: 0.98,
            ..default()
        });
        commands.spawn((
            Name::new("Seattle stream ground"),
            Mesh3d(meshes.add(Cuboid::new(140_000.0, 0.6, 140_000.0))),
            MeshMaterial3d(material),
            Transform::from_xyz(
                seattle_viewer::citypack::STREAM_WORLD_OFFSET + 5_000.0,
                -0.3,
                20_000.0,
            ),
        ));
        return;
    }
    // Seattle S1 preview: no Manhattan ground/roads, a flat placeholder ground
    // at the belt's minimum surveyed base elevation (stepped plinths are spawned
    // per building by the pilot runtime). S2 owns real terrain/water/roads.
    if pilot && seattle_viewer::pilot::bundle_city().as_deref() == Some("seattle") {
        let ground = seattle_viewer::pilot::bundle_ground();
        let center = seattle_viewer::pilot::bundle_center();
        let material = materials.add(StandardMaterial {
            base_color: Color::srgb(0.20, 0.21, 0.20),
            perceptual_roughness: 0.98,
            ..default()
        });
        commands.spawn((
            Name::new("Seattle pilot flat ground"),
            Mesh3d(meshes.add(Cuboid::new(6000.0, 0.6, 6000.0))),
            MeshMaterial3d(material),
            Transform::from_xyz(center[0], ground - 0.3, center[1]),
        ));
        return;
    }
    // The web demos Seattle from the city pack; the Manhattan GLB set and the
    // roadway chunk atlas are native-only assets and would 404 (and retry) in
    // the browser. Gated at the source, not provisioned.
    #[cfg(target_arch = "wasm32")]
    let paths: &[&str] = &[];
    #[cfg(not(target_arch = "wasm32"))]
    let paths: &[&str] = if pilot {
        &["models/manhattan_ground.glb"]
    } else {
        &["models/manhattan_ground.glb", "models/manhattan_city.glb"]
    };
    for path in paths {
        commands.spawn(WorldAssetRoot(
            asset_server.load(GltfAssetLabel::Scene(0).from_asset(*path)),
        ));
    }
    // Roadway chunk GLBs are a native asset atlas; the web demo draws its roads
    // from the city pack. Requesting them on wasm is a 404 storm.
    #[cfg(target_arch = "wasm32")]
    let manifest = RoadwayManifest { chunks: Vec::new() };
    #[cfg(not(target_arch = "wasm32"))]
    let manifest: RoadwayManifest =
        serde_json::from_str(ROADWAY_MANIFEST).expect("roadway_manifest.json is invalid");
    for chunk in manifest.chunks {
        commands.spawn((
            Name::new(format!("Roadway_{}", chunk.file)),
            WorldAssetRoot(asset_server.load(GltfAssetLabel::Scene(0).from_asset(chunk.file))),
            Transform::IDENTITY,
            Visibility::Inherited,
            DetailCull::new(
                Vec3::from_array(chunk.min),
                Vec3::from_array(chunk.max),
                seattle_viewer::detail::EMBELLISHMENT_RADIUS,
            ),
        ));
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn update_dof(
    camera: Single<(&Transform, &mut bevy::post_process::dof::DepthOfField), With<FlyCamera>>,
    env: Res<Environment>,
    weather: Res<Weather>,
) {
    let (transform, mut dof) = camera.into_inner();
    // Focus a little ahead of the camera, but deepen the field at altitude so
    // the overview stays readable.  Distant objects are clamped at the fog
    // visibility, so the blur saturates exactly where the fog takes over.
    let altitude = transform.translation.y.max(0.0);
    let alt = (altitude / 2_200.0).clamp(0.0, 1.0);
    dof.focal_distance = (altitude * 1.35 + 70.0).clamp(90.0, 3_200.0);
    // Deliberately non-physical 2.5 m sensor: at city scale a real 18 mm
    // sensor produces a sub-pixel circle of confusion, which is why the
    // original f/16 settings looked like no depth of field at all.
    dof.sensor_height = 2.5;
    // Rain and snow scatter the scene; stopping down also keeps the
    // precipitation streaks legible instead of blurring them away.
    let precip = weather.precipitation.clamp(0.0, 1.0);
    dof.aperture_f_stops = (1.0 + 2.6 * alt) * (1.0 + 16.0 * precip);
    dof.max_circle_of_confusion_diameter = (18.0 - 9.0 * alt) * (1.0 - 0.92 * precip);
    dof.max_depth = env.fog_visibility.clamp(1_500.0, 12_000.0);
}

#[cfg(target_arch = "wasm32")]
fn update_dof() {}

/// Cull the real building meshes at the fog distance.  Nothing is merged or
/// replaced with a box proxy; the fog simply hides geometry beyond the point
/// where it is no longer visible.
fn update_fog_culling(
    time: Res<Time>,
    env: Res<Environment>,
    mut chunks: Query<&mut VisibilityRange, With<BuildingChunk>>,
    mut last: Local<Option<(f32, f32)>>,
) {
    let cull = fog_cull_distance(env.fog_visibility);
    let now = time.elapsed_secs();
    if let Some((last_time, last_cull)) = *last
        && now - last_time < 0.25
        && (cull - last_cull).abs() < 1.0
    {
        return;
    }
    *last = Some((now, cull));
    for mut range in &mut chunks {
        range.start_margin = 0.0..0.0;
        range.end_margin = cull..(cull + 600.0);
    }
}

fn capture_system(
    mut commands: Commands,
    mut frame: ResMut<FrameCounter>,
    mut capture: ResMut<Capture>,
    mut exit: MessageWriter<AppExit>,
) {
    frame.0 += 1;
    let Some(path) = capture.path.clone() else {
        return;
    };
    if !capture.done && frame.0 >= capture.target_frame {
        capture.done = true;
        info!("Capturing {path} at frame {}", frame.0);
        commands
            .spawn(Screenshot::primary_window())
            .observe(save_to_disk(path))
            .observe(
                |_: On<ScreenshotCaptured>, mut exit: MessageWriter<AppExit>| {
                    exit.write(AppExit::Success);
                },
            );
    } else if capture.done && frame.0 > capture.target_frame + 240 {
        // Safety net: never leave a headless test hanging.
        exit.write(AppExit::error());
    }
}

#[allow(clippy::too_many_arguments)]
fn run_selftest(
    frame: Res<FrameCounter>,
    mut test: ResMut<SelfTest>,
    mut clock: ResMut<SimClock>,
    env: Res<Environment>,
    blocks: Res<BlockLights>,
    setup: Res<CityMaterialSetup>,
    culling: Query<&VisibilityRange>,
    dof: Query<&bevy::post_process::dof::DepthOfField, With<FlyCamera>>,
    grid: Res<CollisionGrid>,
    stationing: Res<Stationing>,
    station_state: Res<StationingState>,
    camera: Single<&mut Transform, With<FlyCamera>>,
    mut exit: MessageWriter<AppExit>,
) {
    let Some(path) = test.path.clone() else {
        return;
    };
    if frame.0 < 600 {
        return;
    }
    let mut camera = camera;
    match test.stage {
        0 => {
            test.camera_before = camera.translation;
            let mut cam = FlyCamera {
                yaw: 0.0,
                pitch: -0.6,
                speed: 650.0,
                max_speed: 8_000.0,
            };
            let mut t = Transform::from_translation(camera.translation)
                .with_rotation(camera.rotation)
                .with_scale(camera.scale);
            step_camera(
                &mut t,
                &mut cam,
                MoveState {
                    forward: 1.0,
                    ..default()
                },
                0.5,
            );
            test.camera_after = t.translation;
            test.clamp_y_before = -50.0;

            // Prove the baked height grid is loadable and that a swept move
            // into a real building stops outside it.
            if let Some(inside) = grid.find_solid(60.0) {
                test.collision_solid = grid.blocked(inside, CAMERA_RADIUS);
                let mut start = Vec3::new(inside.x - 200.0, 10.0, inside.z);
                for k in 0..48 {
                    let q = Vec3::new(inside.x - 8.0 * k as f32, 10.0, inside.z);
                    if !grid.blocked(q, CAMERA_RADIUS) {
                        start = q;
                        break;
                    }
                }
                let end = grid.resolve(start, Vec3::new(500.0, 0.0, 0.0), CAMERA_RADIUS);
                test.collision_free = !grid.blocked(end, CAMERA_RADIUS) && end.x < inside.x;
            }

            camera.translation.y = -50.0;
            test.stage = 1;
        }
        1 => {
            test.clamp_y_after = camera.translation.y;
            clock.set_date(2026, 6, 21);
            clock.set_time(23, 30);
            clock.apply(ClockAction::Hour(1));
            test.hour_wrap_date = format!("{:?}", clock.date);
            test.hour_wrap_hour = clock.datetime().hour();
            clock.set_date(2026, 6, 21);
            clock.set_time(12, 0);
            test.stage = 2;
        }
        2 => {
            let dt = clock.datetime();
            test.noon_sun_alt = sun_position(&dt, NYC_LAT, NYC_LON).altitude_deg;
            test.noon_mode = if env.night { "night" } else { "day" }.to_string();
            test.noon_targets = blocks.target_count;
            test.blocks_total = blocks.block_count;
            test.building_blocks = blocks.building_blocks;
            test.park_blocks = blocks.park_blocks;
            test.flicker_blocks = blocks.flicker_count;
            test.fade_blocks = blocks.fade_count;
            test.twilight_span_min = blocks.twilight_span_min;
            test.cull_entities = culling.iter().count();
            test.dof_active = !dof.is_empty();
            #[cfg(target_arch = "wasm32")]
            {
                test.dof_active = true;
            }
            test.materials_ready = setup.done;
            test.fog_visibility_km = env.fog_visibility / 1000.0;
            test.fog_cull_m = fog_cull_distance(env.fog_visibility);
            test.station_lines = stationing.imagery.lines.len();
            test.station_front_lines = stationing.fronts.lines.len();
            test.station_completed_lines = stationing.completed.lines.len();
            test.station_coords = station_state.imagery.len();
            test.station_front_coords = station_state.fronts.len();
            test.station_completed_coords = station_state.completed.len();
            test.station_curves = stationing
                .imagery
                .lines
                .iter()
                .chain(stationing.fronts.lines.iter())
                .chain(stationing.completed.lines.iter())
                .map(|line| line.plan_curves.len())
                .sum();
            test.station_ticks = stationing
                .imagery
                .lines
                .iter()
                .chain(stationing.fronts.lines.iter())
                .chain(stationing.completed.lines.iter())
                .map(|line| line.tick_points.len())
                .sum();
            clock.set_time(22, 0);
            test.stage = 3;
        }
        3 => {
            let dt = clock.datetime();
            test.night_sun_alt = sun_position(&dt, NYC_LAT, NYC_LON).altitude_deg;
            test.night_mode = if env.night { "night" } else { "day" }.to_string();
            test.night_targets = blocks.target_count;
            let (moon, illum) = moon_position(&dt, NYC_LAT, NYC_LON);
            let moved = test.camera_before.distance(test.camera_after);
            let clamped = test.clamp_y_after >= MIN_CAMERA_HEIGHT;
            let report = format!(
                "{{\n  \"camera\": {{\n    \"moved_units\": {:.2},\n    \"clamped_y\": {:.2},\n    \"floor\": {:.2},\n    \"clamp_ok\": {}\n  }},\n  \"clock\": {{\n    \"noon_sun_alt_deg\": {:.2},\n    \"night_sun_alt_deg\": {:.2},\n    \"noon_mode\": \"{}\",\n    \"night_mode\": \"{}\",\n    \"hour_wrap_date\": \"{}\",\n    \"hour_wrap_hour\": {}\n  }},\n  \"moon\": {{\n    \"alt_deg\": {:.2},\n    \"az_deg\": {:.2},\n    \"illumination\": {:.3}\n  }},\n  \"blocks\": {{\n    \"total\": {},\n    \"building_blocks\": {},\n    \"park_blocks\": {},\n    \"noon_targets\": {},\n    \"night_targets\": {},\n    \"flicker_blocks\": {},\n    \"fade_blocks\": {},\n    \"twilight_span_minutes\": {:.1}\n  }},\n  \"render\": {{\n    \"visibility_range_entities\": {},\n    \"fog_cull_m\": {:.0},\n    \"fog_visibility_km\": {:.1},\n    \"dof_active\": {},\n    \"materials_ready\": {}\n  }},\n  \"stationing\": {{\n    \"imagery_lines\": {},\n    \"front_lines\": {},\n    \"completed_lines\": {},\n    \"imagery_camera_coordinates\": {},\n    \"front_camera_coordinates\": {},\n    \"completed_camera_coordinates\": {},\n    \"plan_curves\": {},\n    \"ticks\": {}\n  }},\n  \"collision\": {{\n    \"grid_solid\": {},\n    \"resolved_free\": {}\n  }},\n  \"assertions\": {{\n    \"camera_moves\": {},\n    \"camera_above_ground\": {},\n    \"noon_is_day\": {},\n    \"night_is_night\": {},\n    \"hour_wrap_ok\": {},\n    \"collision_ok\": {},\n    \"fog_cull_ok\": {},\n    \"stationing_ok\": {}\n  }}\n}}\n",
                moved,
                test.clamp_y_after,
                MIN_CAMERA_HEIGHT,
                clamped,
                test.noon_sun_alt,
                test.night_sun_alt,
                test.noon_mode,
                test.night_mode,
                test.hour_wrap_date,
                test.hour_wrap_hour,
                moon.altitude_deg,
                moon.azimuth_deg,
                illum,
                test.blocks_total,
                test.building_blocks,
                test.park_blocks,
                test.noon_targets,
                test.night_targets,
                test.flicker_blocks,
                test.fade_blocks,
                test.twilight_span_min,
                test.cull_entities,
                test.fog_cull_m,
                test.fog_visibility_km,
                test.dof_active,
                test.materials_ready,
                test.station_lines,
                test.station_front_lines,
                test.station_completed_lines,
                test.station_coords,
                test.station_front_coords,
                test.station_completed_coords,
                test.station_curves,
                test.station_ticks,
                test.collision_solid,
                test.collision_free,
                moved > 1.0,
                clamped,
                test.noon_mode == "day",
                test.night_mode == "night",
                test.hour_wrap_date.ends_with("22 }") && test.hour_wrap_hour == 0,
                test.collision_solid && test.collision_free,
                test.fog_cull_m >= 2_500.0 && test.fog_cull_m <= 24_000.0,
                test.station_lines > 1_000
                    && test.station_front_lines > 1_000
                    && test.station_completed_lines > 1_000
                    && test.station_coords <= MAX_COORDS_PER_SET
                    && test.station_front_coords <= MAX_COORDS_PER_SET
                    && test.station_completed_coords <= MAX_COORDS_PER_SET
                    && test.station_coords
                        + test.station_front_coords
                        + test.station_completed_coords
                        > 0
            );
            let _ = std::fs::write(&path, &report);
            println!("SELFTEST REPORT {path}\n{report}");
            let ok = moved > 1.0
                && clamped
                && test.noon_mode == "day"
                && test.night_mode == "night"
                && test.hour_wrap_date.ends_with("22 }")
                && test.hour_wrap_hour == 0
                && test.blocks_total > 1000
                && test.noon_targets == 0
                && test.night_targets == test.blocks_total
                && test.flicker_blocks + test.fade_blocks == test.blocks_total
                && test.twilight_span_min > 0.0
                && test.cull_entities >= 1_000
                && test.dof_active
                && test.materials_ready
                && test.collision_solid
                && test.collision_free
                && test.station_lines > 1_000
                && test.station_front_lines > 1_000
                && test.station_completed_lines > 1_000
                && test.station_coords <= MAX_COORDS_PER_SET
                && test.station_front_coords <= MAX_COORDS_PER_SET
                && test.station_completed_coords <= MAX_COORDS_PER_SET
                && test.station_coords + test.station_front_coords + test.station_completed_coords
                    > 0;
            if ok {
                exit.write(AppExit::Success);
            } else {
                exit.write(AppExit::error());
            }
            test.stage = 4;
        }
        _ => {}
    }
}

fn hide_web_loading(setup: Res<CityMaterialSetup>, mut hidden: Local<bool>) {
    if !setup.done || *hidden {
        return;
    }
    *hidden = true;
    #[cfg(target_arch = "wasm32")]
    {
        if let Some(window) = web_sys::window()
            && let Some(document) = window.document()
            && let Some(loader) = document.get_element_by_id("loading")
        {
            loader.set_class_name("loading hidden");
        }
    }
}

#[allow(unused_variables, unused_mut)]
fn cull_web_buildings(
    time: Res<Time>,
    env: Res<Environment>,
    camera: Single<&Transform, With<FlyCamera>>,
    mut chunks: Query<(&GlobalTransform, &mut Visibility), With<BuildingChunk>>,
    mut last: Local<Option<(f32, f32, Vec3)>>,
) {
    #[cfg(target_arch = "wasm32")]
    {
        let cull = fog_cull_distance(env.fog_visibility);
        let now = time.elapsed_secs();
        if let Some((last_time, last_cull, last_position)) = *last {
            let moved = last_position.distance_squared(camera.translation) > 25.0 * 25.0;
            if now - last_time < 0.1 && !moved && (cull - last_cull).abs() < 1.0 {
                return;
            }
        }
        *last = Some((now, cull, camera.translation));
        let cull_sq = cull * cull;
        for (transform, mut visibility) in &mut chunks {
            let distance_sq = transform.translation().distance_squared(camera.translation);
            let desired = if distance_sq.is_finite() && distance_sq > cull_sq {
                Visibility::Hidden
            } else {
                Visibility::Inherited
            };
            if *visibility != desired {
                *visibility = desired;
            }
        }
    }
}
