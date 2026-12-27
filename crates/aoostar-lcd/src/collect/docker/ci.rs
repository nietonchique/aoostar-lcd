//! CI container classification and pipeline grouping (Woodpecker and Gitea Actions).
//!
//! Only the `CI_*` keys listed in [`parse_ci_env`] are ever read from a
//! container's environment; everything else (which may hold secrets) is
//! dropped immediately.

use std::collections::BTreeMap;

use regex::Regex;
use serde::Deserialize;

use crate::config::{CiConfig, CiProvider, GiteaConfig, WoodpeckerConfig};
use crate::model::Pipeline;

use super::ContainerInfo;

/// The minimal metadata describing one running CI step container.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CiMeta {
    pub provider: String,
    pub repo: String,
    pub number: u64,
    pub branch: String,
    pub step: String,
    pub started: Option<i64>,
}

/// Classification outcome for a single container before inspecting env.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CiMatch {
    /// Woodpecker step container: needs `GET /containers/{id}/json` to read `CI_*` env.
    Woodpecker { step_label: Option<String> },
    /// Gitea Actions job container: metadata already extracted from labels or name regex.
    Gitea(CiMeta),
}

pub struct CiClassifier {
    providers: Vec<CiProvider>,
    woodpecker: WoodpeckerConfig,
    gitea: GiteaConfig,
    gitea_regex: Option<Regex>,
}

impl CiClassifier {
    pub fn new(config: &CiConfig) -> Self {
        let gitea_regex = config
            .gitea
            .name_pattern
            .as_deref()
            .and_then(|pat| Regex::new(pat).ok());
        Self {
            providers: config.providers.clone(),
            woodpecker: config.woodpecker.clone(),
            gitea: config.gitea.clone(),
            gitea_regex,
        }
    }

    pub fn classify(&self, container: &ContainerInfo) -> Option<CiMatch> {
        for provider in &self.providers {
            match provider {
                CiProvider::Woodpecker => {
                    if container.labels.contains_key(&self.woodpecker.id_label) {
                        return Some(CiMatch::Woodpecker {
                            step_label: container.labels.get(&self.woodpecker.step_label).cloned(),
                        });
                    }
                }
                CiProvider::Gitea => {
                    if let Some(meta) = self.classify_gitea(container) {
                        return Some(CiMatch::Gitea(meta));
                    }
                }
            }
        }
        None
    }

    fn classify_gitea(&self, container: &ContainerInfo) -> Option<CiMeta> {
        // Priority 1: explicit configured Gitea labels (never on compose services unless id_label explicitly set).
        if let Some(id_key) = &self.gitea.id_label
            && let Some(task_val) = container
                .labels
                .get(id_key)
                .filter(|v| !v.trim().is_empty())
        {
            let repo = self
                .gitea
                .repo_label
                .as_deref()
                .and_then(|k| container.labels.get(k))
                .filter(|v| !v.trim().is_empty())
                .cloned()
                .unwrap_or_else(|| container.name.clone());
            let step = self
                .gitea
                .step_label
                .as_deref()
                .and_then(|k| container.labels.get(k))
                .cloned()
                .unwrap_or_default();
            let number = task_val.trim().parse::<u64>().unwrap_or(0);
            return Some(CiMeta {
                provider: "gitea".to_owned(),
                repo,
                number,
                branch: String::new(),
                step,
                started: (container.created > 0).then_some(container.created),
            });
        }

        // Priority 2: strict full-match regex on container name, outside Docker Compose.
        if container.project.is_some() {
            return None;
        }
        let regex = self.gitea_regex.as_ref()?;
        let caps = regex.captures(&container.name)?;
        let full = caps.get(0)?;
        if full.start() != 0 || full.end() != container.name.len() {
            return None;
        }
        let task = caps
            .name("task")
            .and_then(|m| m.as_str().parse::<u64>().ok())?;
        let workflow = caps.name("workflow")?.as_str().trim();
        let job = caps.name("job")?.as_str().trim();
        if workflow.is_empty() || job.is_empty() {
            return None;
        }
        Some(CiMeta {
            provider: "gitea".to_owned(),
            repo: workflow.to_owned(),
            number: task,
            branch: String::new(),
            step: job.to_owned(),
            started: (container.created > 0).then_some(container.created),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawInspect {
    #[serde(default)]
    config: Option<RawInspectConfig>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawInspectConfig {
    #[serde(default)]
    env: Option<Vec<String>>,
}

/// Extracts Woodpecker [`CiMeta`] from a `GET /containers/{id}/json` body.
/// `None` when the container is not a pipeline step (no `CI_REPO`).
pub fn parse_ci_env(inspect_json: &str) -> Option<CiMeta> {
    let inspect: RawInspect = serde_json::from_str(inspect_json).ok()?;
    let env = inspect.config?.env?;
    let mut repo = None;
    let mut number = 0u64;
    let mut started = None;
    let mut step = None;
    let mut branch = None;
    for entry in &env {
        let Some((key, value)) = entry.split_once('=') else {
            continue;
        };
        match key {
            "CI_REPO" if !value.is_empty() => repo = Some(value),
            "CI_PIPELINE_NUMBER" => number = value.parse().unwrap_or(0),
            "CI_PIPELINE_STARTED" => started = value.parse().ok().filter(|&t| t > 0),
            "CI_STEP_NAME" => step = Some(value),
            "CI_COMMIT_BRANCH" => branch = Some(value),
            _ => {}
        }
    }
    let repo = repo?;
    Some(CiMeta {
        provider: "woodpecker".to_owned(),
        repo: repo.to_owned(),
        number,
        branch: branch.unwrap_or_default().to_owned(),
        step: step.unwrap_or_default().to_owned(),
        started,
    })
}

/// Groups running step containers by `(provider, repo, number)`, oldest first.
pub fn group_pipelines(steps: &[CiMeta]) -> Vec<Pipeline> {
    let mut groups: BTreeMap<(&str, &str, u64), Pipeline> = BTreeMap::new();
    for step in steps {
        let pipeline = groups
            .entry((step.provider.as_str(), step.repo.as_str(), step.number))
            .or_insert_with(|| Pipeline {
                provider: step.provider.clone(),
                repo: step.repo.clone(),
                number: step.number,
                ..Pipeline::default()
            });
        if pipeline.branch.is_empty() {
            pipeline.branch.clone_from(&step.branch);
        }
        if !step.step.is_empty() && !pipeline.steps.contains(&step.step) {
            pipeline.steps.push(step.step.clone());
        }
        if let Some(started) = step.started
            && (pipeline.started_at == 0 || started < pipeline.started_at)
        {
            pipeline.started_at = started;
        }
    }
    let mut pipelines: Vec<Pipeline> = groups.into_values().collect();
    // Pipelines with an unknown start time sort last.
    let age_key = |pipeline: &Pipeline| match pipeline.started_at {
        0 => i64::MAX,
        started => started,
    };
    pipelines.sort_by(|a, b| {
        age_key(a)
            .cmp(&age_key(b))
            .then_with(|| a.provider.cmp(&b.provider))
            .then_with(|| a.repo.cmp(&b.repo))
            .then_with(|| a.number.cmp(&b.number))
    });
    pipelines
}

/// `owner/project` -> `CI project`.
pub fn ci_display_name(repo: &str) -> String {
    format!("CI {}", repo.rsplit('/').next().unwrap_or(repo))
}
