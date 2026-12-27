//! Page layouts. Every page shares the status bar; bodies are tuned for
//! legibility from a distance: few items, big numbers, colour only for state.

mod dashboard;
mod proxmox;
mod status_bar;
mod takeover;

use image::RgbImage;

use crate::config::{Config, Tone};
use crate::model::{DiskKind, Snapshot};

use super::Page;
use super::canvas::{Align, Area, Canvas, Style, fit};
use super::i18n::I18n;
use super::theme::{
    BACKGROUND, DETAIL, LABEL, MIN_SIZE, PANEL, TEXT, TITLE, TRACK, VALUE_XL, tone_color, tone_fill,
};

pub use takeover::shutdown_page;

pub(super) const WIDTH: f32 = asterctl_lcd::DISPLAY_SIZE.0 as f32;
pub(super) const HEIGHT: f32 = asterctl_lcd::DISPLAY_SIZE.1 as f32;
pub(super) const MARGIN: f32 = 8.0;
pub(super) const GAP: f32 = 8.0;
pub(super) const BAR_HEIGHT: f32 = 64.0;
pub(super) const BODY_TOP: f32 = BAR_HEIGHT + GAP;
pub(super) const BODY_HEIGHT: f32 = HEIGHT - BODY_TOP - MARGIN;
pub(super) const PAD: f32 = 18.0;
pub(super) const RADIUS: f32 = 14.0;
pub(super) const RIGHT_EDGE: f32 = WIDTH - MARGIN - PAD;
/// One content inset for every panel header, derived from the page padding.
pub(super) const HEADER_INSET: f32 = PAD;

pub fn render_canvas(
    page: Page,
    snapshot: &Snapshot,
    config: &Config,
    now_unix: i64,
    position: (usize, usize),
    flash: bool,
    strings: &I18n,
) -> Canvas {
    let view = View {
        snapshot,
        config,
        now: now_unix,
        flash,
        strings,
    };
    if page == Page::Alarm {
        return takeover::alarm(&view);
    }
    if page == Page::Startup {
        return takeover::startup(&view);
    }
    let mut canvas = Canvas::new(WIDTH as u32, HEIGHT as u32, BACKGROUND);
    status_bar::draw(&mut canvas, &view, position);
    match page {
        Page::Alarm | Page::Startup => unreachable!("handled above"),
        Page::Home => dashboard::home(&mut canvas, &view),
        Page::Problems => dashboard::problems(&mut canvas, &view),
        Page::Pve => proxmox::overview(&mut canvas, &view),
        Page::PveGuests => proxmox::guests(&mut canvas, &view),
        Page::ProxmoxStorage => proxmox::storage(&mut canvas, &view),
        Page::ProxmoxTasks => proxmox::tasks(&mut canvas, &view),
        Page::PveCluster => proxmox::cluster(&mut canvas, &view),
        Page::External(group) => dashboard::external(&mut canvas, &view, group),
        Page::Ci => dashboard::ci(&mut canvas, &view),
        Page::Hdd => dashboard::hdd(&mut canvas, &view),
        Page::Zfs => dashboard::zfs(&mut canvas, &view),
        Page::Temps => dashboard::temps(&mut canvas, &view),
        Page::Load => dashboard::load(&mut canvas, &view),
        Page::Space => dashboard::space(&mut canvas, &view),
    }
    canvas
}

pub fn render(
    page: Page,
    snapshot: &Snapshot,
    config: &Config,
    now_unix: i64,
    position: (usize, usize),
    flash: bool,
    strings: &I18n,
) -> RgbImage {
    render_canvas(page, snapshot, config, now_unix, position, flash, strings).into_rgb()
}

pub(super) struct View<'a> {
    pub snapshot: &'a Snapshot,
    pub config: &'a Config,
    pub now: i64,
    /// Alarm blink phase; the caller flips it every frame.
    pub flash: bool,
    /// Localized UI strings for the configured language.
    pub strings: &'a I18n,
}

