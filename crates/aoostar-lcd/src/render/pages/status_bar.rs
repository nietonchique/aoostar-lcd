//! Top status bar: overall host state, activity chips, page dots and clock.

use crate::config::Tone;
use crate::model::{Problem, Severity, SourceState};
use crate::render::canvas::{Align, Canvas, fit};
use crate::render::i18n::I18n;
use crate::render::theme::{
    AMBER, BACKGROUND, BAR_CRIT, BAR_MAINT, BAR_OK, BAR_WARN, BLUE, DETAIL, DIM, GREEN, GREY,
    MIN_SIZE, MUTED, Rgb, TEXT, TITLE, tone_color,
};

use super::{BAR_HEIGHT, PAD, View, WIDTH, cap_center_baseline};

struct Chip {
    text: String,
    color: Rgb,
}

pub(super) fn draw(canvas: &mut Canvas, view: &View<'_>, (index, count): (usize, usize)) {
    let strings = view.strings;
    let health = &view.snapshot.health;
    let active: Vec<&Problem> = health.active_outages().collect();
    let maintenance: Vec<&Problem> = health
        .outages()
        .filter(|problem| problem.severity == Severity::Maintenance)
        .collect();

    let (background, dot, text_color, text) = if !active.is_empty() {
        let critical = active
            .iter()
            .any(|problem| problem.severity == Severity::Critical);
        let names = subjects(strings, &active);
        if critical {
            (
                BAR_CRIT,
                TEXT,
                TEXT,
                format!("{}: {names}", strings.t("status.down")),
            )
        } else {
            (
                BAR_WARN,
                AMBER,
                AMBER,
                format!("{}: {names}", strings.t("status.problem")),
            )
        }
    } else if !maintenance.is_empty() {
        (
            BAR_MAINT,
            GREY,
            TEXT,
            format!(
                "{}: {}",
                strings.t("status.maintenance"),
                subjects(strings, &maintenance)
            ),
        )
    } else {
        (
            BAR_OK,
            GREEN,
            GREEN,
            strings.t("status.all_running").to_owned(),
        )
    };
    canvas.rect(0.0, 0.0, WIDTH, BAR_HEIGHT, background);

    // Right side, from the edge inwards: clock, page dots, chips.
    let clock_style = TITLE.color(if background == BAR_CRIT { TEXT } else { MUTED });
    let clock = clock_text(view.now, view.config.display.clock_utc_offset_minutes);
    let baseline = cap_center_baseline(0.0, BAR_HEIGHT, clock_style);
    let clock_width = canvas.text(WIDTH - PAD, baseline, Align::Right, clock_style, &clock);
    let mut right = WIDTH - PAD - clock_width - 22.0;

    if count > 1 {
        let step = if count > 10 { 15.0 } else { 20.0 };
        let first = right - step * (count as f32 - 1.0) - 6.0;
        for dot_index in 0..count {
            let x = first + step * dot_index as f32;
            let (radius, color) = if dot_index == index {
                (7.0, TEXT)
            } else {
                (5.0, DIM)
            };
            canvas.circle(x, BAR_HEIGHT / 2.0, radius, color);
        }
        right = first - 26.0;
    }

    // During a critical outage the names of what is down need all the room.
    let chips = if background == BAR_CRIT {
        Vec::new()
    } else {
        chips(view)
    };
    for chip in chips.iter().rev() {
        let style = DETAIL.color(chip.color).size(38.0);
        let width = Canvas::measure(style, &chip.text) + 28.0;
        let left = right - width;
        if left < 360.0 {
            break;
        }
        canvas.rounded_rect(left, 12.0, width, BAR_HEIGHT - 24.0, 10.0, BACKGROUND);
        let chip_baseline = cap_center_baseline(0.0, BAR_HEIGHT, style);
        canvas.text(left + 14.0, chip_baseline, Align::Left, style, &chip.text);
        right = left - 10.0;
    }

    canvas.circle(PAD + 12.0, BAR_HEIGHT / 2.0, 12.0, dot);
    let style = TITLE.color(text_color);
    let left = PAD + 36.0;
    let (fitted, label) = fit(style, MIN_SIZE, right - left - 8.0, &text);
    let text_baseline = cap_center_baseline(0.0, BAR_HEIGHT, fitted);
    canvas.text(left, text_baseline, Align::Left, fitted, &label);
}

fn subjects(strings: &I18n, problems: &[&Problem]) -> String {
    let mut names: Vec<&str> = Vec::new();
    for problem in problems {
        let subject = strings.subject(&problem.subject);
        if !names.contains(&subject) {
            names.push(subject);
        }
    }
    names.join(", ")
}

fn chips(view: &View<'_>) -> Vec<Chip> {
    let strings = view.strings;
    let mut chips = Vec::new();
    let snapshot = view.snapshot;
    let alerts = snapshot.health.alerts().count();
    if alerts > 0 {
        chips.push(Chip {
            text: format!("{} {alerts}", strings.t("status.alerts")),
            color: AMBER,
        });
    }
    if let SourceState::Unavailable(_) = snapshot.health.alerts {
        chips.push(Chip {
            text: strings.t("status.alerts_unknown").to_owned(),
            color: AMBER,
        });
    }
    if let Some(longest) = view.longest_pipeline_secs() {
        chips.push(Chip {
            text: format!(
                "CI {} · {}",
                snapshot.ci.running.len(),
                strings.stopwatch_short(longest)
            ),
            color: match view.ci_tone(longest) {
                Tone::Normal => BLUE,
                tone => tone_color(tone),
            },
        });
    }
    if let Some((kind, count, longest)) = view.active_proxmox_tasks() {
        let text = match longest {
            Some(secs) => format!(
                "{} {count} · {}",
                kind.as_str(),
                strings.stopwatch_short(secs)
            ),
            None => format!("{} {count}", kind.as_str()),
        };
        chips.push(Chip { text, color: BLUE });
    }
    if crate::render::hdd_relevant(snapshot, view.config) {
        chips.push(Chip {
            text: format!("HDD {:.0}%", snapshot.hdd_busy_max()),
            color: tone_color(
                view.config
                    .thresholds
                    .hdd_busy_percent
                    .classify(snapshot.hdd_busy_max())
                    .max_warning(),
            ),
        });
    }
    chips
}

pub(super) fn clock_text(now: i64, offset_minutes: i32) -> String {
    let local = now + i64::from(offset_minutes) * 60;
    let minutes_of_day = local.rem_euclid(86_400) / 60;
    format!("{:02}:{:02}", minutes_of_day / 60, minutes_of_day % 60)
}
