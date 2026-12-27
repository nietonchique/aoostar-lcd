//! Proxmox VE and Proxmox Backup Server dashboard pages:
//! `pve`, `pve_guests`, `pve_cluster`, `proxmox_storage`, and `proxmox_tasks`.

mod shared;

pub(super) use shared::{storage, tasks};

use crate::config::{Level, Tone};
use crate::model::proxmox::{Guest, GuestKind, GuestState, Kind, Node, Resources};
use crate::render::canvas::{Align, Canvas, Style};
use crate::render::i18n::I18n;
use crate::render::theme::{
    AMBER, BLUE, DETAIL, GREEN, GREY, LABEL, MIN_SIZE, MUTED, RED, Rgb, TEXT, TITLE, percent,
    temperature, tone_color,
};
use crate::render::visible_guests;

use super::{
    BODY_HEIGHT, BODY_TOP, GAP, HEIGHT, Headline, MARGIN, PAD, RIGHT_EDGE, Tile, View, WIDTH,
    cap_center_baseline, card, empty_message, headline, rows, table_header, two_line_baselines,
};

use shared::accent_priority;

const CPU_LEVEL: Level = Level(85.0, 95.0);

/// PVE overview: 2x2 grid showing running/total VMs, running/total LXCs,
/// host CPU load, and host memory usage.
pub(super) fn overview(canvas: &mut Canvas, view: &View<'_>) {
    let strings = view.strings;
    let Some(proxmox) = view
        .snapshot
        .proxmox
        .as_ref()
        .filter(|proxmox| proxmox.kind == Kind::Pve)
    else {
        empty_message(canvas, strings.t("proxmox.no_pve"));
        return;
    };

    let tiles = Tile::grid(2, 2, BODY_TOP, BODY_HEIGHT);
    guest_summary_tile(
        canvas,
        &tiles[0],
        strings.t("proxmox.vm"),
        GuestKind::Vm,
        proxmox.resources.as_ref(),
        strings,
    );
    guest_summary_tile(
        canvas,
        &tiles[1],
        strings.t("proxmox.lxc"),
        GuestKind::Lxc,
        proxmox.resources.as_ref(),
        strings,
    );

    let host = &view.snapshot.host;
    let cpu = host.cpu_percent;
    let cpu_line_one = host
        .load1
        .map_or_else(String::new, |load| format!("LA {load:.1}"));
    let cpu_line_two = if proxmox.node.is_empty() {
        host.cpu_temp_c
            .map_or_else(String::new, |temp| temperature(Some(temp)))
    } else {
        proxmox.node.clone()
    };
    headline(
        canvas,
        &tiles[2],
        &Headline {
            label: "CPU".to_owned(),
            value: percent(cpu),
            unit: "",
            tone: CPU_LEVEL.classify_opt(cpu),
            lines: [cpu_line_one, cpu_line_two],
            meter: cpu.map(|load| (load / 100.0, CPU_LEVEL.classify(load))),
        },
    );

    let mem_pct = view.memory_used_percent();
    let mem_level = view.config.thresholds.memory_used_percent;
    let mem_lines = if host.mem_total > 0 {
        let used = host.mem_total.saturating_sub(host.mem_available);
        [
            strings.bytes(used),
            format!("{} {}", strings.t("home.of"), strings.bytes(host.mem_total)),
        ]
    } else {
        [strings.t("proxmox.no_data").to_owned(), String::new()]
    };
    headline(
        canvas,
        &tiles[3],
        &Headline {
            label: strings.t("temps.ram").to_owned(),
            value: percent(mem_pct),
            unit: "",
            tone: mem_level.classify_opt(mem_pct),
            lines: mem_lines,
            meter: mem_pct.map(|used| (used / 100.0, mem_level.classify(used))),
        },
    );
}