impl View<'_> {
    pub fn memory_used_percent(&self) -> Option<f32> {
        let host = &self.snapshot.host;
        (host.mem_total > 0).then(|| {
            host.mem_total.saturating_sub(host.mem_available) as f32 * 100.0 / host.mem_total as f32
        })
    }

    pub fn longest_pipeline_secs(&self) -> Option<i64> {
        self.snapshot
            .ci
            .running
            .iter()
            .filter(|pipeline| pipeline.started_at > 0)
            .map(|pipeline| (self.now - pipeline.started_at).max(0))
            .max()
    }

    pub fn active_proxmox_tasks(
        &self,
    ) -> Option<(crate::model::proxmox::Kind, usize, Option<i64>)> {
        if !super::proxmox_allowed(self.config) {
            return None;
        }
        let proxmox = self.snapshot.proxmox.as_ref()?;
        let active = &proxmox.tasks.as_ref()?.active;
        if active.is_empty() {
            return None;
        }
        let longest = active
            .iter()
            .filter(|task| task.started_at > 0)
            .map(|task| (self.now - task.started_at).max(0))
            .max();
        Some((proxmox.kind, active.len(), longest))
    }

    pub fn ci_tone(&self, seconds: i64) -> Tone {
        self.config
            .thresholds
            .ci_minutes
            .classify(seconds.max(0) as f32 / 60.0)
    }

    pub fn hdd_temp_max(&self) -> Option<f32> {
        self.snapshot
            .disks
            .iter()
            .filter(|disk| disk.kind == DiskKind::Hdd)
            .filter_map(|disk| disk.temp_c)
            .reduce(f32::max)
    }
}

// ------------------------------------------------------------ building blocks

pub(super) struct Tile {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Tile {
    pub fn grid(columns: usize, rows: usize, top: f32, height: f32) -> Vec<Self> {
        let w = (WIDTH - 2.0 * MARGIN - GAP * (columns as f32 - 1.0)) / columns as f32;
        let h = (height - GAP * (rows as f32 - 1.0)) / rows as f32;
        (0..rows)
            .flat_map(|row| {
                (0..columns).map(move |column| Self {
                    x: MARGIN + column as f32 * (w + GAP),
                    y: top + row as f32 * (h + GAP),
                    w,
                    h,
                })
            })
            .collect()
    }

    pub fn panel(&self, canvas: &mut Canvas) {
        canvas.rounded_rect(self.x, self.y, self.w, self.h, RADIUS, PANEL);
    }

    pub fn inner(&self) -> f32 {
        self.w - 2.0 * PAD
    }
}

/// Big number with a smaller unit sharing its baseline, left aligned.
fn value_with_unit(
    canvas: &mut Canvas,
    x: f32,
    baseline: f32,
    max_width: f32,
    style: Style,
    value: &str,
    unit: &str,
) {
    let unit_style = LABEL.color(style.color);
    let unit_width = if unit.is_empty() {
        0.0
    } else {
        Canvas::measure(unit_style, unit) + 8.0
    };
    let (fitted, text) = fit(style, 40.0, max_width - unit_width, value);
    let width = canvas.text(x, baseline, Align::Left, fitted, &text);
    if !unit.is_empty() {
        canvas.text(x + width + 8.0, baseline, Align::Left, unit_style, unit);
    }
}

/// Wide headline tile: big value on the left (with a meter under it), label
/// and two detail lines in a right-hand column so the width carries text.
pub(super) struct Headline<'a> {
    pub label: String,
    pub value: String,
    pub unit: &'a str,
    pub tone: Tone,
    pub lines: [String; 2],
    pub meter: Option<(f32, Tone)>,
}

const HEADLINE_VALUE_WIDTH: f32 = 214.0;

pub(super) fn headline(canvas: &mut Canvas, tile: &Tile, item: &Headline<'_>) {
    tile.panel(canvas);
    let x = tile.x + PAD;
    // The meter keeps the same inset as the side padding, and the big value
    // is ink-centered in the space above it.
    let meter_y = tile.y + tile.h - PAD - 8.0;
    let (above, below) = Canvas::ink_box(VALUE_XL, &item.value);
    let value_baseline = tile.y + (meter_y - 14.0 - tile.y - above - below) / 2.0 + above;
    value_with_unit(
        canvas,
        x - 3.0,
        value_baseline,
        HEADLINE_VALUE_WIDTH + 3.0,
        VALUE_XL.color(tone_color(item.tone)),
        &item.value,
        item.unit,
    );
    if let Some((fraction, tone)) = item.meter {
        canvas.meter(
            Area::new(x, meter_y, HEADLINE_VALUE_WIDTH, 8.0),
            fraction,
            tone_fill(tone),
            TRACK,
        );
    }

    let column = x + HEADLINE_VALUE_WIDTH + 16.0;
    let width = tile.x + tile.w - PAD - column;
    let label_baseline = tile.y + 14.0 + Canvas::cap_height(LABEL);
    canvas.text_fit(
        column,
        label_baseline,
        Align::Left,
        LABEL,
        width,
        &item.label,
    );
    // The column has room for larger detail text than the panel minimum.
    let line_style = DETAIL.color(TEXT).size(42.0);
    let mut baseline = label_baseline;
    for line in &item.lines {
        baseline += Canvas::cap_height(line_style) + 14.0;
        if !line.is_empty() {
            canvas.text_fit(column, baseline, Align::Left, line_style, width, line);
        }
    }
}

