//! Normal rotating dashboard pages: home, problems, CI, HDD, ZFS, temps,
//! load and space.

use crate::config::{Level, Tone};
use crate::model::{DiskKind, Problem, ProblemClass, ScanKind, Severity};
use crate::render::canvas::{Align, Area, Canvas, fit};
use crate::render::i18n::I18n;
use crate::render::theme::{
    AMBER, DETAIL, GREEN, GREY, LABEL, MIN_SIZE, MUTED, RED, Rgb, TEXT, TITLE, TRACK, VALUE_L,
    VALUE_M, megabytes, percent, stopwatch, temperature, tone_color, tone_fill,
};

use super::{
    BODY_HEIGHT, BODY_TOP, GAP, HEADER_INSET, HEIGHT, Headline, MARGIN, PAD, RIGHT_EDGE, Tile,
    View, WIDTH, cap_center_baseline, card, center_baseline, center_baseline_pair, empty_message,
    headline, row_panel, rows, two_line_baselines,
};

pub(super) fn home(canvas: &mut Canvas, view: &View<'_>) {
    let strings = view.strings;
    let snapshot = view.snapshot;
    let host = &snapshot.host;
    let thresholds = &view.config.thresholds;
    let tiles = Tile::grid(2, 2, BODY_TOP, BODY_HEIGHT);

    let cpu_load = host.cpu_percent;
    headline(
        canvas,
        &tiles[0],
        &Headline {
            label: "CPU".to_owned(),
            value: temperature(host.cpu_temp_c),
            unit: "",
            tone: thresholds.cpu_temp_c.classify_opt(host.cpu_temp_c),
            lines: [
                format!("{} {}", strings.t("home.load"), percent(cpu_load)),
                host.load1
                    .map_or_else(String::new, |load| format!("LA {load:.1}")),
            ],
            meter: cpu_load.map(|load| (load / 100.0, Level(85.0, 95.0).classify(load))),
        },
    );

    let used = view.memory_used_percent();
    let (free_value, free_unit) = strings.split_unit(&strings.bytes(host.mem_available));
    let swap = if host.swap_used > 64 * 1024 * 1024 {
        format!("swap {}", strings.bytes(host.swap_used))
    } else {
        String::new()
    };
    headline(
        canvas,
        &tiles[1],
        &Headline {
            label: strings.t("home.free_ram").to_owned(),
            value: if host.mem_total > 0 {
                free_value
            } else {
                "--".to_owned()
            },
            unit: if host.mem_total > 0 { free_unit } else { "" },
            tone: thresholds.memory_used_percent.classify_opt(used),
            lines: [
                format!("{} {}", strings.t("home.of"), strings.bytes(host.mem_total)),
                swap,
            ],
            meter: used.map(|used| (used / 100.0, thresholds.memory_used_percent.classify(used))),
        },
    );

    let gpu = host.gpu.as_ref();
    let gpu_temp = gpu.and_then(|gpu| gpu.temp_c);
    let gpu_util = gpu.and_then(|gpu| gpu.util_percent);
    let vram = gpu.and_then(|gpu| match (gpu.mem_used_mib, gpu.mem_total_mib) {
        (Some(used), Some(total)) if total > 0 => Some(used as f32 * 100.0 / total as f32),
        _ => None,
    });
    headline(
        canvas,
        &tiles[2],
        &Headline {
            label: "GPU".to_owned(),
            value: temperature(gpu_temp),
            unit: "",
            tone: thresholds.gpu_temp_c.classify_opt(gpu_temp),
            lines: [
                match (gpu_util, gpu.and_then(|gpu| gpu.power_w)) {
                    (Some(util), Some(power)) => {
                        format!("{util:.0}% · {power:.0} {}", strings.t("units.watt"))
                    }
                    (Some(util), None) => {
                        format!("{} {util:.0}%", strings.t("home.load"))
                    }
                    _ => String::new(),
                },
                vram.map_or_else(String::new, |vram| format!("VRAM {vram:.0}%")),
            ],
            meter: gpu_util.map(|util| (util / 100.0, Tone::Normal)),
        },
    );

    let busy = snapshot.hdd_busy_max();
    let has_hdd = snapshot.disks.iter().any(|disk| disk.kind == DiskKind::Hdd);
    let busy_tone = thresholds.hdd_busy_percent.classify(busy).max_warning();
    let hdd_busy = busy >= thresholds.hdd_busy_percent.0;
    let (read, write) = snapshot
        .disks
        .iter()
        .filter(|disk| disk.kind == DiskKind::Hdd)
        .fold((0_u64, 0_u64), |(read, write), disk| {
            (
                read.saturating_add(disk.read_bps),
                write.saturating_add(disk.write_bps),
            )
        });
    // Busy: say plainly how much is read and how much is written.
    let lines = if hdd_busy {
        [
            format!("{} {}", strings.t("home.read"), megabytes(read)),
            format!("{} {}", strings.t("home.write"), megabytes(write)),
        ]
    } else {
        let second = match snapshot.pools.iter().find_map(|pool| pool.scan.as_ref()) {
            Some(scan) if scan.paused => {
                format!("{} {}", scan_name(scan.kind), strings.t("home.paused"))
            }
            Some(scan) => format!("{} {:.0}%", scan_name(scan.kind), scan.percent),
            None if snapshot.hdd_self_test_running() => strings.t("home.smart_test").to_owned(),
            None => view.hdd_temp_max().map_or_else(String::new, |temp| {
                format!("{} {}", strings.t("home.max"), temperature(Some(temp)))
            }),
        };
        [strings.t("home.idle").to_owned(), second]
    };
    headline(
        canvas,
        &tiles[3],
        &Headline {
            label: if hdd_busy {
                format!("HDD, {}", strings.t("units.rate"))
            } else {
                "HDD".to_owned()
            },
            value: if has_hdd {
                format!("{busy:.0}%")
            } else {
                "--".to_owned()
            },
            unit: "",
            tone: busy_tone,
            lines,
            meter: has_hdd.then_some((busy / 100.0, busy_tone)),
        },
    );
}

