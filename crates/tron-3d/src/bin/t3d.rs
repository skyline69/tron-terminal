//! `t3d` — CLI utility for displaying and controlling 3D scenes in Tron (and
//! any terminal implementing the Tron 3D `T3` v0 protocol).

use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use tron_3d::{
    DeleteSelector, PlaceOptions, UpdateOptions, build_demo_glb, encode_delete, encode_query,
    encode_transmit_and_place_file, encode_transmit_and_place_inline, encode_update,
};
use tron_core::{CameraSpec, InteractionMode, ShadingMode, ViewportBackground, ViewportCursor};

#[derive(Parser)]
#[command(name = "t3d", about = "Display interactive 3D models in terminals supporting the Tron 3D (T3) protocol")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Display a built-in procedural 3D torus knot (no external files needed).
    Demo {
        #[arg(long, default_value_t = 48)]
        cols: u32,
        #[arg(long, default_value_t = 20)]
        rows: u32,
        #[arg(long, value_enum, default_value_t = CliShading::Pbr)]
        shading: CliShading,
        #[arg(long, default_value = "transparent")]
        bg: String,
        /// Hover CSS cursor name (`auto`, `grab`, `crosshair`, `pointer`, ...).
        #[arg(long, default_value = "auto")]
        cursor: String,
        /// Active drag CSS cursor name (`auto`, `grabbing`, `move`, ...).
        #[arg(long, default_value = "auto")]
        drag_cursor: String,
        #[arg(long, default_value_t = 1)]
        id: u32,
    },
    /// Display a binary glTF 2.0 (`.glb`) file inside the terminal.
    Show {
        /// Path to the `.glb` file.
        file: PathBuf,
        #[arg(long, default_value_t = 48)]
        cols: u32,
        #[arg(long, default_value_t = 20)]
        rows: u32,
        #[arg(long, value_enum, default_value_t = CliShading::Pbr)]
        shading: CliShading,
        #[arg(long, default_value = "transparent")]
        bg: String,
        /// Hover CSS cursor name (`auto`, `grab`, `crosshair`, `pointer`, ...).
        #[arg(long, default_value = "auto")]
        cursor: String,
        /// Active drag CSS cursor name (`auto`, `grabbing`, `move`, ...).
        #[arg(long, default_value = "auto")]
        drag_cursor: String,
        #[arg(long, default_value_t = 1)]
        id: u32,
        /// Transmit bytes inline over the PTY (works over SSH).
        #[arg(long)]
        inline: bool,
        /// Compress inline payload with zlib (`o=z`).
        #[arg(long)]
        compress: bool,
        /// Keep cursor in place after placement (`C=1`, for TUIs).
        #[arg(long)]
        no_cursor_move: bool,
    },
    /// Update shading, cursor, camera, or JSON transforms/debug overlay on an active 3D scene.
    Update {
        /// Asset ID to update.
        id: u32,
        #[arg(long)]
        placement: Option<u32>,
        #[arg(long, value_enum)]
        shading: Option<CliShading>,
        /// Hover CSS cursor name (`auto`, `grab`, `crosshair`, `pointer`, ...).
        #[arg(long)]
        cursor: Option<String>,
        /// Active drag CSS cursor name (`auto`, `grabbing`, `move`, ...).
        #[arg(long)]
        drag_cursor: Option<String>,
        /// Camera in `auto` or `yaw:pitch:dist:tx:ty:tz:fov` form.
        #[arg(long)]
        cam: Option<String>,
        /// JSON update payload (`{"transforms":..., "visibility":..., "debug":...}`).
        #[arg(long)]
        json: Option<String>,
    },
    /// Delete 3D placements or assets.
    Clear {
        /// Delete a specific asset ID instead of the active screen.
        #[arg(long)]
        id: Option<u32>,
        /// Clear all placements and free all cached assets (`d=A`).
        #[arg(long)]
        all: bool,
    },
    /// Emit a `T3` capability probe (`a=q` + `DA1`).
    Probe,
}

#[derive(Copy, Clone, ValueEnum)]
enum CliShading {
    Pbr,
    Matcap,
    Wireframe,
    Normals,
    Unlit,
}

impl From<CliShading> for ShadingMode {
    fn from(value: CliShading) -> Self {
        match value {
            CliShading::Pbr => Self::Pbr,
            CliShading::Matcap => Self::Matcap,
            CliShading::Wireframe => Self::Wireframe,
            CliShading::Normals => Self::Normals,
            CliShading::Unlit => Self::Unlit,
        }
    }
}

fn parse_cursor(val: &str) -> Result<ViewportCursor, String> {
    if val.eq_ignore_ascii_case("auto") {
        return Ok(ViewportCursor::Auto);
    }
    if val.is_empty() || val.len() > 32 || !val.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err(format!("invalid cursor name `{val}`"));
    }
    Ok(ViewportCursor::Named(val.to_owned()))
}

