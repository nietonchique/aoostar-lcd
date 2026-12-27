//! Shared Proxmox VE / Proxmox Backup Server pages: storage (`proxmox_storage`)
//! and active/recent tasks (`proxmox_tasks`).

use crate::config::Level;
use crate::model::proxmox::{Kind, Storage, Task, TaskKind, TaskResult};
use crate::render::canvas::{Align, Area, Canvas};
use crate::render::i18n::I18n;
use crate::render::theme::{
    AMBER, BLUE, DETAIL, GREEN, GREY, LABEL, MIN_SIZE, MUTED, RED, Rgb, TEXT, TITLE, TRACK,
    VALUE_M, percent, stopwatch, tone_color, tone_fill,
};

use super::super::{
    GAP, MARGIN, RIGHT_EDGE, View, WIDTH, cap_center_baseline, card, empty_message, rows,
    status_bar::clock_text, table_header, two_line_baselines,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TaskPhase {
    Active,
    Recent,
}

struct TaskEntry<'a> {
    task: &'a Task,
    phase: TaskPhase,
}

/// Shared PVE storage / PBS datastore view (main page on PBS).
pub(in crate::render::pages) fn storage(canvas: &mut Canvas, view: &View<'_>) {
    const MAX_ROWS: usize = 4;
    const FREE_RIGHT: f32 = 540.0;
    const METER_LEFT: f32 = 564.0;
    const METER_RIGHT: f32 = 784.0;

    let strings = view.strings;
    let Some(proxmox) = view.snapshot.proxmox.as_ref() else {
        empty_message(canvas, strings.t("proxmox.no_storage"));
        return;
    };
    let Some(resources) = proxmox.resources.as_ref() else {
        empty_message(canvas, strings.t("proxmox.no_data"));
        return;
    };
    if resources.storage.is_empty() {
        empty_message(canvas, strings.t("proxmox.no_storage"));
        return;
    }

    let level = view.config.thresholds.space_used_percent;
    let title = format!(
        "{} · {}",
        proxmox.kind.as_str(),
        match proxmox.kind {
            Kind::Pbs => strings.t("proxmox.datastores"),
            Kind::Pve => strings.t("proxmox.storage"),
        }
    );

    if resources.storage.len() <= 2 {
        draw_rich_storage_cards(canvas, &resources.storage, &title, level, strings);
        return;
    }

    let top = table_header(
        canvas,
        &[
            (MARGIN + 34.0, Align::Left, title.as_str()),
            (FREE_RIGHT, Align::Right, strings.t("zfs.free_of")),
            (RIGHT_EDGE, Align::Right, "%"),
        ],
    );

    let overflow = resources.storage.len() > MAX_ROWS;
    let shown = if overflow {
        MAX_ROWS - 1
    } else {
        resources.storage.len()
    };
    let ordered: Vec<&Storage> = if overflow {
        let mut list: Vec<&Storage> = resources.storage.iter().collect();
        list.sort_by_key(|item| match item.available {
            Some(false) => 0_u8,
            None => 1,
            Some(true) => 2,
        });
        list
    } else {
        resources.storage.iter().collect()
    };

    let row_count = if overflow { MAX_ROWS } else { shown };
    let (height, row_y) = rows(top, row_count, 6.0);
    let size = (height * 0.68).clamp(MIN_SIZE, 48.0);
    let bold = TITLE.size(size);
    let plain = DETAIL.color(TEXT).size(size);
    let left = MARGIN + 34.0;

    for (index, item) in ordered.iter().take(shown).enumerate() {
        let y = row_y(index);
        let used_pct = item.used_percent();
        let accent = storage_accent(item, used_pct, level);
        card(
            canvas,
            MARGIN,
            y,
            WIDTH - 2.0 * MARGIN,
            height,
            Some(accent),
        );
        let baseline = cap_center_baseline(y, height, bold);

        canvas.text_fit(
            left,
            baseline,
            Align::Left,
            bold,
            (FREE_RIGHT - 180.0 - left).max(80.0),
            &item.name,
        );

        if item.available == Some(false) {
            canvas.text_fit(
                RIGHT_EDGE,
                baseline,
                Align::Right,
                bold.color(RED),
                RIGHT_EDGE - FREE_RIGHT + 140.0,
                strings.t("proxmox.offline"),
            );
            continue;
        }

        let free_text = match (item.used, item.total) {
            (Some(used), Some(total)) if total > 0 => strings.bytes(total.saturating_sub(used)),
            _ => "--".to_owned(),
        };
        canvas.text_fit(
            FREE_RIGHT,
            baseline,
            Align::Right,
            bold.color(storage_value_color(item, used_pct, level)),
            175.0,
            &free_text,
        );

        if let Some(pct) = used_pct {
            canvas.meter(
                Area::new(
                    METER_LEFT,
                    y + height / 2.0 - 6.0,
                    METER_RIGHT - METER_LEFT,
                    12.0,
                ),
                pct / 100.0,
                tone_fill(level.classify(pct)),
                TRACK,
            );
        }
        canvas.text(
            RIGHT_EDGE,
            baseline,
            Align::Right,
            plain.color(if used_pct.is_some() { TEXT } else { MUTED }),
            &percent(used_pct),
        );
    }

    if overflow {
        let rest = &ordered[shown..];
        let y = row_y(shown);
        let worst = rest
            .iter()
            .map(|item| storage_accent(item, item.used_percent(), level))
            .max_by_key(|&color| accent_priority(color))
            .unwrap_or(MUTED);
        card(canvas, MARGIN, y, WIDTH - 2.0 * MARGIN, height, Some(worst));
        let more = strings.tf("proxmox.more", &[("n", &rest.len().to_string())]);
        let names: Vec<&str> = rest.iter().map(|item| item.name.as_str()).collect();
        let line = format!("{more} · {}", names.join(", "));
        canvas.text_fit(
            left,
            cap_center_baseline(y, height, plain),
            Align::Left,
            plain.color(MUTED),
            RIGHT_EDGE - left,
            &line,
        );
    }
}