/// `read 76`, `write 120` or `read 5, write 3` (MB/s, unit added by the caller).
pub(super) fn read_write(strings: &I18n, read_bps: u64, write_bps: u64) -> String {
    let read = megabytes(read_bps);
    let write = megabytes(write_bps);
    let read_line = format!("{} {read}", strings.t("home.read"));
    let write_line = format!("{} {write}", strings.t("home.write"));
    match (read.as_str(), write.as_str()) {
        (_, "0") => read_line,
        ("0", _) => write_line,
        _ => format!("{read_line}, {write_line}"),
    }
}

const fn scan_name(kind: ScanKind) -> &'static str {
    match kind {
        ScanKind::Scrub => "scrub",
        ScanKind::Resilver => "resilver",
    }
}

const fn severity_color(problem: &Problem) -> Rgb {
    match (problem.class, problem.severity) {
        (_, Severity::Maintenance) => GREY,
        (ProblemClass::Outage, Severity::Critical) => RED,
        _ => AMBER,
    }
}

pub(super) fn problems(canvas: &mut Canvas, view: &View<'_>) {
    const ROWS: usize = 3;
    let strings = view.strings;
    let list = &view.snapshot.health.problems;
    if list.is_empty() {
        empty_message(canvas, strings.t("problems.none"));
        return;
    }
    let row_height = (BODY_HEIGHT - GAP * (ROWS as f32 - 1.0)) / ROWS as f32;
    let overflow = list.len() > ROWS;
    let shown = if overflow { ROWS - 1 } else { list.len() };
    for (row, problem) in list.iter().take(shown).enumerate() {
        let y = BODY_TOP + row as f32 * (row_height + GAP);
        card(
            canvas,
            MARGIN,
            y,
            WIDTH - 2.0 * MARGIN,
            row_height,
            Some(severity_color(problem)),
        );

        let age_style = LABEL.color(TEXT);
        let subject = strings.subject(&problem.subject);
        let detail_text = strings.detail(&problem.detail);
        let (title_baseline, detail_baseline) =
            two_line_baselines(y, row_height, TITLE, subject, DETAIL, &detail_text, 12.0);
        let age_width = problem.since.map_or(0.0, |since| {
            canvas.text(
                RIGHT_EDGE,
                title_baseline,
                Align::Right,
                age_style,
                &strings.age(view.now - since),
            )
        });
        let left = MARGIN + 34.0;
        let title_style = TITLE.color(match problem.class {
            ProblemClass::Outage if problem.severity == Severity::Critical => RED,
            _ => TEXT,
        });
        canvas.text_fit(
            left,
            title_baseline,
            Align::Left,
            title_style,
            RIGHT_EDGE - age_width - 24.0 - left,
            subject,
        );
        let count = if problem.count > 1 {
            canvas.text(
                RIGHT_EDGE,
                detail_baseline,
                Align::Right,
                DETAIL,
                &format!("×{}", problem.count),
            ) + 20.0
        } else {
            0.0
        };
        canvas.text_fit(
            left,
            detail_baseline,
            Align::Left,
            DETAIL,
            RIGHT_EDGE - count - left,
            &detail_text,
        );
    }

    if overflow {
        let rest = &list[shown..];
        let y = BODY_TOP + shown as f32 * (row_height + GAP);
        let worst = rest
            .iter()
            .map(severity_color)
            .find(|color| *color == RED)
            .unwrap_or(AMBER);
        card(
            canvas,
            MARGIN,
            y,
            WIDTH - 2.0 * MARGIN,
            row_height,
            Some(worst),
        );
        let left = MARGIN + 34.0;
        let total: u32 = rest.iter().map(|problem| problem.count.max(1)).sum();
        let more = strings.tf(
            "problems.more_line",
            &[
                ("count", &rest.len().to_string()),
                ("alerts", &total.to_string()),
            ],
        );
        let names: Vec<&str> = rest
            .iter()
            .map(|problem| strings.subject(&problem.subject))
            .collect();
        let joined = names.join(", ");
        let (more_baseline, detail_baseline) =
            two_line_baselines(y, row_height, TITLE, &more, DETAIL, &joined, 12.0);
        canvas.text(left, more_baseline, Align::Left, TITLE, &more);
        canvas.text_fit(
            left,
            detail_baseline,
            Align::Left,
            DETAIL,
            RIGHT_EDGE - left,
            &joined,
        );
    }
}

