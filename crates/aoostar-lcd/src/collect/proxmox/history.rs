//! Both APIs return overlapping task records. Keep one result per target and
//! operation, plus the most recent successful backup for the age policy.
use std::cmp::Reverse;
use std::collections::HashSet;

use crate::model::proxmox::{Task, TaskKind, TaskResult, Tasks};

pub(super) fn summarize(mut active: Vec<Task>, mut completed: Vec<Task>) -> Tasks {
    active.sort_unstable_by(|a, b| {
        (Reverse(a.started_at), a.kind, &a.target, a.guest_id).cmp(&(
            Reverse(b.started_at),
            b.kind,
            &b.target,
            b.guest_id,
        ))
    });
    // When timestamps tie, an error must not be hidden by a successful task.
    completed.sort_unstable_by(|a, b| completion_key(a).cmp(&completion_key(b)));
    let mut seen = HashSet::new();
    let mut found_success = false;
    // Decide retention while the target strings can still be borrowed.
    let keep: Vec<_> = completed
        .iter()
        .map(|task| {
            let first = seen.insert((task.kind, task.target.as_str()));
            let success = task.kind == TaskKind::Backup
                && task.result == Some(TaskResult::Ok)
                && task.ended_at.is_some();
            let keep = first || (success && !found_success);
            found_success |= success;
            keep
        })
        .collect();
    let recent = completed
        .into_iter()
        .zip(keep)
        .filter_map(|(task, keep)| keep.then_some(task))
        .collect();
    Tasks { active, recent }
}

fn completion_key(task: &Task) -> impl Ord + '_ {
    (
        Reverse((
            task.ended_at.unwrap_or(task.started_at),
            task.started_at,
            task.result,
        )),
        task.kind,
        &task.target,
        task.guest_id,
    )
}