fn guest_summary_tile(
    canvas: &mut Canvas,
    tile: &Tile,
    label: &str,
    kind: GuestKind,
    resources: Option<&Resources>,
    strings: &I18n,
) {
    let Some(resources) = resources else {
        headline(
            canvas,
            tile,
            &Headline {
                label: label.to_owned(),
                value: "--".to_owned(),
                unit: "",
                tone: Tone::Warning,
                lines: [strings.t("proxmox.no_data").to_owned(), String::new()],
                meter: None,
            },
        );
        return;
    };

    let (mut total, mut running, mut paused, mut stopped, mut unknown) =
        (0_u32, 0_u32, 0_u32, 0_u32, 0_u32);
    for guest in &resources.guests {
        if guest.kind != kind {
            continue;
        }
        total += 1;
        match guest.state {
            GuestState::Running | GuestState::Migrating => running += 1,
            GuestState::Paused => paused += 1,
            GuestState::Stopped => stopped += 1,
            GuestState::Unknown => unknown += 1,
        }
    }

    let line_one = if total == 0 {
        strings.t("proxmox.no_guests").to_owned()
    } else {
        format!("{} {running}", strings.t("proxmox.running"))
    };
    let line_two = if paused > 0 {
        format!("{} {paused}", strings.t("proxmox.paused"))
    } else if stopped > 0 {
        format!("{} {stopped}", strings.t("proxmox.stopped"))
    } else {
        String::new()
    };
    headline(
        canvas,
        tile,
        &Headline {
            label: label.to_owned(),
            value: format!("{running}/{total}"),
            unit: "",
            tone: if unknown > 0 {
                Tone::Warning
            } else {
                Tone::Normal
            },
            lines: [line_one, line_two],
            meter: if total == 0 {
                None
            } else {
                Some((running as f32 / total as f32, Tone::Normal))
            },
        },
    );
}

/// Top 4 PVE guests, excluding stopped guests unless `proxmox.show_stopped` is set.
pub(super) fn guests(canvas: &mut Canvas, view: &View<'_>) {
    const MAX_GUESTS: usize = 4;
    const CPU_RIGHT: f32 = 690.0;

    let strings = view.strings;
    let Some(proxmox) = view
        .snapshot
        .proxmox
        .as_ref()
        .filter(|proxmox| proxmox.kind == Kind::Pve)
    else {
        empty_message(canvas, strings.t("proxmox.no_pve"));
        return;
    };
    let Some(resources) = proxmox.resources.as_ref() else {
        empty_message(canvas, strings.t("proxmox.no_data"));
        return;
    };

    let visible: Vec<&Guest> = visible_guests(resources, view.config).collect();
    let total = visible.len();
    if total == 0 {
        empty_message(canvas, strings.t("proxmox.no_guests"));
        return;
    }

    let header_left = if total > MAX_GUESTS {
        format!("{} · {MAX_GUESTS}/{total}", strings.t("proxmox.guests"))
    } else {
        strings.t("proxmox.guests").to_owned()
    };
    let top = table_header(
        canvas,
        &[
            (MARGIN + 34.0, Align::Left, header_left.as_str()),
            (CPU_RIGHT, Align::Right, "CPU"),
            (RIGHT_EDGE, Align::Right, strings.t("temps.ram")),
        ],
    );

    let shown = total.min(MAX_GUESTS);
    let (height, row_y) = rows(top, shown, 6.0);
    let size = (height * 0.68).clamp(MIN_SIZE, 52.0);
    let bold = TITLE.size(size);
    let plain = DETAIL.color(TEXT).size(size);
    let tag_style = LABEL.size((size * 0.85).max(MIN_SIZE));
    let left = MARGIN + 34.0;

    for (index, guest) in visible.iter().take(shown).enumerate() {
        let y = row_y(index);
        card(
            canvas,
            MARGIN,
            y,
            WIDTH - 2.0 * MARGIN,
            height,
            Some(guest_state_color(guest.state)),
        );
        let baseline = cap_center_baseline(y, height, bold);
        let name_right = draw_guest_metrics(canvas, guest, baseline, CPU_RIGHT, bold, plain, view);

        let kind_label = match guest.kind {
            GuestKind::Vm => strings.t("proxmox.vm"),
            GuestKind::Lxc => strings.t("proxmox.lxc"),
        };
        let tag = format!("{kind_label} {}", guest.id);
        if guest.name.is_empty() {
            canvas.text_fit(
                left,
                baseline,
                Align::Left,
                bold,
                (name_right - left).max(40.0),
                &tag,
            );
        } else {
            let tag_width = canvas.text(left, baseline, Align::Left, tag_style, &tag);
            let name_left = left + tag_width + 14.0;
            canvas.text_fit(
                name_left,
                baseline,
                Align::Left,
                bold,
                (name_right - name_left).max(40.0),
                &guest.name,
            );
        }
    }
}