pub(super) fn external(canvas: &mut Canvas, view: &View<'_>, group: usize) {
    const ROWS: usize = crate::render::EXTERNAL_PAGE_SIZE;
    let list = &view.snapshot.external;
    if list.is_empty() {
        empty_message(canvas, view.strings.t("external.none"));
        return;
    }
    let groups = list.len().div_ceil(ROWS);
    let page_idx = group.min(groups.saturating_sub(1));
    let slice = &list[page_idx * ROWS..list.len().min((page_idx + 1) * ROWS)];
    let row_height = (BODY_HEIGHT - GAP * (ROWS as f32 - 1.0)) / ROWS as f32;
    let left = MARGIN + PAD;

    for (row, metric) in slice.iter().enumerate() {
        let y = BODY_TOP + row as f32 * (row_height + GAP);
        card(canvas, MARGIN, y, WIDTH - 2.0 * MARGIN, row_height, None);
        let label = format!("{} · {}", metric.source, metric.label);
        let value_max = (WIDTH - 2.0 * MARGIN - 2.0 * PAD) * 0.42;
        let (value_style, value_text) =
            fit(VALUE_M.color(TEXT), MIN_SIZE, value_max, &metric.value);
        let value_width = canvas.text(
            RIGHT_EDGE,
            center_baseline(y, row_height, value_style, &value_text),
            Align::Right,
            value_style,
            &value_text,
        );
        let label_max = (RIGHT_EDGE - value_width - 24.0 - left).max(40.0);
        let (label_style, label_text) = fit(TITLE.color(TEXT), MIN_SIZE, label_max, &label);
        canvas.text(
            left,
            center_baseline(y, row_height, label_style, &label_text),
            Align::Left,
            label_style,
            &label_text,
        );
    }
}

