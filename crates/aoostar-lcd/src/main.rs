//! Front-panel status display daemon for the AOOSTAR WTR MAX.

mod collect;
mod config;
mod model;
mod render;
mod shutdown;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use asterctl_lcd::AooScreenBuilder;
use clap::{Parser, Subcommand};

use crate::collect::{Collector, collect_once};
use crate::config::Config;
use crate::model::Snapshot;
use crate::render::i18n::I18n;
use crate::render::{Rotation, render_all, render_canvas};

const DEFAULT_CONFIG: &str = "/etc/aoostar-lcd.toml";
const SIGNAL_SLEEP_SLICE: Duration = Duration::from_millis(100);

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Drive the LCD: collect, render and send frames at the configured cadence.
    Run {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
    },
    /// Validate the configuration and run one full collection (never touches the LCD).
    Check {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
    },
    /// Print one complete snapshot as JSON (input for `preview`).
    Snapshot {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
    },
    /// Render every page of a snapshot JSON to `<out-dir>/<page>.png`.
    Preview {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
        #[arg(long)]
        fixture: PathBuf,
        #[arg(long)]
        out_dir: PathBuf,
    },
    /// Switch the LCD off.
    Off {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
    },
    /// Show shutdown/reboot progress until the watched services have stopped.
    /// With no shutdown in progress, switches the panel off immediately.
    Shutdown {
        #[arg(long, default_value = DEFAULT_CONFIG)]
        config: PathBuf,
        /// Give up after this many seconds even if services are still stopping.
        #[arg(long, default_value_t = 80)]
        max_secs: u64,
    },
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().command {
        Command::Run { config } => run(&Config::load(&config)?),
        Command::Check { config } => check(&Config::load(&config)?),
        Command::Snapshot { config } => {
            let snapshot = collect_once(&Config::load(&config)?);
            println!("{}", serde_json::to_string_pretty(&snapshot)?);
            Ok(())
        }
        Command::Preview {
            config,
            fixture,
            out_dir,
        } => preview(&Config::load(&config)?, &fixture, &out_dir),
        Command::Off { config } => switch_off(&Config::load(&config)?),
        Command::Shutdown { config, max_secs } => shutdown::run(&Config::load(&config)?, max_secs),
    }
}

pub(crate) fn open_screen(config: &Config) -> anyhow::Result<asterctl_lcd::AooScreen> {
    let device = config.display.device.to_string_lossy();
    let mut builder = AooScreenBuilder::new();
    builder.batch_chunks(config.display.batch_chunks);
    let mut screen = builder.open_device(&device).context("opening LCD")?;
    screen.init().context("initialising LCD")?;
    Ok(screen)
}

pub(crate) fn switch_off(config: &Config) -> anyhow::Result<()> {
    let device = config.display.device.to_string_lossy();
    let mut builder = AooScreenBuilder::new();
    builder.batch_chunks(config.display.batch_chunks);
    builder
        .open_device(&device)
        .context("opening LCD")?
        .off()
        .context("switching LCD off")
}

pub(crate) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

fn sleep_interruptible(duration: Duration, stop: &AtomicBool) {
    let deadline = Instant::now() + duration;
    while !stop.load(Ordering::Relaxed) {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        thread::sleep(rem.min(SIGNAL_SLEEP_SLICE));
    }
}