fn draw_guest_metrics(
    canvas: &mut Canvas,
    guest: &Guest,
    baseline: f32,
    cpu_right: f32,
    bold: Style,
    plain: Style,
    view: &View<'_>,
) -> f32 {
    let strings = view.strings;
    let mem_level = view.config.thresholds.memory_used_percent;
    if guest.state == GuestState::Stopped {
        let width = canvas.text_fit(
            RIGHT_EDGE,
            baseline,
            Align::Right,
            plain.color(GREY),
            280.0,
            strings.t("proxmox.stopped"),
        );
        return RIGHT_EDGE - width - 24.0;
    }
    if guest.state == GuestState::Unknown && guest.cpu_percent.is_none() && guest.mem_used.is_none()
    {
        let width = canvas.text_fit(
            RIGHT_EDGE,
            baseline,
            Align::Right,
            bold.color(AMBER),
            280.0,
            strings.t("proxmox.unknown"),
        );
        return RIGHT_EDGE - width - 24.0;
    }

    let ram_text = guest
        .mem_used
        .map_or_else(|| "--".to_owned(), |used| strings.bytes(used));
    let ram_pct = match (guest.mem_used, guest.mem_total) {
        (Some(used), Some(mem_total)) if mem_total > 0 => {
            Some(used as f32 * 100.0 / mem_total as f32)
        }
        _ => None,
    };
    let ram_color = if guest.mem_used.is_some() {
        tone_color(mem_level.classify_opt(ram_pct))
    } else {
        MUTED
    };
    canvas.text_fit(
        RIGHT_EDGE,
        baseline,
        Align::Right,
        plain.color(ram_color),
        RIGHT_EDGE - cpu_right - 16.0,
        &ram_text,
    );

    let cpu_width = match guest.state {
        GuestState::Paused => canvas.text_fit(
            cpu_right,
            baseline,
            Align::Right,
            bold.color(AMBER),
            220.0,
            strings.t("proxmox.paused"),
        ),
        GuestState::Migrating => canvas.text_fit(
            cpu_right,
            baseline,
            Align::Right,
            bold.color(BLUE),
            220.0,
            strings.t("proxmox.migrating"),
        ),
        GuestState::Running | GuestState::Unknown | GuestState::Stopped => {
            let cpu_color = if guest.cpu_percent.is_some() {
                tone_color(CPU_LEVEL.classify_opt(guest.cpu_percent))
            } else {
                MUTED
            };
            canvas.text_fit(
                cpu_right,
                baseline,
                Align::Right,
                bold.color(cpu_color),
                180.0,
                &percent(guest.cpu_percent),
            )
        }
    };
    cpu_right - cpu_width - 20.0
}