fn draw_rich_storage_cards(
    canvas: &mut Canvas,
    storage: &[Storage],
    title: &str,
    level: Level,
    strings: &I18n,
) {
    let top = table_header(canvas, &[(MARGIN + 34.0, Align::Left, title)]);
    let (height, row_y) = rows(top, storage.len(), GAP);
    let left = MARGIN + 34.0;
    let inner_w = RIGHT_EDGE - left;
    let single = storage.len() == 1;

    for (index, item) in storage.iter().enumerate() {
        let y = row_y(index);
        let used_pct = item.used_percent();
        let accent = storage_accent(item, used_pct, level);
        card(
            canvas,
            MARGIN,
            y,
            WIDTH - 2.0 * MARGIN,
            height,
            Some(accent),
        );

        let top_pad = if single { 24.0 } else { 14.0 };
        let top_baseline = y + top_pad + Canvas::cap_height(TITLE);
        let right_width = if item.available == Some(false) {
            canvas.text_fit(
                RIGHT_EDGE,
                top_baseline,
                Align::Right,
                TITLE.color(RED),
                300.0,
                strings.t("proxmox.offline"),
            )
        } else {
            let pct_style = VALUE_M
                .size(if single { 64.0 } else { 50.0 })
                .color(storage_value_color(item, used_pct, level));
            canvas.text(
                RIGHT_EDGE,
                top_baseline,
                Align::Right,
                pct_style,
                &percent(used_pct),
            )
        };

        let name_max = (RIGHT_EDGE - right_width - 20.0 - left).max(80.0);
        let name_w = canvas.text_fit(left, top_baseline, Align::Left, TITLE, name_max, &item.name);
        if !item.backend.is_empty() {
            let badge_left = left + name_w + 14.0;
            let badge_avail = RIGHT_EDGE - right_width - 20.0 - badge_left;
            if badge_avail >= 80.0 {
                canvas.text_fit(
                    badge_left,
                    top_baseline,
                    Align::Left,
                    LABEL,
                    badge_avail,
                    &item.backend,
                );
            }
        }

        let meter_h = if single { 14.0 } else { 10.0 };
        let meter_pad = if single { 24.0 } else { 14.0 };
        let meter_y = y + height - meter_pad - meter_h;
        if item.available != Some(false)
            && let Some(pct) = used_pct
        {
            canvas.meter(
                Area::new(left, meter_y, inner_w, meter_h),
                pct / 100.0,
                tone_fill(level.classify(pct)),
                TRACK,
            );
        }

        let detail = match (item.available, item.used, item.total) {
            (Some(false), _, _) => String::new(),
            (_, Some(used), Some(total)) if total > 0 => format!(
                "{} {} · {} {}",
                strings.bytes(total.saturating_sub(used)),
                strings.t("zfs.free_of"),
                strings.t("home.of"),
                strings.bytes(total)
            ),
            _ => strings.t("proxmox.no_data").to_owned(),
        };
        if !detail.is_empty() {
            let detail_style = DETAIL.color(TEXT);
            let detail_baseline = top_baseline
                + f32::midpoint(meter_y - top_baseline, Canvas::cap_height(detail_style))
                - 2.0;
            canvas.text_fit(
                left,
                detail_baseline,
                Align::Left,
                detail_style,
                inner_w,
                &detail,
            );
        }
    }
}