pub(super) fn empty_message(canvas: &mut Canvas, text: &str) {
    let style = TITLE.color(super::theme::MUTED);
    canvas.text(
        WIDTH / 2.0,
        cap_center_baseline(BODY_TOP, BODY_HEIGHT, style),
        Align::Center,
        style,
        text,
    );
}

/// A panel row card; `accent` draws the colored stripe on the left edge.
pub(super) fn card(
    canvas: &mut Canvas,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    accent: Option<super::theme::Rgb>,
) {
    canvas.rounded_rect(x, y, w, h, RADIUS, PANEL);
    if let Some(color) = accent {
        canvas.rounded_rect(x, y, 12.0, h, 6.0, color);
    }
}

/// Baseline centred vertically by cap height inside `y..y+h`.
pub(super) fn cap_center_baseline(y: f32, h: f32, style: Style) -> f32 {
    y + h / 2.0 + Canvas::cap_height(style) / 2.0
}

/// Baseline of a single line whose ink box is centered in a row: pixel
/// symmetry regardless of descenders or digit overshoot.
pub(super) fn center_baseline(y: f32, h: f32, style: Style, text: &str) -> f32 {
    let (above, below) = Canvas::ink_box(style, text);
    y + (h - above - below) / 2.0 + above
}

/// Baseline of a row where two styles share one baseline: centered by the
/// taller ink box of the two (ZFS pool rows: name + details).
pub(super) fn center_baseline_pair(
    y: f32,
    h: f32,
    first: Style,
    first_text: &str,
    second: Style,
    second_text: &str,
) -> f32 {
    let (fa, fb) = Canvas::ink_box(first, first_text);
    let (sa, sb) = Canvas::ink_box(second, second_text);
    let (above, below) = (fa.max(sa), fb.max(sb));
    y + (h - above - below) / 2.0 + above
}

/// Baselines of a title-over-detail block, ink box centered in the row.
pub(super) fn two_line_baselines(
    y: f32,
    h: f32,
    title: Style,
    title_text: &str,
    detail: Style,
    detail_text: &str,
    gap: f32,
) -> (f32, f32) {
    let (ta, _) = Canvas::ink_box(title, title_text);
    let (da, db) = Canvas::ink_box(detail, detail_text);
    let block = ta + gap + da + db;
    let top = y + (h - block) / 2.0;
    (top + ta, top + ta + gap + da)
}

/// Rows of equal height filling `top..HEIGHT - MARGIN`.
pub(super) fn rows(top: f32, count: usize, gap: f32) -> (f32, impl Fn(usize) -> f32) {
    let count = count.max(1);
    let height = (HEIGHT - MARGIN - top - gap * (count as f32 - 1.0)) / count as f32;
    (height, move |index: usize| {
        top + index as f32 * (height + gap)
    })
}

pub(super) fn table_header(canvas: &mut Canvas, columns: &[(f32, Align, &str)]) -> f32 {
    let style = LABEL.size(MIN_SIZE);
    let baseline = BODY_TOP + HEADER_INSET * 0.6 + Canvas::cap_height(style);
    for &(x, align, text) in columns {
        if !text.is_empty() {
            canvas.text(x, baseline, align, style, text);
        }
    }
    baseline + 12.0
}