pub(super) fn ci(canvas: &mut Canvas, view: &View<'_>) {
    const ROWS: usize = 3;
    let strings = view.strings;
    let ci = &view.snapshot.ci;
    let row_height = (BODY_HEIGHT - GAP * (ROWS as f32 - 1.0)) / ROWS as f32;
    let queued = ci.queued.unwrap_or(0);
    // Reserve one shared bottom row whenever queue > 0 or running exceeds ROWS.
    let has_footer = queued > 0 || ci.running.len() > ROWS;
    let pipeline_rows = if has_footer { ROWS - 1 } else { ROWS };
    let shown = ci.running.len().min(pipeline_rows);
    let left = MARGIN + PAD;
    let row_y = |row: usize| BODY_TOP + row as f32 * (row_height + GAP);

    if ci.running.is_empty() && queued == 0 {
        empty_message(canvas, strings.t("ci.none"));
        return;
    }

    for (row, pipeline) in ci.running.iter().take(shown).enumerate() {
        let y = row_y(row);
        card(canvas, MARGIN, y, WIDTH - 2.0 * MARGIN, row_height, None);
        let (clock_style, clock_text) = if pipeline.started_at > 0 {
            let elapsed = (view.now - pipeline.started_at).max(0);
            let style = VALUE_M.color(match view.ci_tone(elapsed) {
                Tone::Normal => TEXT,
                tone => tone_color(tone),
            });
            (style, stopwatch(elapsed))
        } else {
            (VALUE_M.color(MUTED), "--".to_owned())
        };
        let clock_width = canvas.text(
            RIGHT_EDGE,
            center_baseline(y, row_height, clock_style, &clock_text),
            Align::Right,
            clock_style,
            &clock_text,
        );
        let max = RIGHT_EDGE - clock_width - 24.0 - left;
        let is_gitea = pipeline.provider == "gitea";
        let repo = pipeline
            .repo
            .rsplit_once('/')
            .map_or(pipeline.repo.as_str(), |(_, name)| name);
        let steps_joined = pipeline.steps.join(", ");
        let detail = match (steps_joined.is_empty(), pipeline.branch.is_empty()) {
            (false, false) => format!("{steps_joined} · {}", pipeline.branch),
            (false, true) => steps_joined,
            (true, false) => pipeline.branch.clone(),
            (true, true) => String::new(),
        };
        let (fitted, text) = fit(TITLE, MIN_SIZE, max, repo);
        let (title_baseline, detail_baseline) =
            two_line_baselines(y, row_height, fitted, &text, DETAIL, &detail, 12.0);
        let width = canvas.text(left, title_baseline, Align::Left, fitted, &text);
        let badge = if is_gitea {
            if pipeline.number > 0 {
                format!("Gitea · task {}", pipeline.number)
            } else {
                "Gitea".to_owned()
            }
        } else if pipeline.number > 0 {
            format!("#{}", pipeline.number)
        } else {
            String::new()
        };
        if !badge.is_empty() && width + 12.0 + Canvas::measure(LABEL, &badge) <= max {
            canvas.text(
                left + width + 12.0,
                title_baseline,
                Align::Left,
                LABEL,
                &badge,
            );
        }
        canvas.text_fit(left, detail_baseline, Align::Left, DETAIL, max, &detail);
    }

    let hidden = ci.running.len().saturating_sub(shown);
    if has_footer {
        let y = row_y(shown);
        card(canvas, MARGIN, y, WIDTH - 2.0 * MARGIN, row_height, None);
        // Priority order: hidden count and queue depth first; shorten/drop waiting age first.
        let mut primary = Vec::new();
        if hidden > 0 {
            primary.push(strings.tf("ci.more_running", &[("n", &hidden.to_string())]));
        }
        if queued > 0 {
            primary.push(format!("{} {queued}", strings.t("ci.queue")));
        }
        let primary_text = primary.join(" · ");
        let waiting_text = if queued > 0 {
            ci.oldest_queued_secs
                .map(|oldest| format!("{} {}", strings.t("ci.waiting"), strings.age(oldest as i64)))
        } else {
            None
        };
        let wait_tone = ci
            .oldest_queued_secs
            .filter(|_| queued > 0)
            .map_or(Tone::Normal, |oldest| view.ci_tone(oldest as i64));
        let style = TITLE.color(match wait_tone {
            Tone::Normal => MUTED,
            tone => tone_color(tone),
        });
        let avail = RIGHT_EDGE - left;
        let line = match waiting_text {
            Some(wait) => {
                let full = format!("{primary_text} · {wait}");
                if Canvas::measure(style.size(MIN_SIZE), &full) <= avail {
                    full
                } else {
                    primary_text
                }
            }
            None => primary_text,
        };
        canvas.text_fit(
            left,
            center_baseline(y, row_height, style, &line),
            Align::Left,
            style,
            avail,
            &line,
        );
    }
}

