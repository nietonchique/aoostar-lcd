//! Full-screen takeover pages: blinking alarm, boot startup and power
//! transition (shutdown / reboot).

use image::RgbImage;

use crate::collect::systemd::Target;
use crate::config::AlarmFlash;
use crate::render::canvas::{Align, Area, Canvas, Style, Weight, fit};
use crate::render::i18n::I18n;
use crate::render::theme::{
    ALARM_RED, AMBER, BACKGROUND, BLUE, DETAIL, GREEN, LABEL, MIN_SIZE, MUTED, RED, Rgb, TEXT,
    TITLE, TRACK, VALUE_L, stopwatch,
};
use crate::shutdown::Progress;

use super::{
    GAP, HEIGHT, MARGIN, PAD, Tile, View, WIDTH, cap_center_baseline, card, center_baseline,
};

/// Full-screen alarm takeover: one big headline and every broken thing.
pub(super) fn alarm(view: &View<'_>) -> Canvas {
    let items = crate::render::alarms(view.snapshot, view.strings, view.config);
    let (background, title_color, list_color) = match view.config.alarms.flash {
        AlarmFlash::Full => {
            if view.flash {
                (ALARM_RED, TEXT, TEXT)
            } else {
                (BACKGROUND, RED, RED)
            }
        }
        AlarmFlash::Title => {
            if view.flash {
                (BACKGROUND, RED, TEXT)
            } else {
                (BACKGROUND, TEXT, TEXT)
            }
        }
        AlarmFlash::Off => (BACKGROUND, RED, TEXT),
    };
    let mut canvas = Canvas::new(WIDTH as u32, HEIGHT as u32, background);
    let gap_title = 24.0;
    let gap_item = 24.0;
    let inner = WIDTH - 2.0 * PAD;

    match items.as_slice() {
        [] => {
            let title = Style::new(112.0, Weight::Bold, title_color);
            canvas.text(
                WIDTH / 2.0,
                cap_center_baseline(0.0, HEIGHT, title),
                Align::Center,
                title,
                view.strings.t("alarm.title"),
            );
        }
        [only] => {
            let title = Style::new(112.0, Weight::Bold, title_color);
            let what = Style::new(100.0, Weight::Bold, list_color);
            let why = Style::new(72.0, Weight::Bold, list_color);
            let block = Canvas::cap_height(title)
                + gap_title
                + Canvas::cap_height(what)
                + gap_item
                + Canvas::cap_height(why);
            let top = (HEIGHT - block) / 2.0;
            let title_baseline = top + Canvas::cap_height(title);
            canvas.text(
                WIDTH / 2.0,
                title_baseline,
                Align::Center,
                title,
                view.strings.t("alarm.title"),
            );
            let what_baseline = title_baseline + gap_title + Canvas::cap_height(what);
            canvas.text_fit(
                WIDTH / 2.0,
                what_baseline,
                Align::Center,
                what,
                inner,
                &only.what,
            );
            canvas.text_fit(
                WIDTH / 2.0,
                what_baseline + gap_item + Canvas::cap_height(why),
                Align::Center,
                why,
                inner,
                &only.why,
            );
        }
        many => {
            let title = Style::new(92.0, Weight::Bold, title_color);
            let title_baseline = MARGIN + 8.0 + Canvas::cap_height(title);
            canvas.text(
                WIDTH / 2.0,
                title_baseline,
                Align::Center,
                title,
                view.strings.t("alarm.title"),
            );

            let grid_top = title_baseline + gap_title;
            let area_height = (HEIGHT - MARGIN - grid_top).max(40.0);
            let columns = if many.len() <= 3 {
                1
            } else if many.len() <= 8 {
                2
            } else {
                3
            };
            let max_rows = 4;
            let slots = columns * max_rows;
            let mut lines: Vec<String> = many
                .iter()
                .map(|item| format!("{}: {}", item.what, item.why))
                .collect();
            if lines.len() > slots {
                let hidden = lines.len() - (slots - 1);
                lines.truncate(slots - 1);
                lines.push(view.strings.tf("alarm.more", &[("n", &hidden.to_string())]));
            }
            let row_count = lines.len().div_ceil(columns);
            let cell_height = area_height / row_count as f32;
            let cell_width = (WIDTH - 2.0 * PAD) / columns as f32;
            let start = (cell_height * 0.68).clamp(MIN_SIZE, 64.0);
            let size = lines
                .iter()
                .map(|line| {
                    fit(
                        Style::new(start, Weight::Bold, list_color),
                        MIN_SIZE,
                        cell_width - 16.0,
                        line,
                    )
                    .0
                    .size
                })
                .fold(start, f32::min);
            let style = Style::new(size, Weight::Bold, list_color);
            for (index, line) in lines.iter().enumerate() {
                let column = index / row_count;
                let row = index % row_count;
                let x = PAD + column as f32 * cell_width;
                let baseline =
                    cap_center_baseline(grid_top + row as f32 * cell_height, cell_height, style);
                canvas.text_fit(x, baseline, Align::Left, style, cell_width - 16.0, line);
            }
        }
    }
    canvas
}