/// Shared PVE/PBS active and recent tasks (backups, verify, sync, prune, gc, etc.).
pub(in crate::render::pages) fn tasks(canvas: &mut Canvas, view: &View<'_>) {
    const MAX_ROWS: usize = 4;

    let strings = view.strings;
    let Some(proxmox) = view.snapshot.proxmox.as_ref() else {
        empty_message(canvas, strings.t("proxmox.no_tasks"));
        return;
    };
    let Some(tasks) = proxmox.tasks.as_ref() else {
        empty_message(canvas, strings.t("proxmox.no_data"));
        return;
    };
    if tasks.active.is_empty() && tasks.recent.is_empty() {
        empty_message(canvas, strings.t("proxmox.no_tasks"));
        return;
    }

    let header_left = format!("{} · {}", proxmox.kind.as_str(), strings.t("proxmox.tasks"));
    let header_right = if tasks.active.is_empty() {
        String::new()
    } else {
        format!("{} · {}", strings.t("proxmox.active"), tasks.active.len())
    };
    let top = table_header(
        canvas,
        &[
            (MARGIN + 34.0, Align::Left, header_left.as_str()),
            (RIGHT_EDGE, Align::Right, header_right.as_str()),
        ],
    );

    let mut entries: Vec<_> = tasks
        .active
        .iter()
        .map(|task| TaskEntry {
            task,
            phase: TaskPhase::Active,
        })
        .chain(tasks.recent.iter().map(|task| TaskEntry {
            task,
            phase: TaskPhase::Recent,
        }))
        .collect();
    let overflow = entries.len() > MAX_ROWS;
    if overflow {
        // Preserve chronological ordering within each severity.
        entries[tasks.active.len()..].sort_by_key(|entry| match entry.task.result {
            Some(TaskResult::Error) => 0_u8,
            Some(TaskResult::Warning) => 1,
            None => 2,
            Some(TaskResult::Ok) => 3,
        });
    }
    let shown = if overflow {
        MAX_ROWS - 1
    } else {
        entries.len()
    };
    let row_count = entries.len().min(MAX_ROWS);
    let (height, row_y) = rows(top, row_count, 6.0);
    let size = (height * 0.68).clamp(MIN_SIZE, if row_count == 1 { 70.0 } else { 48.0 });
    let bold = TITLE.size(size);
    let plain = DETAIL.color(TEXT).size(size);
    let left = MARGIN + 34.0;

    for (index, entry) in entries.iter().take(shown).enumerate() {
        let y = row_y(index);
        let accent = task_accent(entry.task, entry.phase);
        card(
            canvas,
            MARGIN,
            y,
            WIDTH - 2.0 * MARGIN,
            height,
            Some(accent),
        );
        let baseline = cap_center_baseline(y, height, bold);

        let (right_text, right_color) = match entry.phase {
            TaskPhase::Active => {
                let text = if entry.task.started_at > 0 {
                    format!(
                        "{} · {}",
                        strings.t("proxmox.active"),
                        stopwatch((view.now - entry.task.started_at).max(0))
                    )
                } else {
                    strings.t("proxmox.active").to_owned()
                };
                (text, BLUE)
            }
            TaskPhase::Recent => {
                let result_label = match entry.task.result {
                    Some(TaskResult::Ok) => strings.t("proxmox.result_ok"),
                    Some(TaskResult::Warning) => strings.t("proxmox.result_warning"),
                    Some(TaskResult::Error) => strings.t("proxmox.result_error"),
                    None => "--",
                };
                let timestamp = entry
                    .task
                    .ended_at
                    .filter(|&ts| ts > 0)
                    .or_else(|| (entry.task.started_at > 0).then_some(entry.task.started_at));
                let text = match timestamp {
                    Some(ts) => {
                        format!("{result_label} · {}", strings.age((view.now - ts).max(0)))
                    }
                    None => result_label.to_owned(),
                };
                (text, task_result_color(entry.task.result))
            }
        };

        let kind_label = task_kind_label(entry.task.kind, strings);
        if row_count <= 2 && entry.task.started_at > 0 {
            let clock = |ts| clock_text(ts, view.config.display.clock_utc_offset_minutes);
            let mut range = clock(entry.task.started_at);
            if let Some(end) = entry
                .task
                .ended_at
                .filter(|&ts| ts >= entry.task.started_at)
            {
                range.push_str(" - ");
                range.push_str(&clock(end));
            }
            let secondary = DETAIL.size(size * 0.85).color(MUTED);
            let (label_y, detail_y) = two_line_baselines(
                y,
                height,
                bold,
                kind_label,
                secondary,
                &entry.task.target,
                14.0,
            );
            for (base, style, text, right, color) in [
                (label_y, bold, kind_label, right_text.as_str(), right_color),
                (
                    detail_y,
                    secondary,
                    entry.task.target.as_str(),
                    range.as_str(),
                    MUTED,
                ),
            ] {
                let width = canvas.text_fit(
                    RIGHT_EDGE,
                    base,
                    Align::Right,
                    style.color(color),
                    440.0,
                    right,
                );
                canvas.text_fit(
                    left,
                    base,
                    Align::Left,
                    style,
                    RIGHT_EDGE - left - width - 20.0,
                    text,
                );
            }
            continue;
        }
        let right_width = canvas.text_fit(
            RIGHT_EDGE,
            baseline,
            Align::Right,
            bold.color(right_color),
            340.0,
            &right_text,
        );
        let avail = (RIGHT_EDGE - right_width - 20.0 - left).max(60.0);
        if entry.task.target.is_empty() {
            canvas.text_fit(left, baseline, Align::Left, bold, avail, kind_label);
        } else {
            let kind_width = canvas.text_fit(
                left,
                baseline,
                Align::Left,
                bold,
                (avail * 0.55).max(80.0),
                kind_label,
            );
            let target_left = left + kind_width + 14.0;
            let target_avail = RIGHT_EDGE - right_width - 20.0 - target_left;
            if target_avail >= 40.0 {
                canvas.text_fit(
                    target_left,
                    baseline,
                    Align::Left,
                    plain.color(MUTED),
                    target_avail,
                    &entry.task.target,
                );
            }
        }
    }

    if overflow {
        let rest = &entries[shown..];
        let y = row_y(shown);
        let worst = rest
            .iter()
            .map(|entry| task_accent(entry.task, entry.phase))
            .max_by_key(|&color| accent_priority(color))
            .unwrap_or(MUTED);
        card(canvas, MARGIN, y, WIDTH - 2.0 * MARGIN, height, Some(worst));
        let more = strings.tf("proxmox.more", &[("n", &rest.len().to_string())]);
        let mut kinds: Vec<&str> = Vec::new();
        for entry in rest {
            let label = task_kind_label(entry.task.kind, strings);
            if !kinds.contains(&label) {
                kinds.push(label);
            }
        }
        let line = format!("{more} · {}", kinds.join(", "));
        canvas.text_fit(
            left,
            cap_center_baseline(y, height, plain),
            Align::Left,
            plain.color(MUTED),
            RIGHT_EDGE - left,
            &line,
        );
    }
}