/// Right edges of the HDD table columns.
const HDD_BUSY_RIGHT: f32 = 340.0;
const HDD_READ_RIGHT: f32 = 570.0;
const HDD_WRITE_RIGHT: f32 = 790.0;

fn table_header(canvas: &mut Canvas, columns: &[(f32, Align, &str)]) -> f32 {
    let style = LABEL.size(MIN_SIZE);
    let baseline = BODY_TOP + HEADER_INSET * 0.6 + Canvas::cap_height(style);
    for &(x, align, text) in columns {
        canvas.text(x, baseline, align, style, text);
    }
    baseline + 12.0
}

/// One row per HDD: busy %, read, write, temperature. Scales to any count.
pub(super) fn hdd(canvas: &mut Canvas, view: &View<'_>) {
    let strings = view.strings;
    let thresholds = &view.config.thresholds;
    let disks: Vec<_> = view
        .snapshot
        .disks
        .iter()
        .filter(|disk| disk.kind == DiskKind::Hdd)
        .collect();
    if disks.is_empty() {
        empty_message(canvas, strings.t("hdd.none"));
        return;
    }
    let top = table_header(
        canvas,
        &[
            (MARGIN + PAD, Align::Left, strings.t("hdd.disk")),
            (HDD_BUSY_RIGHT, Align::Right, strings.t("hdd.busy")),
            (HDD_READ_RIGHT, Align::Right, strings.t("hdd.read")),
            (HDD_WRITE_RIGHT, Align::Right, strings.t("hdd.write")),
            (RIGHT_EDGE, Align::Right, "°C"),
        ],
    );
    let (height, row_y) = rows(top, disks.len(), 4.0);
    let size = (height * 0.75).clamp(MIN_SIZE, 60.0);
    let bold = TITLE.size(size);
    let plain = DETAIL.color(TEXT).size(size);
    for (index, disk) in disks.iter().enumerate() {
        let y = row_y(index);
        row_panel(canvas, y, height);
        let baseline = cap_center_baseline(y, height, bold);
        let broken = !disk.present || disk.smart_failed;
        canvas.text(
            MARGIN + PAD,
            baseline,
            Align::Left,
            bold.color(if broken {
                RED
            } else if disk.self_test.is_some() {
                AMBER
            } else {
                TEXT
            }),
            &disk.label,
        );
        if !disk.present {
            canvas.text(
                HDD_BUSY_RIGHT,
                baseline,
                Align::Right,
                bold.color(RED),
                strings.t("hdd.missing"),
            );
            continue;
        }
        let busy_tone = thresholds
            .hdd_busy_percent
            .classify(disk.busy_percent)
            .max_warning();
        canvas.text(
            HDD_BUSY_RIGHT,
            baseline,
            Align::Right,
            bold.color(tone_color(busy_tone)),
            &format!("{:.0}%", disk.busy_percent),
        );
        canvas.text(
            HDD_READ_RIGHT,
            baseline,
            Align::Right,
            plain,
            &megabytes(disk.read_bps),
        );
        canvas.text(
            HDD_WRITE_RIGHT,
            baseline,
            Align::Right,
            plain,
            &megabytes(disk.write_bps),
        );
        let (last, color) = match (&disk.self_test, disk.smart_failed) {
            (_, true) => ("SMART!".to_owned(), RED),
            (Some(test), _) => (
                test.remaining_percent.map_or_else(
                    || strings.t("hdd.self_test").to_owned(),
                    |left| format!("{} {left}%", strings.t("hdd.self_test")),
                ),
                AMBER,
            ),
            (None, _) => (
                temperature(disk.temp_c),
                tone_color(thresholds.hdd_temp_c.classify_opt(disk.temp_c)),
            ),
        };
        canvas.text(RIGHT_EDGE, baseline, Align::Right, bold.color(color), &last);
    }
}

