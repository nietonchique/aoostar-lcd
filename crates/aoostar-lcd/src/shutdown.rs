//! Shutdown/reboot progress display: `aoostar-lcd shutdown`.
//!
//! Run from `ExecStopPost` while systemd tears the system down. It shows the
//! watched services stopping — how many have stopped, which are still up,
//! how many containers remain — once per second, for up to `max_secs`. With
//! no shutdown job pending (a manual unit stop or a deploy restart) it just
//! switches the panel off. A poweroff ends with the panel dark; after a reboot
//! the last frame stays on until the startup page replaces it after boot.

use std::time::{Duration, Instant};

use anyhow::Context;

use crate::collect::{docker, systemd};
use crate::config::{Config, SourceId};

/// One frame per second; a failing source keeps its last known value.
const POLL: Duration = Duration::from_secs(1);

/// How many watched services have stopped and which have not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    pub total: usize,
    pub stopped: usize,
    /// Watched services systemd does not yet report inactive or failed.
    pub pending: Vec<String>,
    /// Watched services in the `failed` state.
    pub failed: Vec<String>,
}

/// Progress of the watched services from the latest systemd state.
/// Only `inactive` and `failed` count as stopped (`deactivating`, `active`,
/// `activating`, etc. remain pending); `failed` units are also recorded in `failed`.
pub fn progress(state: &systemd::SystemdState) -> Progress {
    let mut watched: Vec<&systemd::UnitState> =
        state.stacks.iter().chain(state.units.iter()).collect();
    watched.sort_by(|a, b| a.subject.cmp(&b.subject));
    let pending: Vec<String> = watched
        .iter()
        .filter(|unit| unit.active != "inactive" && unit.active != "failed")
        .map(|unit| unit.subject.clone())
        .collect();
    let failed = watched
        .iter()
        .filter(|unit| unit.active == "failed")
        .map(|unit| unit.subject.clone())
        .collect();
    Progress {
        total: watched.len(),
        stopped: watched.len() - pending.len(),
        pending,
        failed,
    }
}

pub fn run(config: &Config, max_secs: u64) -> anyhow::Result<()> {
    let systemd_enabled = config.source_enabled(SourceId::Systemd);
    let docker_enabled = config.source_enabled(SourceId::Docker);

    if !systemd_enabled && !docker_enabled {
        return crate::switch_off(config);
    }

    let target = if systemd_enabled {
        let Some(target) = systemd::shutdown_target() else {
            // Nothing is shutting down: a manual stop or a deploy restart.
            return crate::switch_off(config);
        };
        target
    } else {
        systemd::Target::Poweroff
    };

    let strings = crate::render::i18n::I18n::load(config)?;
    let mut screen = crate::open_screen(config)?;
    let started = Instant::now();
    let deadline = started + Duration::from_secs(max_secs);
    let mut last = Progress::default();
    let mut have_state = false;
    let mut containers: Option<u32> = None;

    while Instant::now() < deadline {
        let tick = Instant::now();
        let mut systemd_fresh = false;
        if systemd_enabled && let Ok(state) = systemd::read(&config.services, Some(deadline)) {
            last = progress(&state);
            have_state = true;
            systemd_fresh = true;
        }
        if docker_enabled
            && Instant::now() < deadline
            && let Ok(running) =
                docker::running_count(&config.services.docker_socket, Some(deadline))
        {
            containers = Some(running);
        }
        let done = if systemd_enabled {
            systemd_fresh && last.pending.is_empty()
        } else {
            containers == Some(0)
        };
        let frame = crate::render::shutdown_page(
            target,
            &strings,
            &last,
            have_state,
            containers,
            started.elapsed().as_secs(),
            done,
        );
        screen.send_image(&frame).context("sending frame")?;
        if done || Instant::now() >= deadline {
            break;
        }
        let sleep_for = POLL
            .saturating_sub(tick.elapsed())
            .min(deadline.saturating_duration_since(Instant::now()));
        if !sleep_for.is_zero() {
            std::thread::sleep(sleep_for);
        }
    }

    if target == systemd::Target::Poweroff {
        screen.off().context("switching LCD off")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collect::systemd::{SystemdState, UnitState};

    fn unit(subject: &str, active: &str) -> UnitState {
        UnitState {
            subject: subject.into(),
            load: "loaded".into(),
            active: active.into(),
            since: None,
            job: false,
        }
    }

    #[test]
    fn only_inactive_and_failed_count_as_stopped() {
        let state = SystemdState {
            stacks: vec![
                unit("a-active", "active"),
                unit("b-deactivating", "deactivating"),
                unit("c-inactive", "inactive"),
                unit("d-failed", "failed"),
            ],
            ..SystemdState::default()
        };
        let p = progress(&state);
        assert_eq!(p.total, 4);
        assert_eq!(p.stopped, 2);
        assert_eq!(p.pending, ["a-active", "b-deactivating"]);
        assert_eq!(p.failed, ["d-failed"]);
    }
}