const fn storage_accent(item: &Storage, used_pct: Option<f32>, level: Level) -> Rgb {
    match item.available {
        Some(false) => RED,
        None => AMBER,
        Some(true) => tone_fill(level.classify_opt(used_pct)),
    }
}

const fn storage_value_color(item: &Storage, used_pct: Option<f32>, level: Level) -> Rgb {
    match item.available {
        Some(false) => RED,
        None if used_pct.is_none() => AMBER,
        _ => match used_pct {
            Some(pct) => tone_color(level.classify(pct)),
            None => MUTED,
        },
    }
}

const fn task_accent(task: &Task, phase: TaskPhase) -> Rgb {
    match phase {
        TaskPhase::Active => BLUE,
        TaskPhase::Recent => task_result_color(task.result),
    }
}

const fn task_result_color(result: Option<TaskResult>) -> Rgb {
    match result {
        Some(TaskResult::Ok) => GREEN,
        Some(TaskResult::Warning) => AMBER,
        Some(TaskResult::Error) => RED,
        None => GREY,
    }
}

pub(super) const fn accent_priority(color: Rgb) -> u8 {
    match color {
        RED => 4,
        AMBER => 3,
        BLUE => 2,
        GREEN => 1,
        _ => 0,
    }
}

fn task_kind_label(kind: TaskKind, strings: &I18n) -> &str {
    match kind {
        TaskKind::Backup => strings.t("proxmox.task_backup"),
        TaskKind::Verify => strings.t("proxmox.task_verify"),
        TaskKind::Sync => strings.t("proxmox.task_sync"),
        TaskKind::Prune => strings.t("proxmox.task_prune"),
        TaskKind::Gc => strings.t("proxmox.task_gc"),
        TaskKind::Migration => strings.t("proxmox.task_migration"),
        TaskKind::Restore => strings.t("proxmox.task_restore"),
        TaskKind::Snapshot => strings.t("proxmox.task_snapshot"),
        TaskKind::Other => strings.t("proxmox.task_other"),
    }
}