/// Pools (health, space, scan) and the busiest datasets with direction.
pub(super) fn zfs(canvas: &mut Canvas, view: &View<'_>) {
    let strings = view.strings;
    let snapshot = view.snapshot;
    let pool_height = 56.0;
    let mut y = BODY_TOP;
    for pool in &snapshot.pools {
        row_panel(canvas, y, pool_height);
        let mut parts = vec![pool.health.clone()];
        if pool.total > 0 {
            parts.push(format!(
                "{} {} {} {}",
                strings.t("zfs.free_of"),
                strings.bytes(pool.total.saturating_sub(pool.used)),
                strings.t("home.of"),
                strings.bytes(pool.total)
            ));
        }
        let (scan_text, color) = pool.scan.as_ref().map_or_else(
            || (None, if pool.is_healthy() { GREEN } else { RED }),
            |scan| {
                let mut text = format!("{} {:.0}%", scan_name(scan.kind), scan.percent);
                if scan.paused {
                    text.push(' ');
                    text.push_str(strings.t("home.paused"));
                } else if let Some(eta) = scan.eta_secs {
                    text.push(' ');
                    text.push_str(strings.t("zfs.eta"));
                    text.push(' ');
                    text.push_str(&strings.age(eta as i64));
                }
                (Some(text), AMBER)
            },
        );
        parts.extend(scan_text);
        let details = parts.join(" · ");
        let detail_style = DETAIL.color(color);
        let baseline =
            center_baseline_pair(y, pool_height, TITLE, &pool.name, detail_style, &details);
        let name_width = canvas.text(MARGIN + PAD, baseline, Align::Left, TITLE, &pool.name);
        let left = MARGIN + PAD + name_width + 24.0;
        canvas.text_fit(
            left,
            baseline,
            Align::Left,
            detail_style,
            RIGHT_EDGE - left,
            &details,
        );
        y += pool_height + GAP;
    }

    let panel = Tile {
        x: MARGIN,
        y,
        w: WIDTH - 2.0 * MARGIN,
        h: HEIGHT - MARGIN - y,
    };
    if panel.h < 60.0 {
        return;
    }
    panel.panel(canvas);
    let header_baseline = panel.y + HEADER_INSET + Canvas::cap_height(LABEL);
    canvas.text(
        MARGIN + PAD,
        header_baseline,
        Align::Left,
        LABEL,
        strings.t("zfs.activity"),
    );
    let busy: Vec<_> = snapshot
        .datasets
        .iter()
        .filter(|dataset| megabytes(dataset.read_bps.saturating_add(dataset.write_bps)) != "0")
        .collect();
    let line_step = Canvas::cap_height(DETAIL) + 14.0;
    let capacity = ((panel.y + panel.h - 8.0 - header_baseline) / line_step).floor() as usize;
    if busy.is_empty() {
        canvas.text(
            MARGIN + PAD,
            header_baseline + line_step,
            Align::Left,
            DETAIL,
            strings.t("zfs.datasets_idle"),
        );
        return;
    }
    for (index, dataset) in busy.iter().take(capacity).enumerate() {
        let baseline = header_baseline + line_step * (index as f32 + 1.0);
        let value = read_write(strings, dataset.read_bps, dataset.write_bps);
        let value_width = canvas.text(
            RIGHT_EDGE,
            baseline,
            Align::Right,
            DETAIL.color(TEXT),
            &value,
        );
        canvas.text_fit(
            MARGIN + PAD,
            baseline,
            Align::Left,
            DETAIL.color(TEXT),
            RIGHT_EDGE - value_width - 24.0 - MARGIN - PAD,
            &dataset.name,
        );
    }
}