// ------------------------------------------------- boot and power transitions

/// Headline panel of the boot and shutdown pages.
struct PhaseHead<'a> {
    title: &'a str,
    accent: Rgb,
    big: String,
    big_label: String,
    /// 0..=1 meter under the big value, when the total is known.
    progress: Option<f32>,
    details: Vec<String>,
}

/// One row of the service list.
struct PhaseRow {
    text: String,
    color: Rgb,
}

/// Shared layout: headline panel on the left, the interesting services on
/// the right. No status bar — the phase owns the whole screen.
fn phase_frame(
    canvas: &mut Canvas,
    head: &PhaseHead<'_>,
    rows: &[PhaseRow],
    strings: &I18n,
    empty: &str,
) {
    const MAX_ROWS: usize = 6;
    let top = MARGIN;
    let height = HEIGHT - 2.0 * MARGIN;
    let panel_w = 356.0;
    Tile {
        x: MARGIN,
        y: top,
        w: panel_w,
        h: height,
    }
    .panel(canvas);
    let x = MARGIN + PAD;
    let title_style = Style::new(54.0, Weight::Bold, head.accent);
    let title_baseline = top + 24.0 + Canvas::cap_height(title_style);
    canvas.text_fit(
        x,
        title_baseline,
        Align::Left,
        title_style,
        panel_w - 2.0 * PAD,
        head.title,
    );
    let (fitted, big) = fit(VALUE_L, 44.0, panel_w - 2.0 * PAD, &head.big);
    let big_baseline = title_baseline + 34.0 + Canvas::cap_height(VALUE_L);
    canvas.text(x - 3.0, big_baseline, Align::Left, fitted, &big);
    let label_baseline = big_baseline + 18.0 + Canvas::cap_height(LABEL);
    canvas.text_fit(
        x,
        label_baseline,
        Align::Left,
        LABEL,
        panel_w - 2.0 * PAD,
        &head.big_label,
    );
    if let Some(progress) = head.progress {
        canvas.meter(
            Area::new(x, label_baseline + 16.0, panel_w - 2.0 * PAD, 12.0),
            progress,
            head.accent,
            TRACK,
        );
    }
    // Clear the meter (16 px below the label + 12 px bar) with an 18 px
    // visual gap before the first detail line; two lines fit the panel.
    let detail_style = DETAIL.color(TEXT).size(40.0);
    let mut baseline = label_baseline + 46.0 + Canvas::cap_height(detail_style);
    for detail in head.details.iter().take(2) {
        canvas.text_fit(
            x,
            baseline,
            Align::Left,
            detail_style,
            panel_w - 2.0 * PAD,
            detail,
        );
        baseline += Canvas::cap_height(detail_style) + 16.0;
    }

    let list_x = MARGIN + panel_w + GAP;
    let list_w = WIDTH - MARGIN - list_x;
    if rows.is_empty() {
        let style = TITLE.color(MUTED);
        canvas.text_fit(
            list_x + list_w / 2.0,
            cap_center_baseline(top, height, style),
            Align::Center,
            style,
            list_w,
            empty,
        );
        return;
    }
    let overflow = rows.len() > MAX_ROWS;
    let shown = if overflow { MAX_ROWS - 1 } else { rows.len() };
    // With overflow the last slot belongs to the "and N more" row.
    let slots = if overflow { MAX_ROWS } else { shown };
    let row_h = (height - GAP * (slots as f32 - 1.0)) / slots as f32;
    let size = (row_h * 0.55).clamp(MIN_SIZE, 46.0);
    for (row, item) in rows.iter().take(shown).enumerate() {
        let y = top + row as f32 * (row_h + GAP);
        card(canvas, list_x, y, list_w, row_h, None);
        let style = TITLE.size(size).color(item.color);
        canvas.text_fit(
            list_x + PAD,
            center_baseline(y, row_h, style, &item.text),
            Align::Left,
            style,
            list_w - 2.0 * PAD,
            &item.text,
        );
    }
    if overflow {
        let y = top + shown as f32 * (row_h + GAP);
        card(canvas, list_x, y, list_w, row_h, None);
        let style = TITLE.size(size).color(MUTED);
        let more = strings.tf("alarm.more", &[("n", &(rows.len() - shown).to_string())]);
        canvas.text(
            list_x + PAD,
            center_baseline(y, row_h, style, &more),
            Align::Left,
            style,
            &more,
        );
    }
}