fn parse_bg(val: &str) -> Result<ViewportBackground, String> {
    if val.eq_ignore_ascii_case("transparent") {
        return Ok(ViewportBackground::Transparent);
    }
    let hex = val.strip_prefix('#').unwrap_or(val);
    let byte = |s: &str| u8::from_str_radix(s, 16).map_err(|_| format!("invalid hex color `{val}`"));
    match hex.len() {
        6 => Ok(ViewportBackground::Color([byte(&hex[0..2])?, byte(&hex[2..4])?, byte(&hex[4..6])?, 255])),
        8 => {
            Ok(ViewportBackground::Color([byte(&hex[0..2])?, byte(&hex[2..4])?, byte(&hex[4..6])?, byte(&hex[6..8])?]))
        }
        _ => Err(format!("expected `transparent`, RRGGBB, or RRGGBBAA, got `{val}`")),
    }
}

fn parse_cam(val: &str) -> Result<CameraSpec, String> {
    if val == "auto" {
        return Ok(CameraSpec::Auto);
    }
    let nums: Result<Vec<f32>, _> = val.split(':').map(str::parse::<f32>).collect();
    let nums = nums.map_err(|_| "camera must be `auto` or `yaw:pitch:dist:tx:ty:tz:fov`".to_owned())?;
    if nums.len() != 7 || nums.iter().any(|v| !v.is_finite()) {
        return Err("camera expects 7 finite floats separated by `:`".into());
    }
    Ok(CameraSpec::Orbit {
        yaw_deg: nums[0],
        pitch_deg: nums[1],
        distance: nums[2],
        target: [nums[3], nums[4], nums[5]],
        fov_deg: nums[6],
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let mut stdout = io::stdout().lock();

    match cli.command {
        Command::Demo { cols, rows, shading, bg, cursor, drag_cursor, id } => {
            let glb = build_demo_glb();
            let opts = PlaceOptions {
                cols,
                rows,
                shading: shading.into(),
                background: parse_bg(&bg)?,
                interaction: InteractionMode::Local,
                cursor: parse_cursor(&cursor)?,
                drag_cursor: parse_cursor(&drag_cursor)?,
                quiet: 1,
                ..PlaceOptions::default()
            };
            let seq = encode_transmit_and_place_inline(id, 0, &glb, true, &opts);
            stdout.write_all(&seq)?;
            stdout.write_all(b"\n")?;
        }
        Command::Show { file, cols, rows, shading, bg, cursor, drag_cursor, id, inline, compress, no_cursor_move } => {
            let opts = PlaceOptions {
                cols,
                rows,
                no_cursor_move,
                shading: shading.into(),
                background: parse_bg(&bg)?,
                interaction: InteractionMode::Local,
                cursor: parse_cursor(&cursor)?,
                drag_cursor: parse_cursor(&drag_cursor)?,
                quiet: 1,
                ..PlaceOptions::default()
            };
            let seq = if inline {
                let bytes = fs::read(&file)?;
                encode_transmit_and_place_inline(id, 0, &bytes, compress, &opts)
            } else {
                let abs = fs::canonicalize(&file)?;
                encode_transmit_and_place_file(id, 0, &abs, &opts)
            };
            stdout.write_all(&seq)?;
            if !no_cursor_move {
                stdout.write_all(b"\n")?;
            }
        }
        Command::Update { id, placement, shading, cursor, drag_cursor, cam, json } => {
            let camera = match cam {
                Some(c) => Some(parse_cam(&c)?),
                None => None,
            };
            let cursor = match cursor {
                Some(c) => Some(parse_cursor(&c)?),
                None => None,
            };
            let drag_cursor = match drag_cursor {
                Some(c) => Some(parse_cursor(&c)?),
                None => None,
            };
            let opts = UpdateOptions {
                placement_id: placement,
                shading: shading.map(Into::into),
                cursor,
                drag_cursor,
                camera,
                json_payload: json.as_deref(),
                quiet: 1,
            };
            let seq = encode_update(id, &opts);
            stdout.write_all(&seq)?;
        }
        Command::Clear { id, all } => {
            let selector = if all {
                DeleteSelector::All
            } else if let Some(id) = id {
                DeleteSelector::Asset(id)
            } else {
                DeleteSelector::ActiveScreen
            };
            let seq = encode_delete(selector, 1);
            stdout.write_all(&seq)?;
        }
        Command::Probe => {
            let seq = encode_query(1);
            stdout.write_all(&seq)?;
        }
    }

    stdout.flush()?;
    Ok(())
}