pub(super) fn row_panel(canvas: &mut Canvas, y: f32, height: f32) {
    canvas.rounded_rect(MARGIN, y, WIDTH - 2.0 * MARGIN, height, 10.0, PANEL);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::systemd::Target;
    use crate::model::{Problem, ProblemClass, Severity};
    use crate::render::theme::Rgb;
    use crate::shutdown::Progress;

    fn config() -> Config {
        Config::parse(include_str!("../../../../../config.example.toml")).unwrap()
    }

    #[test]
    fn phase_pages_render_at_display_size() {
        let progress = Progress {
            total: 13,
            stopped: 5,
            pending: vec!["immich".into(), "gitea".into()],
            failed: vec!["docker".into()],
        };
        let frame = shutdown_page(
            Target::Reboot,
            &I18n::english(),
            &progress,
            true,
            Some(9),
            41,
            false,
        );
        assert_eq!(frame.dimensions(), asterctl_lcd::DISPLAY_SIZE);

        let done = shutdown_page(
            Target::Poweroff,
            &I18n::russian(),
            &Progress::default(),
            true,
            Some(0),
            55,
            true,
        );
        assert_eq!(done.dimensions(), asterctl_lcd::DISPLAY_SIZE);

        // Overflow of the service list.
        let many = Progress {
            total: 13,
            stopped: 2,
            pending: (0..8).map(|index| format!("svc{index}")).collect(),
            failed: Vec::new(),
        };
        let frame = shutdown_page(
            Target::Reboot,
            &I18n::english(),
            &many,
            true,
            None,
            10,
            false,
        );
        assert_eq!(frame.dimensions(), asterctl_lcd::DISPLAY_SIZE);
    }

    #[test]
    fn startup_page_renders_at_display_size() {
        let config = config();
        let mut snapshot = Snapshot::default();
        snapshot.host.uptime_secs = Some(47);
        snapshot.services = (0..8)
            .map(|index| crate::model::ServiceStatus {
                subject: format!("svc{index}"),
                active: index == 7,
            })
            .collect();
        let frame = render(
            Page::Startup,
            &snapshot,
            &config,
            0,
            (0, 1),
            true,
            &I18n::english(),
        );
        assert_eq!(frame.dimensions(), asterctl_lcd::DISPLAY_SIZE);
    }

    #[test]
    fn alarm_overflow_uses_localized_more_string() {
        let config = config();
        let mut snapshot = Snapshot::default();
        for index in 0..14 {
            snapshot.health.problems.push(Problem {
                class: ProblemClass::Outage,
                severity: Severity::Critical,
                subject: format!("svc{index}"),
                ..Problem::default()
            });
        }
        // Renders in both English and Russian without hardcoded language leakage.
        let en = render(
            Page::Alarm,
            &snapshot,
            &config,
            0,
            (0, 1),
            true,
            &I18n::english(),
        );
        let ru = render(
            Page::Alarm,
            &snapshot,
            &config,
            0,
            (0, 1),
            true,
            &I18n::russian(),
        );
        assert_eq!(en.dimensions(), asterctl_lcd::DISPLAY_SIZE);
        assert_eq!(ru.dimensions(), asterctl_lcd::DISPLAY_SIZE);
        assert_ne!(en.as_raw(), ru.as_raw());
    }

    #[test]
    fn multi_alarm_headline_and_grid_bands_do_not_overlap() {
        let cfg = config();
        for count in [1usize, 2, 4, 8, 14] {
            let mut snapshot = Snapshot::default();
            for index in 0..count {
                snapshot.health.problems.push(Problem {
                    class: ProblemClass::Outage,
                    severity: Severity::Critical,
                    subject: format!("svc{index}"),
                    ..Problem::default()
                });
            }
            for strings in [I18n::english(), I18n::russian()] {
                let img = render(Page::Alarm, &snapshot, &cfg, 0, (0, 1), false, &strings);
                assert_eq!(img.dimensions(), asterctl_lcd::DISPLAY_SIZE);
                // Find contiguous horizontal bands containing non-background pixels.
                let bg = crate::render::theme::BACKGROUND;
                let row_has_ink: Vec<bool> = (0..img.height())
                    .map(|y| {
                        (0..img.width()).any(|x| {
                            let p = img.get_pixel(x, y).0;
                            p[0] != bg.0 || p[1] != bg.1 || p[2] != bg.2
                        })
                    })
                    .collect();
                let mut bands = Vec::new();
                let mut start = None;
                for (y, &has) in row_has_ink.iter().enumerate() {
                    if has && start.is_none() {
                        start = Some(y);
                    } else if !has && let Some(s) = start.take() {
                        bands.push((s, y - 1));
                    }
                }
                if let Some(s) = start {
                    bands.push((s, img.height() as usize - 1));
                }
                assert!(
                    bands.len() >= 2,
                    "count={count}: expected separated headline and item bands, got {bands:?}"
                );
            }
        }
    }

    #[test]
    fn ci_overflow_and_external_pages_render_within_bounds() {
        let cfg = config();
        let mut snap = Snapshot::default();
        for i in 0..4u64 {
            snap.ci.running.push(crate::model::Pipeline {
                provider: if i % 2 == 0 { "woodpecker" } else { "gitea" }.into(),
                repo: format!("org/proj-{i}"),
                number: 100 + i,
                branch: "main".into(),
                steps: vec!["test".into()],
                started_at: if i == 3 { 0 } else { 1000 + i as i64 },
            });
        }
        // 4 running without queue: must render cleanly at DISPLAY_SIZE with 3 card rows (2 pipelines + footer).
        let img_no_q = render(Page::Ci, &snap, &cfg, 2000, (0, 1), true, &I18n::english());
        assert_eq!(img_no_q.dimensions(), asterctl_lcd::DISPLAY_SIZE);
        let body_panels = |img: &image::RgbImage| {
            panel_runs(img, 24, crate::render::theme::PANEL)
                .into_iter()
                .filter(|&(start, _)| start >= BODY_TOP as u32)
                .collect::<Vec<_>>()
        };
        let runs = body_panels(&img_no_q);
        assert_eq!(runs.len(), 3, "4 running jobs must fit inside 3 panel rows");

        // With queue as well: still 3 panel rows.
        snap.ci.queued = Some(5);
        snap.ci.oldest_queued_secs = Some(900);
        let img_q = render(Page::Ci, &snap, &cfg, 2000, (0, 1), true, &I18n::english());
        assert_eq!(body_panels(&img_q).len(), 3);

        // External page with 4 metrics -> group 0 has 3 cards, group 1 has 1 card.
        for i in 0..4 {
            snap.external.push(crate::model::ExternalMetric {
                source: "ups".into(),
                label: format!("Metric {i}"),
                value: format!("{i} %"),
            });
        }
        let ext0 = render(
            Page::External(0),
            &snap,
            &cfg,
            2000,
            (0, 1),
            true,
            &I18n::english(),
        );
        let ext1 = render(
            Page::External(1),
            &snap,
            &cfg,
            2000,
            (0, 1),
            true,
            &I18n::english(),
        );
        assert_eq!(body_panels(&ext0).len(), 3);
        assert_eq!(body_panels(&ext1).len(), 1);
    }

    #[test]
    fn title_flash_changes_far_fewer_pixels_than_full_flash() {
        let mut snap = Snapshot::default();
        snap.health.problems.push(Problem {
            class: ProblemClass::Outage,
            severity: Severity::Critical,
            subject: "db".into(),
            ..Problem::default()
        });
        let title_cfg =
            Config::parse("[display]\ndevice = \"/dev/ttyACM0\"\n[alarms]\nflash = \"title\"\n")
                .unwrap();
        let full_cfg =
            Config::parse("[display]\ndevice = \"/dev/ttyACM0\"\n[alarms]\nflash = \"full\"\n")
                .unwrap();

        let count_diff = |cfg: &Config| -> usize {
            let a = render_canvas(Page::Alarm, &snap, cfg, 0, (0, 1), true, &I18n::english());
            let b = render_canvas(Page::Alarm, &snap, cfg, 0, (0, 1), false, &I18n::english());
            a.rgba()
                .as_chunks::<4>()
                .0
                .iter()
                .zip(b.rgba().as_chunks::<4>().0.iter())
                .filter(|(pa, pb)| pa != pb)
                .count()
        };
        let title_diff = count_diff(&title_cfg);
        let full_diff = count_diff(&full_cfg);
        assert!(
            title_diff > 0 && title_diff * 5 < full_diff,
            "title={title_diff}, full={full_diff}"
        );
    }

    // ------------------------------------------------- pixel-perfect checks

    /// Rows of `panel`-colored pixels along a vertical scan line.
    fn panel_runs(img: &image::RgbImage, x: u32, panel: Rgb) -> Vec<(u32, u32)> {
        let mut runs = Vec::new();
        let mut start = None;
        for y in 0..img.height() {
            let px = img.get_pixel(x, y).0;
            let is_panel = (i32::from(px[0]) - i32::from(panel.0)).abs() < 12
                && (i32::from(px[1]) - i32::from(panel.1)).abs() < 12
                && (i32::from(px[2]) - i32::from(panel.2)).abs() < 12;
            if is_panel && start.is_none() {
                start = Some(y);
            } else if !is_panel && let Some(s) = start {
                runs.push((s, y - 1));
                start = None;
            }
        }
        if let Some(s) = start {
            runs.push((s, img.height() - 1));
        }
        runs.into_iter().filter(|(a, b)| b - a > 20).collect()
    }

    /// First and last row with ink (non-panel pixels) inside a card region.
    fn ink_span(img: &image::RgbImage, x0: u32, x1: u32, y0: u32, y1: u32) -> (u32, u32) {
        let panel = PANEL;
        let mut top = u32::MAX;
        let mut bottom = 0;
        for y in y0..=y1 {
            for x in x0..x1 {
                let px = img.get_pixel(x, y).0;
                let diff = (i32::from(px[0]) - i32::from(panel.0))
                    .abs()
                    .max((i32::from(px[1]) - i32::from(panel.1)).abs())
                    .max((i32::from(px[2]) - i32::from(panel.2)).abs());
                if diff > 60 {
                    top = top.min(y);
                    bottom = bottom.max(y);
                }
            }
        }
        (top, bottom)
    }

    fn assert_rows_symmetric(img: &image::RgbImage, scan_x: u32, ink_x0: u32, ink_x1: u32) {
        for (y0, y1) in panel_runs(img, scan_x, PANEL) {
            let (top, bottom) = ink_span(img, ink_x0, ink_x1, y0 + 2, y1 - 2);
            assert!(
                top != u32::MAX,
                "no ink in card {y0}..{y1} at scan {scan_x}"
            );
            let upper = top - y0;
            let lower = y1 - bottom;
            assert!(
                (upper as i32 - lower as i32).abs() <= 2,
                "card {y0}..{y1}: top pad {upper} != bottom pad {lower}"
            );
        }
    }

    #[test]
    fn problems_rows_are_pixel_symmetric() {
        let config = config();
        let mut snapshot: Snapshot =
            serde_json::from_str(include_str!("../../../fixtures/busy.json")).unwrap();
        snapshot.host.uptime_secs = Some(90);
        let img = render(
            Page::Problems,
            &snapshot,
            &config,
            0,
            (1, 10),
            true,
            &I18n::english(),
        );
        assert_rows_symmetric(&img, 30, MARGIN as u32 + 40, 900);
    }

    #[test]
    fn phase_rows_are_pixel_symmetric() {
        let config = config();
        let mut snapshot: Snapshot =
            serde_json::from_str(include_str!("../../../fixtures/boot.json")).unwrap();
        snapshot.host.uptime_secs = Some(47);
        let img = render(
            Page::Startup,
            &snapshot,
            &config,
            0,
            (0, 1),
            true,
            &I18n::english(),
        );
        assert_rows_symmetric(&img, 385, 395, 940);
    }

    #[test]
    fn home_meter_keeps_panel_padding() {
        let config = config();
        let snapshot: Snapshot =
            serde_json::from_str(include_str!("../../../fixtures/healthy.json")).unwrap();
        let img = render(
            Page::Home,
            &snapshot,
            &config,
            0,
            (0, 10),
            true,
            &I18n::english(),
        );
        // The tile grid is known: 2x2 below the status bar.
        let tile_h = (BODY_HEIGHT - GAP) / 2.0;
        let tiles = [
            (BODY_TOP as u32, (BODY_TOP + tile_h) as u32),
            (
                (BODY_TOP + tile_h + GAP) as u32,
                (BODY_TOP + 2.0 * tile_h + GAP) as u32,
            ),
        ];
        for (y0, y1) in tiles {
            // The meter track differs from the panel; find its last row.
            let track = TRACK;
            let mut meter_bottom = 0;
            for y in (y1 - 40)..=y1 {
                let px = img.get_pixel(150, y).0;
                let diff = (i32::from(px[0]) - i32::from(track.0))
                    .abs()
                    .max((i32::from(px[1]) - i32::from(track.1)).abs())
                    .max((i32::from(px[2]) - i32::from(track.2)).abs());
                if diff < 8 {
                    meter_bottom = meter_bottom.max(y);
                }
            }
            assert!(meter_bottom > 0, "no meter in tile {y0}..{y1}");
            let inset = y1 - meter_bottom;
            assert!(
                (inset as i32 - PAD as i32).abs() <= 1,
                "meter bottom inset {inset} != PAD {PAD}"
            );
        }
    }

    #[test]
    fn clock_applies_offset_and_wraps_midnight() {
        assert_eq!(status_bar::clock_text(86_399, 0), "23:59");
        assert_eq!(status_bar::clock_text(22 * 3600, 180), "01:00");
    }

    #[test]
    fn dataset_traffic_names_its_direction() {
        const MB: u64 = 1024 * 1024;
        let s = I18n::russian();
        assert_eq!(dashboard::read_write(&s, 76 * MB, 0), "чтение 76");
        assert_eq!(dashboard::read_write(&s, 10_000, 120 * MB), "запись 120");
        assert_eq!(
            dashboard::read_write(&s, 5 * MB, 3 * MB),
            "чтение 5, запись 3"
        );
        assert_eq!(
            dashboard::read_write(&I18n::english(), 76 * MB, 0),
            "read 76"
        );
    }

    #[test]
    fn units_split_from_formatted_sizes() {
        assert_eq!(I18n::russian().split_unit("68 ГБ"), ("68".to_owned(), "ГБ"));
        assert_eq!(
            I18n::russian().split_unit("6.8 ТБ"),
            ("6.8".to_owned(), "ТБ")
        );
        assert_eq!(
            I18n::english().split_unit("6.8 TB"),
            ("6.8".to_owned(), "TB")
        );
    }

    #[test]
    fn proxmox_pve_and_pbs_pages_render_within_bounds_and_respect_show_stopped() {
        use crate::model::proxmox::{
            Cluster, Guest, GuestKind, GuestState, Kind, Node, Proxmox, Resources, Storage, Task,
            TaskKind, TaskResult, Tasks,
        };

        let cfg = config();
        let body_panels = |img: &image::RgbImage| {
            panel_runs(img, 24, PANEL)
                .into_iter()
                .filter(|&(start, _)| start >= BODY_TOP as u32)
                .collect::<Vec<_>>()
        };

        let mut pve = Snapshot::default();
        pve.host.cpu_percent = Some(28.0);
        pve.host.load1 = Some(1.6);
        pve.host.mem_total = 64 << 30;
        pve.host.mem_available = 22 << 30;
        pve.proxmox = Some(Proxmox {
            kind: Kind::Pve,
            node: "pve1".into(),
            resources: Some(Resources {
                guests: vec![
                    Guest {
                        id: 101,
                        kind: GuestKind::Vm,
                        name: "home-assistant".into(),
                        node: "pve1".into(),
                        state: GuestState::Running,
                        cpu_percent: Some(24.0),
                        mem_used: Some(3 << 30),
                        mem_total: Some(8 << 30),
                    },
                    Guest {
                        id: 102,
                        kind: GuestKind::Lxc,
                        name: "jellyfin".into(),
                        node: "pve1".into(),
                        state: GuestState::Paused,
                        cpu_percent: None,
                        mem_used: Some(2 << 30),
                        mem_total: Some(4 << 30),
                    },
                    Guest {
                        id: 103,
                        kind: GuestKind::Vm,
                        name: "stopped-vm".into(),
                        node: "pve1".into(),
                        state: GuestState::Stopped,
                        ..Guest::default()
                    },
                    Guest {
                        id: 104,
                        kind: GuestKind::Vm,
                        name: "migrating-vm".into(),
                        node: "pve1".into(),
                        state: GuestState::Migrating,
                        cpu_percent: Some(10.0),
                        mem_used: Some(4 << 30),
                        mem_total: Some(8 << 30),
                    },
                ],
                storage: (0..5)
                    .map(|idx| Storage {
                        name: format!("store-{idx}"),
                        node: "pve1".into(),
                        backend: "zfspool".into(),
                        available: Some(idx != 4),
                        used: Some((idx + 1) * (100 << 30)),
                        total: Some(1000 << 30),
                    })
                    .collect(),
            }),
            tasks: Some(Tasks {
                active: vec![Task {
                    kind: TaskKind::Backup,
                    target: "vm/101".into(),
                    started_at: 1800,
                    ..Task::default()
                }],
                recent: vec![
                    Task {
                        kind: TaskKind::Verify,
                        target: "main".into(),
                        started_at: 100,
                        ended_at: Some(200),
                        result: Some(TaskResult::Ok),
                        ..Task::default()
                    },
                    Task {
                        kind: TaskKind::Sync,
                        target: "offsite".into(),
                        started_at: 200,
                        ended_at: Some(300),
                        result: Some(TaskResult::Warning),
                        ..Task::default()
                    },
                    Task {
                        kind: TaskKind::Prune,
                        target: "main".into(),
                        started_at: 300,
                        ended_at: Some(400),
                        result: Some(TaskResult::Error),
                        ..Task::default()
                    },
                    Task {
                        kind: TaskKind::Gc,
                        target: "main".into(),
                        started_at: 400,
                        ended_at: Some(500),
                        result: Some(TaskResult::Ok),
                        ..Task::default()
                    },
                ],
            }),
            cluster: Some(Cluster {
                name: "prod".into(),
                quorate: Some(true),
                nodes: (1..=3)
                    .map(|idx| Node {
                        name: format!("pve{idx}"),
                        online: Some(idx != 3),
                    })
                    .collect(),
            }),
        });

        // All 16 pages render at DISPLAY_SIZE via render_all with default config.
        let rendered = crate::render::render_all(&pve, &cfg, 2000, &I18n::english());
        assert_eq!(rendered.len(), Page::ALL.len());
        for (page, frame) in &rendered {
            assert_eq!(
                frame.dimensions(),
                asterctl_lcd::DISPLAY_SIZE,
                "page {}",
                page.slug()
            );
        }

        // Default config excludes Stopped guest -> 3 cards; show_stopped=true -> 4 cards.
        let guests_default = render(
            Page::PveGuests,
            &pve,
            &cfg,
            2000,
            (0, 1),
            false,
            &I18n::english(),
        );
        assert_eq!(body_panels(&guests_default).len(), 3);

        let show_stopped_cfg = Config::parse(
            "[display]\ndevice = \"/dev/ttyS0\"\n\
             [proxmox]\nkind = \"pve\"\nnode = \"pve1\"\n\
             url = \"https://pve.example:8006\"\ntoken_file = \"/run/token\"\n\
             show_stopped = true\n",
        )
        .unwrap();
        let guests_all = render(
            Page::PveGuests,
            &pve,
            &show_stopped_cfg,
            2000,
            (0, 1),
            false,
            &I18n::english(),
        );
        assert_eq!(body_panels(&guests_all).len(), 4);

        // 5 storages fit in 4 rows (3 + overflow); 5 tasks fit in 4 rows (3 + overflow).
        let storage_img = render(
            Page::ProxmoxStorage,
            &pve,
            &cfg,
            2000,
            (0, 1),
            false,
            &I18n::english(),
        );
        assert_eq!(body_panels(&storage_img).len(), 4);
        let tasks_img = render(
            Page::ProxmoxTasks,
            &pve,
            &cfg,
            2000,
            (0, 1),
            false,
            &I18n::english(),
        );
        assert_eq!(body_panels(&tasks_img).len(), 4);

        // Localization produces distinct output for Russian vs English.
        let tasks_ru = render(
            Page::ProxmoxTasks,
            &pve,
            &cfg,
            2000,
            (0, 1),
            false,
            &I18n::russian(),
        );
        assert_ne!(tasks_img.as_raw(), tasks_ru.as_raw());

        // PBS main storage page with 1 datastore renders 1 rich card.
        let pbs = Snapshot {
            proxmox: Some(Proxmox {
                kind: Kind::Pbs,
                node: "localhost".into(),
                resources: Some(Resources {
                    guests: Vec::new(),
                    storage: vec![Storage {
                        name: "backups".into(),
                        node: "localhost".into(),
                        backend: "pbs".into(),
                        available: Some(true),
                        used: Some(4 << 40),
                        total: Some(10 << 40),
                    }],
                }),
                tasks: None,
                cluster: None,
            }),
            ..Snapshot::default()
        };
        let pbs_storage = render(
            Page::ProxmoxStorage,
            &pbs,
            &cfg,
            2000,
            (0, 1),
            false,
            &I18n::english(),
        );
        assert_eq!(pbs_storage.dimensions(), asterctl_lcd::DISPLAY_SIZE);
        assert_eq!(body_panels(&pbs_storage).len(), 1);
    }

    #[test]
    fn all_24_locales_define_proxmox_strings_and_details() {
        const LOCALES: [&str; 24] = [
            "ab", "ady", "av", "az", "ce", "de", "en", "es", "fr", "hy", "inh", "ka", "kbd", "ko",
            "krc", "kum", "lez", "nog", "os", "pl", "ru", "tr", "uk", "zh",
        ];
        const PROXMOX_KEYS: [&str; 32] = [
            "proxmox.vm",
            "proxmox.lxc",
            "proxmox.guests",
            "proxmox.storage",
            "proxmox.datastores",
            "proxmox.tasks",
            "proxmox.cluster",
            "proxmox.running",
            "proxmox.stopped",
            "proxmox.paused",
            "proxmox.migrating",
            "proxmox.unknown",
            "proxmox.online",
            "proxmox.offline",
            "proxmox.quorate",
            "proxmox.no_quorum",
            "proxmox.quorum_unknown",
            "proxmox.task_backup",
            "proxmox.task_verify",
            "proxmox.task_sync",
            "proxmox.task_prune",
            "proxmox.task_gc",
            "proxmox.task_migration",
            "proxmox.task_restore",
            "proxmox.task_snapshot",
            "proxmox.task_other",
            "proxmox.active",
            "proxmox.result_ok",
            "proxmox.result_warning",
            "proxmox.result_error",
            "proxmox.more",
            "proxmox.no_pve",
        ];
        const DETAIL_KEYS: [&str; 10] = [
            "guest stopped",
            "guest missing",
            "storage offline",
            "storage full",
            "quorum lost",
            "node offline",
            "backup overdue",
            "task failed",
            "task warning",
            "guest unknown",
        ];

        let check_glyphs = |lang: &str, key: &str, text: &str| {
            for weight in [
                crate::render::canvas::Weight::Medium,
                crate::render::canvas::Weight::Bold,
            ] {
                for ch in text.chars() {
                    assert!(
                        crate::render::canvas::has_glyph(weight, ch),
                        "{lang} {key}: missing glyph {ch:?} ({weight:?}) in {text:?}"
                    );
                }
            }
        };

        for lang in LOCALES {
            let cfg = Config::parse(&format!(
                "[display]\ndevice = \"/dev/ttyS0\"\nlanguage = \"{lang}\"\n"
            ))
            .unwrap();
            let strings = I18n::load(&cfg).unwrap();
            for key in PROXMOX_KEYS.into_iter().chain([
                "proxmox.no_guests",
                "proxmox.no_storage",
                "proxmox.no_tasks",
                "proxmox.no_cluster",
                "proxmox.no_data",
            ]) {
                let value = strings.t(key);
                assert_ne!(value, key, "{lang} missing {key}");
                assert!(!value.trim().is_empty(), "{lang} empty {key}");
                check_glyphs(lang, key, value);
            }
            for key in DETAIL_KEYS {
                let value = strings.detail(key);
                assert!(!value.trim().is_empty(), "{lang} empty detail {key}");
                if lang != "en" {
                    assert_ne!(value, key, "{lang} missing localized detail {key:?}");
                }
                check_glyphs(lang, key, &value);
            }
        }
    }
}