/// Compact tiles: label left, value right; four columns, up to three rows.
pub(super) fn temps(canvas: &mut Canvas, view: &View<'_>) {
    let strings = view.strings;
    let snapshot = view.snapshot;
    let host = &snapshot.host;
    let thresholds = &view.config.thresholds;
    let gpu_temp = host.gpu.as_ref().and_then(|gpu| gpu.temp_c);
    let mut items: Vec<(String, String, Tone)> = vec![
        (
            "CPU".to_owned(),
            temperature(host.cpu_temp_c),
            thresholds.cpu_temp_c.classify_opt(host.cpu_temp_c),
        ),
        (
            "GPU".to_owned(),
            temperature(gpu_temp),
            thresholds.gpu_temp_c.classify_opt(gpu_temp),
        ),
        (
            strings.t("temps.ram").to_owned(),
            temperature(host.ram_temp_c),
            thresholds.ram_temp_c.classify_opt(host.ram_temp_c),
        ),
        (
            strings.t("temps.fan").to_owned(),
            host.fans
                .iter()
                .map(|fan| fan.rpm)
                .max()
                .map_or_else(|| "--".to_owned(), |rpm| rpm.to_string()),
            Tone::Normal,
        ),
    ];
    for disk in &snapshot.disks {
        let level = match disk.kind {
            DiskKind::Hdd => thresholds.hdd_temp_c,
            DiskKind::Nvme => thresholds.nvme_temp_c,
        };
        let (value, tone) = if disk.present {
            (temperature(disk.temp_c), level.classify_opt(disk.temp_c))
        } else {
            (strings.t("temps.gone").to_owned(), Tone::Critical)
        };
        items.push((disk.label.clone(), value, tone));
    }
    let columns = 4;
    let row_count = items.len().div_ceil(columns).clamp(1, 3);
    let tiles = Tile::grid(columns, row_count, BODY_TOP, BODY_HEIGHT);
    let value_size = if row_count == 3 { 64.0 } else { 84.0 };
    for (tile, (label, value, tone)) in tiles.iter().zip(&items) {
        tile.panel(canvas);
        let value_style = VALUE_L.size(value_size).color(tone_color(*tone));
        let value_width = canvas.text(
            tile.x + tile.w - PAD,
            cap_center_baseline(tile.y, tile.h, value_style),
            Align::Right,
            value_style,
            value,
        );
        canvas.text_fit(
            tile.x + PAD,
            cap_center_baseline(tile.y, tile.h, LABEL),
            Align::Left,
            LABEL,
            tile.inner() - value_width - 8.0,
            label,
        );
    }
}

pub(super) fn load(canvas: &mut Canvas, view: &View<'_>) {
    let strings = view.strings;
    let snapshot = view.snapshot;
    let host = &snapshot.host;
    let tiles = Tile::grid(2, 1, BODY_TOP, BODY_HEIGHT);
    let total_cores = format!("CPU · {}", percent(host.cpu_percent));
    let cpu_rows: Vec<(String, String)> = snapshot
        .top_cpu
        .iter()
        .map(|item| (item.name.clone(), format!("{:.0}%", item.percent)))
        .collect();
    list_panel(canvas, &tiles[0], &total_cores, strings, &cpu_rows);

    let memory_header = format!(
        "{} {}",
        strings.t("load.memory"),
        strings.bytes(host.mem_available)
    );
    let memory_rows: Vec<(String, String)> = snapshot
        .top_memory
        .iter()
        .map(|item| (item.name.clone(), strings.bytes(item.bytes)))
        .collect();
    list_panel(canvas, &tiles[1], &memory_header, strings, &memory_rows);
}