/// Boot page: the watched services that are not up yet.
pub(super) fn startup(view: &View<'_>) -> Canvas {
    let strings = view.strings;
    let pending = crate::render::startup_pending(view.snapshot);
    let total = view.snapshot.services.len();
    let up = total - pending.len();
    let head = PhaseHead {
        title: strings.t("phase.startup"),
        accent: BLUE,
        big: format!("{up} / {total}"),
        big_label: strings.tn("plurals.services_up", up as u64),
        progress: (total > 0).then_some(up as f32 / total as f32),
        details: vec![view.snapshot.host.uptime_secs.map_or_else(
            || format!("{} --", strings.t("phase.uptime")),
            |uptime| format!("{} {}", strings.t("phase.uptime"), stopwatch(uptime as i64)),
        )],
    };
    let rows: Vec<PhaseRow> = pending
        .iter()
        .map(|subject| PhaseRow {
            text: (*subject).to_owned(),
            color: TEXT,
        })
        .collect();
    let mut canvas = Canvas::new(WIDTH as u32, HEIGHT as u32, BACKGROUND);
    phase_frame(
        &mut canvas,
        &head,
        &rows,
        strings,
        strings.t("phase.all_up"),
    );
    canvas
}

/// Shutdown/reboot page, driven by `ExecStopPost` while systemd stops units.
/// Failed watched services first in red, then the ones still stopping in
/// amber; green headline once every watched service is down.
pub fn shutdown_page(
    target: Target,
    strings: &I18n,
    progress: &Progress,
    have_state: bool,
    containers: Option<u32>,
    elapsed_secs: u64,
    done: bool,
) -> RgbImage {
    let mut rows: Vec<PhaseRow> = progress
        .failed
        .iter()
        .map(|subject| PhaseRow {
            text: strings.subject(subject).to_owned(),
            color: RED,
        })
        .collect();
    rows.extend(progress.pending.iter().map(|subject| PhaseRow {
        text: subject.clone(),
        color: AMBER,
    }));
    let head = PhaseHead {
        title: strings.target_title(target),
        accent: if done { GREEN } else { AMBER },
        big: if have_state {
            format!("{} / {}", progress.stopped, progress.total)
        } else {
            "--".to_owned()
        },
        big_label: strings.tn("plurals.services_stopped", progress.stopped as u64),
        progress: (have_state && progress.total > 0)
            .then_some(progress.stopped as f32 / progress.total as f32),
        details: {
            let mut details = vec![format!(
                "{} {}",
                strings.t("phase.elapsed"),
                stopwatch(elapsed_secs as i64)
            )];
            if let Some(containers) = containers {
                details.push(strings.tn("plurals.containers", u64::from(containers)));
            }
            details
        },
    };
    let mut canvas = Canvas::new(WIDTH as u32, HEIGHT as u32, BACKGROUND);
    let empty = if done {
        strings.t("phase.all_stopped")
    } else {
        strings.t("phase.status_unavailable")
    };
    phase_frame(&mut canvas, &head, &rows, strings, empty);
    canvas.into_rgb()
}