fn run(config: &Config) -> anyhow::Result<()> {
    // Validate translations and emit config warnings before opening the serial port.
    let strings = I18n::load(config)?;
    for warning in config.warnings() {
        eprintln!("aoostar-lcd: warning: {warning}");
    }

    let stop = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&stop))
        .context("registering SIGTERM handler")?;
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&stop))
        .context("registering SIGINT handler")?;

    let mut collector = Collector::start(config);
    let mut rotation = Rotation::new(Instant::now());
    let mut screen: Option<asterctl_lcd::AooScreen> = None;
    let mut backoff = Duration::from_secs(1);
    let reconnect_max = config.display.reconnect_max();
    let frame_interval = config.display.frame_interval();
    let full_refresh = config.display.full_refresh();

    let mut disconnected = false;
    let mut heartbeat_failed = false;
    let mut flash = false;
    let mut last_page = None;
    let mut last_full = Instant::now();

    eprintln!("aoostar-lcd {} running", env!("CARGO_PKG_VERSION"));

    while !stop.load(Ordering::Relaxed) {
        if screen.is_none() {
            match open_screen(config) {
                Ok(opened) => {
                    if disconnected {
                        eprintln!("aoostar-lcd: display reconnected");
                        disconnected = false;
                    }
                    backoff = Duration::from_secs(1);
                    last_page = None;
                    screen = Some(opened);
                }
                Err(error) => {
                    if !disconnected {
                        eprintln!("aoostar-lcd: display unavailable ({error:#}); retrying");
                        disconnected = true;
                    }
                    sleep_interruptible(backoff, &stop);
                    backoff = backoff.saturating_mul(2).min(reconnect_max);
                    continue;
                }
            }
        }

        let tick = Instant::now();
        let snapshot = collector.snapshot();
        let (page, index, count) = rotation.tick(&snapshot, config, &strings, tick);

        let Some(active_screen) = screen.as_mut() else {
            continue;
        };
        if last_page != Some(page) || tick.duration_since(last_full) >= full_refresh {
            active_screen.clear_cache();
            last_full = tick;
            last_page = Some(page);
        }

        flash = !flash;
        let canvas = render_canvas(
            page,
            &snapshot,
            config,
            unix_now(),
            (index, count),
            flash,
            &strings,
        );

        if let Err(error) = active_screen.send_rgba(canvas.rgba()) {
            eprintln!("aoostar-lcd: frame send failed ({error:#}); reconnecting");
            screen = None;
            last_page = None;
            disconnected = true;
            backoff = Duration::from_secs(1);
            continue;
        }

        if let Err(error) = std::fs::write(&config.display.heartbeat, unix_now().to_string()) {
            if !heartbeat_failed {
                eprintln!(
                    "cannot write heartbeat {}: {error}",
                    config.display.heartbeat.display()
                );
            }
            heartbeat_failed = true;
        } else {
            heartbeat_failed = false;
        }

        sleep_interruptible(frame_interval.saturating_sub(tick.elapsed()), &stop);
    }

    // Release the serial device cleanly before ExecStopPost runs.
    drop(screen);
    drop(collector);
    Ok(())
}

fn check(config: &Config) -> anyhow::Result<()> {
    let strings = I18n::load(config)?;
    for warning in config.warnings() {
        eprintln!("aoostar-lcd: warning: {warning}");
    }
    render::canvas::check_fonts().context("embedded fonts")?;
    let snapshot = collect::check_once(config)?;
    for (page, frame) in render_all(&snapshot, config, snapshot.taken_at, &strings) {
        anyhow::ensure!(
            frame.dimensions() == asterctl_lcd::DISPLAY_SIZE,
            "page {} rendered at {:?}",
            page.slug(),
            frame.dimensions()
        );
    }
    let present = snapshot.disks.iter().filter(|disk| disk.present).count();
    println!(
        "config ok; disks {present}/{}; volumes {}; problems {}; alerts {:?}; ci running {}",
        snapshot.disks.len(),
        snapshot.volumes.len(),
        snapshot.health.problems.len(),
        snapshot.health.alerts,
        snapshot.ci.running.len(),
    );
    Ok(())
}

fn preview(config: &Config, fixture: &Path, out_dir: &Path) -> anyhow::Result<()> {
    let strings = I18n::load(config)?;
    let text = std::fs::read_to_string(fixture)
        .with_context(|| format!("reading {}", fixture.display()))?;
    let snapshot: Snapshot = serde_json::from_str(&text).context("parsing snapshot")?;
    std::fs::create_dir_all(out_dir)?;
    let now = if snapshot.taken_at > 0 {
        snapshot.taken_at
    } else {
        unix_now()
    };
    for (page, frame) in render_all(&snapshot, config, now, &strings) {
        let path = out_dir.join(format!("{}.png", page.slug()));
        frame
            .save(&path)
            .with_context(|| format!("writing {}", path.display()))?;
        println!("{}", path.display());
    }
    Ok(())
}