/// PVE cluster quorum banner and per-node online grid.
pub(super) fn cluster(canvas: &mut Canvas, view: &View<'_>) {
    const BANNER_HEIGHT: f32 = 64.0;
    const MAX_TILES: usize = 9;

    let strings = view.strings;
    let Some(cluster) = view
        .snapshot
        .proxmox
        .as_ref()
        .filter(|proxmox| proxmox.kind == Kind::Pve)
        .and_then(|proxmox| proxmox.cluster.as_ref())
        .filter(|cluster| !cluster.nodes.is_empty())
    else {
        empty_message(canvas, strings.t("proxmox.no_cluster"));
        return;
    };

    let (quorum_color, quorum_label) = match cluster.quorate {
        Some(true) => (GREEN, strings.t("proxmox.quorate")),
        Some(false) => (RED, strings.t("proxmox.no_quorum")),
        None => (AMBER, strings.t("proxmox.quorum_unknown")),
    };
    card(
        canvas,
        MARGIN,
        BODY_TOP,
        WIDTH - 2.0 * MARGIN,
        BANNER_HEIGHT,
        Some(quorum_color),
    );
    let online = cluster
        .nodes
        .iter()
        .filter(|node| node.online == Some(true))
        .count();
    let total = cluster.nodes.len();
    let banner_baseline = cap_center_baseline(BODY_TOP, BANNER_HEIGHT, TITLE);
    let right_text = format!("{online}/{total} · {quorum_label}");
    let right_width = canvas.text_fit(
        RIGHT_EDGE,
        banner_baseline,
        Align::Right,
        TITLE.color(quorum_color),
        480.0,
        &right_text,
    );
    let banner_left = MARGIN + 34.0;
    let cluster_label = if cluster.name.is_empty() {
        strings.t("proxmox.cluster")
    } else {
        cluster.name.as_str()
    };
    canvas.text_fit(
        banner_left,
        banner_baseline,
        Align::Left,
        TITLE,
        (RIGHT_EDGE - right_width - 24.0 - banner_left).max(60.0),
        cluster_label,
    );

    let overflow = total > MAX_TILES;
    let shown = if overflow { MAX_TILES - 1 } else { total };
    let ordered: Vec<&Node> = if overflow {
        let mut list: Vec<&Node> = cluster.nodes.iter().collect();
        list.sort_by_key(|node| match node.online {
            Some(false) => 0_u8,
            None => 1,
            Some(true) => 2,
        });
        list
    } else {
        cluster.nodes.iter().collect()
    };

    let tile_count = if overflow { MAX_TILES } else { shown };
    let (columns, row_count) = match tile_count {
        0..=2 => (tile_count.max(1), 1),
        3 => (3, 1),
        4 => (2, 2),
        5..=6 => (3, 2),
        _ => (3, 3),
    };
    let grid_top = BODY_TOP + BANNER_HEIGHT + GAP;
    let grid_height = HEIGHT - MARGIN - grid_top;
    let tiles = Tile::grid(columns, row_count, grid_top, grid_height);

    for (tile, node) in tiles.iter().zip(ordered.iter().take(shown)) {
        let (color, status_text) = match node.online {
            Some(true) => (GREEN, strings.t("proxmox.online")),
            Some(false) => (RED, strings.t("proxmox.offline")),
            None => (AMBER, strings.t("proxmox.unknown")),
        };
        card(canvas, tile.x, tile.y, tile.w, tile.h, Some(color));
        let left = tile.x + 26.0;
        let avail = (tile.x + tile.w - PAD - left).max(40.0);
        if row_count <= 2 {
            let status_style = DETAIL.color(color);
            let (name_baseline, status_baseline) = two_line_baselines(
                tile.y,
                tile.h,
                TITLE,
                &node.name,
                status_style,
                status_text,
                10.0,
            );
            canvas.text_fit(left, name_baseline, Align::Left, TITLE, avail, &node.name);
            canvas.text_fit(
                left,
                status_baseline,
                Align::Left,
                status_style,
                avail,
                status_text,
            );
        } else {
            let style = TITLE.size(40.0);
            let baseline = cap_center_baseline(tile.y, tile.h, style);
            canvas.circle(
                tile.x + tile.w - PAD - 8.0,
                tile.y + tile.h / 2.0,
                8.0,
                color,
            );
            canvas.text_fit(
                left,
                baseline,
                Align::Left,
                style,
                (avail - 28.0).max(40.0),
                &node.name,
            );
        }
    }

    if overflow {
        let rest = &ordered[shown..];
        let tile = &tiles[shown];
        let overflow_color = rest
            .iter()
            .map(|node| match node.online {
                Some(false) => RED,
                None => AMBER,
                Some(true) => GREEN,
            })
            .max_by_key(|&color| accent_priority(color))
            .unwrap_or(MUTED);
        card(canvas, tile.x, tile.y, tile.w, tile.h, Some(overflow_color));
        let more = strings.tf("proxmox.more", &[("n", &rest.len().to_string())]);
        let style = DETAIL.color(MUTED);
        let left = tile.x + 26.0;
        canvas.text_fit(
            left,
            cap_center_baseline(tile.y, tile.h, style),
            Align::Left,
            style,
            (tile.x + tile.w - PAD - left).max(40.0),
            &more,
        );
    }
}

const fn guest_state_color(state: GuestState) -> Rgb {
    match state {
        GuestState::Running => GREEN,
        GuestState::Migrating => BLUE,
        GuestState::Paused | GuestState::Unknown => AMBER,
        GuestState::Stopped => GREY,
    }
}