fn list_panel(
    canvas: &mut Canvas,
    tile: &Tile,
    header: &str,
    strings: &I18n,
    rows: &[(String, String)],
) {
    tile.panel(canvas);
    let x = tile.x + PAD;
    let right = tile.x + tile.w - PAD;
    let header_baseline = tile.y + PAD + Canvas::cap_height(LABEL);
    canvas.text_fit(x, header_baseline, Align::Left, LABEL, tile.inner(), header);
    if rows.is_empty() {
        canvas.text(
            x,
            header_baseline + 60.0,
            Align::Left,
            DETAIL,
            strings.t("load.no_data"),
        );
        return;
    }
    let row_style = LABEL.color(TEXT).size(42.0);
    let name_style = DETAIL.color(TEXT).size(42.0);
    let step = (tile.h - (header_baseline - tile.y) - PAD) / 5.0;
    for (index, (name, value)) in rows.iter().take(5).enumerate() {
        let baseline = header_baseline + step * (index as f32 + 1.0);
        let value_width = canvas.text(right, baseline, Align::Right, row_style, value);
        canvas.text_fit(
            x,
            baseline,
            Align::Left,
            name_style,
            right - value_width - 16.0 - x,
            name,
        );
    }
}

/// One row per volume and pool: free space, total, a meter and used %.
pub(super) fn space(canvas: &mut Canvas, view: &View<'_>) {
    const FREE_RIGHT: f32 = 420.0;
    const TOTAL_LEFT: f32 = 440.0;
    const METER_LEFT: f32 = 640.0;
    const METER_RIGHT: f32 = 820.0;
    struct SpaceRow<'a> {
        label: &'a str,
        used: u64,
        total: u64,
        available: bool,
        problem: bool,
    }
    let strings = view.strings;
    let snapshot = view.snapshot;
    let level = view.config.thresholds.space_used_percent;
    let mut items: Vec<SpaceRow<'_>> = snapshot
        .volumes
        .iter()
        .map(|volume| SpaceRow {
            label: &volume.label,
            used: volume.used,
            total: volume.total,
            available: volume.mounted,
            problem: false,
        })
        .collect();
    for pool in &snapshot.pools {
        items.push(SpaceRow {
            label: &pool.name,
            used: pool.used,
            total: pool.total,
            available: pool.total > 0,
            problem: !pool.is_healthy(),
        });
    }
    if items.is_empty() {
        empty_message(canvas, strings.t("space.none"));
        return;
    }
    let (height, row_y) = rows(BODY_TOP, items.len(), 6.0);
    let size = (height * 0.7).clamp(MIN_SIZE, 56.0);
    let bold = TITLE.size(size);
    let plain = DETAIL.size(size);
    for (index, item) in items.iter().enumerate() {
        let y = row_y(index);
        row_panel(canvas, y, height);
        let baseline = cap_center_baseline(y, height, bold);
        canvas.text_fit(
            MARGIN + PAD,
            baseline,
            Align::Left,
            LABEL.size(size),
            FREE_RIGHT - 160.0 - MARGIN - PAD,
            item.label,
        );
        if !item.available {
            canvas.text(
                FREE_RIGHT,
                baseline,
                Align::Right,
                bold.color(RED),
                strings.t("temps.gone"),
            );
            continue;
        }
        let used_percent = (item.total > 0).then_some(item.used as f32 * 100.0 / item.total as f32);
        let tone = if item.problem {
            Tone::Critical
        } else {
            level.classify_opt(used_percent)
        };
        canvas.text(
            FREE_RIGHT,
            baseline,
            Align::Right,
            bold.color(tone_color(tone)),
            &strings.bytes(item.total.saturating_sub(item.used)),
        );
        canvas.text(
            TOTAL_LEFT,
            baseline,
            Align::Left,
            plain,
            &format!("{} {}", strings.t("home.of"), strings.bytes(item.total)),
        );
        if let Some(used) = used_percent {
            canvas.meter(
                Area::new(
                    METER_LEFT,
                    y + height / 2.0 - 6.0,
                    METER_RIGHT - METER_LEFT,
                    12.0,
                ),
                used / 100.0,
                tone_fill(level.classify(used)),
                TRACK,
            );
            canvas.text(
                RIGHT_EDGE,
                baseline,
                Align::Right,
                plain.color(TEXT),
                &format!("{used:.0}%"),
            );
        }
    }
}
