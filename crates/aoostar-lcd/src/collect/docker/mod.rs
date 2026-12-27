//! Docker Engine API over its unix socket: container health, CI pipelines
//! (Woodpecker / Gitea Actions), and the container id -> display name map.

mod ci;

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use serde::Deserialize;

use crate::config::CiConfig;
use crate::model::Pipeline;

pub use ci::{CiClassifier, CiMatch, CiMeta, ci_display_name, group_pipelines, parse_ci_env};

const IO_TIMEOUT: Duration = Duration::from_secs(3);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RESPONSE: u64 = 32 * 1024 * 1024;

pub const COMPOSE_PROJECT_LABEL: &str = "com.docker.compose.project";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerHealth {
    /// Running, healthy or without a health check.
    Ok,
    /// Running but its health check has not passed yet.
    Starting,
    Unhealthy,
    Restarting,
    /// Created, exited, paused, ...
    Stopped,
}

#[derive(Debug, Clone)]
pub struct ContainerInfo {
    pub id: String,
    pub name: String,
    pub running: bool,
    pub health: ContainerHealth,
    /// `com.docker.compose.project` label.
    pub project: Option<String>,
    /// Container labels from Docker Engine API.
    pub labels: HashMap<String, String>,
    /// True when classified as an ephemeral CI job container by an enabled CI provider.
    pub ci_step: bool,
    /// Unix seconds.
    pub created: i64,
}

impl ContainerInfo {
    /// Subject used for problems: compose project, else container name.
    pub fn subject(&self) -> &str {
        self.project.as_deref().unwrap_or(&self.name)
    }
}

#[derive(Debug, Clone, Default)]
pub struct DockerState {
    pub containers: Vec<ContainerInfo>,
    pub pipelines: Vec<Pipeline>,
    /// Container id -> display name.
    pub names: HashMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawContainer {
    id: String,
    #[serde(default)]
    names: Vec<String>,
    #[serde(default)]
    state: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    labels: Option<HashMap<String, String>>,
    #[serde(default)]
    created: i64,
}

/// Generic Docker Engine container list parser (no CI-provider-specific logic).
pub fn parse_containers(json: &str) -> anyhow::Result<Vec<ContainerInfo>> {
    let raw: Vec<RawContainer> = serde_json::from_str(json).context("docker container list")?;
    Ok(raw
        .into_iter()
        .map(|container| {
            let labels = container.labels.unwrap_or_default();
            let name = container
                .names
                .first()
                .map(|name| name.trim_start_matches('/').to_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| container.id.chars().take(12).collect());
            ContainerInfo {
                running: container.state == "running",
                health: classify_health(&container.state, &container.status),
                project: labels
                    .get(COMPOSE_PROJECT_LABEL)
                    .filter(|project| !project.is_empty())
                    .cloned(),
                labels,
                ci_step: false,
                created: container.created,
                id: container.id,
                name,
            }
        })
        .collect())
}

/// `state` is the Engine API state, `status` the human string such as
/// `Up 21 hours (unhealthy)` or `Up 3 seconds (health: starting)`.
pub fn classify_health(state: &str, status: &str) -> ContainerHealth {
    match state {
        "restarting" => ContainerHealth::Restarting,
        "running" if status.contains("(unhealthy)") => ContainerHealth::Unhealthy,
        "running" if status.contains("(health: starting)") => ContainerHealth::Starting,
        "running" => ContainerHealth::Ok,
        _ => ContainerHealth::Stopped,
    }
}

/// Running container count without the per-container CI inspection. Used by
/// the shutdown page, which keeps polling while the daemon itself goes away.
pub fn running_count(socket: &Path, deadline: Option<Instant>) -> anyhow::Result<u32> {
    let body = get(socket, "/containers/json?all=1", deadline)?;
    let containers = parse_containers(&String::from_utf8_lossy(&body))?;
    Ok(containers
        .iter()
        .filter(|container| container.running)
        .count() as u32)
}

pub struct Docker {
    socket: PathBuf,
    classifier: CiClassifier,
    /// Container id -> confirmed Woodpecker metadata (`Some(None)` = confirmed
    /// absence of `CI_REPO`; transport errors are not cached so they retry).
    cache: HashMap<String, Option<CiMeta>>,
}

impl Docker {
    pub fn new(socket: &Path, ci: &CiConfig) -> Self {
        Self {
            socket: socket.to_owned(),
            classifier: CiClassifier::new(ci),
            cache: HashMap::new(),
        }
    }

    pub fn refresh(&mut self) -> anyhow::Result<DockerState> {
        let body = get(&self.socket, "/containers/json?all=1", None).context("docker list")?;
        let mut containers = parse_containers(&String::from_utf8_lossy(&body))?;

        let live: HashSet<String> = containers.iter().map(|c| c.id.clone()).collect();
        self.cache.retain(|id, _| live.contains(id));

        let mut steps = Vec::new();
        let mut names = HashMap::with_capacity(containers.len());
        for container in &mut containers {
            let mut display = container.name.clone();
            // Classify CI jobs BEFORE checking `running`, so restarting or
            // unhealthy ephemeral jobs are still marked `ci_step = true`.
            if let Some(matched) = self.classifier.classify(container) {
                container.ci_step = true;
                if container.running {
                    match matched {
                        CiMatch::Woodpecker { step_label } => {
                            if !self.cache.contains_key(&container.id)
                                && let Ok(parsed) = self.inspect(&container.id)
                            {
                                self.cache.insert(container.id.clone(), parsed);
                            }
                            if let Some(Some(meta)) = self.cache.get(&container.id) {
                                display = ci_display_name(&meta.repo);
                                let mut step = meta.clone();
                                if step.step.is_empty() {
                                    step.step = step_label.unwrap_or_default();
                                }
                                if step.started.is_none() && container.created > 0 {
                                    step.started = Some(container.created);
                                }
                                steps.push(step);
                            }
                        }
                        CiMatch::Gitea(meta) => {
                            display = ci_display_name(&meta.repo);
                            steps.push(meta);
                        }
                    }
                }
            }
            names.insert(container.id.clone(), display);
        }

        Ok(DockerState {
            containers,
            pipelines: group_pipelines(&steps),
            names,
        })
    }

    /// Returns `Ok(Some(meta))` when `CI_REPO` is present, `Ok(None)` when the
    /// container responded cleanly without `CI_REPO`, and `Err` on transport failure.
    fn inspect(&self, id: &str) -> anyhow::Result<Option<CiMeta>> {
        if !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(None);
        }
        let body = get(&self.socket, &format!("/containers/{id}/json"), None)?;
        Ok(parse_ci_env(&String::from_utf8_lossy(&body)))
    }
}

/// Minimal HTTP/1.0 GET over the Docker socket; returns the body of a 200.
fn get(socket: &Path, path: &str, deadline: Option<Instant>) -> anyhow::Result<Vec<u8>> {
    let started = Instant::now();
    let total_deadline = match deadline {
        Some(limit) => limit.min(started + TOTAL_TIMEOUT),
        None => started + TOTAL_TIMEOUT,
    };
    let remaining_io = || -> anyhow::Result<Duration> {
        let rem = total_deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            bail!("docker response too slow");
        }
        Ok(rem.min(IO_TIMEOUT))
    };

    let io_timeout = remaining_io()?;
    let mut stream =
        UnixStream::connect(socket).with_context(|| format!("connecting {}", socket.display()))?;
    stream.set_read_timeout(Some(io_timeout))?;
    stream.set_write_timeout(Some(io_timeout))?;
    write!(
        stream,
        "GET {path} HTTP/1.0\r\nHost: docker\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    )?;

    let mut raw = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        stream.set_read_timeout(Some(remaining_io()?))?;
        let read = match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        raw.extend_from_slice(&chunk[..read]);
        if raw.len() as u64 > MAX_RESPONSE {
            bail!("docker response too large");
        }
        if Instant::now() >= total_deadline {
            bail!("docker response too slow");
        }
    }
    let (status, body) = parse_http_response(&raw)?;
    if status != 200 {
        bail!("docker HTTP {status}");
    }
    Ok(body)
}

/// Splits a raw HTTP/1.x response into status code and decoded body.
pub fn parse_http_response(raw: &[u8]) -> anyhow::Result<(u16, Vec<u8>)> {
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| anyhow!("malformed HTTP response"))?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let body = &raw[split + 4..];
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| anyhow!("malformed HTTP status line"))?;
    let chunked = lines.any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.trim().eq_ignore_ascii_case("chunked")
        })
    });
    let body = if chunked {
        decode_chunked(body)?
    } else {
        body.to_vec()
    };
    Ok((status, body))
}

fn decode_chunked(mut data: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len());
    loop {
        let line_end = data
            .windows(2)
            .position(|window| window == b"\r\n")
            .ok_or_else(|| anyhow!("truncated chunked body"))?;
        let size_text = String::from_utf8_lossy(&data[..line_end]);
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16).context("bad chunk size")?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if data.len() < size {
            bail!("truncated chunk");
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        data = data.strip_prefix(b"\r\n").unwrap_or(data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CiProvider, GiteaConfig};

    const LIST: &str = r#"[
{"Id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","Names":["/shop-web-1"],"State":"running","Status":"Up 21 hours (healthy)","Created":1790000000,
 "Labels":{"com.docker.compose.project":"shop"}},
{"Id":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","Names":["/shop-db-1"],"State":"running","Status":"Up 21 hours (unhealthy)","Created":1790000000,
 "Labels":{"com.docker.compose.project":"shop"}},
{"Id":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","Names":["/worker"],"State":"restarting","Status":"Restarting (1) 5 seconds ago","Created":1790000000,"Labels":null},
{"Id":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd","Names":["/cache"],"State":"running","Status":"Up 3 seconds (health: starting)","Created":1790000000,"Labels":{}},
{"Id":"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee","Names":["/old"],"State":"exited","Status":"Exited (0) 2 days ago","Created":1790000000,"Labels":{}},
{"Id":"ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff","Names":["/wp_01abc"],"State":"running","Status":"Up 2 minutes","Created":1792000000,
 "Labels":{"wp_uuid":"01abc","wp_step":"fast"}}
]"#;

    #[test]
    fn container_list_is_classified() {
        let containers = parse_containers(LIST).unwrap();
        let health: Vec<_> = containers.iter().map(|c| c.health).collect();
        assert_eq!(
            health,
            [
                ContainerHealth::Ok,
                ContainerHealth::Unhealthy,
                ContainerHealth::Restarting,
                ContainerHealth::Starting,
                ContainerHealth::Stopped,
                ContainerHealth::Ok,
            ]
        );
        assert_eq!(containers.iter().filter(|c| c.running).count(), 4);
        assert_eq!(containers[0].subject(), "shop");
        assert_eq!(containers[2].subject(), "worker");
        assert_eq!(containers[2].name, "worker");
        // parse_containers stays generic; CI classification happens via CiClassifier.
        assert!(!containers[5].ci_step);
        let classifier = CiClassifier::new(&CiConfig::default());
        assert!(matches!(
            classifier.classify(&containers[5]),
            Some(CiMatch::Woodpecker { step_label: Some(ref s) }) if s == "fast"
        ));
        assert!(classifier.classify(&containers[0]).is_none());
    }

    #[test]
    fn gitea_classifier_matches_strict_pattern_and_ignores_compose_runners() {
        let cfg = CiConfig {
            providers: vec![CiProvider::Woodpecker, CiProvider::Gitea],
            gitea: GiteaConfig {
                name_pattern: Some(
                    r"^GITEA-ACTIONS-TASK-(?P<task>[0-9]+)-WORKFLOW-(?P<workflow>.+?)-JOB-(?P<job>.+)-[[:xdigit:]]+$"
                        .into(),
                ),
                ..GiteaConfig::default()
            },
            ..CiConfig::default()
        };
        let classifier = CiClassifier::new(&cfg);
        let list = r#"[
{"Id":"1111111111111111111111111111111111111111111111111111111111111111",
 "Names":["/GITEA-ACTIONS-TASK-430-WORKFLOW-Example-CI-JOB-fast-deadbeef"],"State":"running","Status":"Up 2 minutes","Created":1792000100,"Labels":{}},
{"Id":"2222222222222222222222222222222222222222222222222222222222222222",
 "Names":["/GITEA-ACTIONS-TASK-prefix-only"],"State":"running","Status":"Up 2 minutes","Created":1792000100,"Labels":{}},
{"Id":"3333333333333333333333333333333333333333333333333333333333333333",
 "Names":["/GITEA-ACTIONS-TASK-99-WORKFLOW-Fake-JOB-x-abcd"],"State":"running","Status":"Up 2 minutes","Created":1792000100,
 "Labels":{"com.docker.compose.project":"gitea-runner"}},
{"Id":"4444444444444444444444444444444444444444444444444444444444444444",
 "Names":["/GITEA-ACTIONS-TASK-431-WORKFLOW-Example-CI-JOB-lint-cafe"],"State":"restarting","Status":"Restarting","Created":1792000200,"Labels":{}}
]"#;
        let containers = parse_containers(list).unwrap();
        let matched = classifier.classify(&containers[0]).unwrap();
        assert_eq!(
            matched,
            CiMatch::Gitea(CiMeta {
                provider: "gitea".into(),
                repo: "Example-CI".into(),
                number: 430,
                branch: String::new(),
                step: "fast".into(),
                started: Some(1_792_000_100),
            })
        );
        // Prefix-only name is rejected.
        assert!(classifier.classify(&containers[1]).is_none());
        // Compose-managed runner is never treated as an ephemeral CI job.
        assert!(classifier.classify(&containers[2]).is_none());
        // Restarting job is still classified as a CI job.
        assert!(matches!(
            classifier.classify(&containers[3]),
            Some(CiMatch::Gitea(_))
        ));
    }

    #[test]
    fn ci_env_reads_only_known_keys() {
        let inspect = r#"{"Id":"x","Config":{"Env":[
"PATH=/usr/bin","CI_REPO=acme/web","CI_PIPELINE_NUMBER=430","CI_PIPELINE_STARTED=1792000100",
"CI_STEP_NAME=fast","CI_COMMIT_BRANCH=feature/x","DB_SECRET=hunter2","MALFORMED"]}}"#;
        let meta = parse_ci_env(inspect).unwrap();
        assert_eq!(
            meta,
            CiMeta {
                provider: "woodpecker".into(),
                repo: "acme/web".into(),
                number: 430,
                branch: "feature/x".into(),
                step: "fast".into(),
                started: Some(1_792_000_100),
            }
        );
        assert!(parse_ci_env(r#"{"Config":{"Env":["PATH=/bin"]}}"#).is_none());
        assert!(parse_ci_env(r#"{"Config":{"Env":null}}"#).is_none());
        assert!(parse_ci_env("garbage").is_none());
    }

    fn step(provider: &str, repo: &str, number: u64, name: &str, started: Option<i64>) -> CiMeta {
        CiMeta {
            provider: provider.into(),
            repo: repo.into(),
            number,
            branch: "main".into(),
            step: name.into(),
            started,
        }
    }

    #[test]
    fn steps_group_into_pipelines_oldest_first() {
        let steps = [
            step("woodpecker", "acme/web", 430, "fast", Some(1_792_000_300)),
            step("woodpecker", "acme/web", 430, "slow", Some(1_792_000_100)),
            step("woodpecker", "acme/web", 430, "slow", Some(1_792_000_100)),
            step("gitea", "acme/web", 430, "build", Some(1_792_000_050)),
            step("woodpecker", "core/hub", 12, "build", Some(1_792_000_000)),
            step("woodpecker", "acme/web", 431, "fast", None),
        ];
        let pipelines = group_pipelines(&steps);
        assert_eq!(pipelines.len(), 4);
        assert_eq!(pipelines[0].repo, "core/hub");
        // Same repo & number under different providers stay separate.
        assert_eq!(pipelines[1].provider, "gitea");
        assert_eq!(pipelines[1].number, 430);
        assert_eq!(pipelines[2].provider, "woodpecker");
        assert_eq!(pipelines[2].number, 430);
        assert_eq!(pipelines[2].steps, ["fast", "slow"]);
        assert_eq!(pipelines[2].started_at, 1_792_000_100);
        // Unknown start time sorts last.
        assert_eq!(pipelines[3].number, 431);
    }

    #[test]
    fn ci_names_use_repo_basename() {
        assert_eq!(ci_display_name("acme/web"), "CI web");
        assert_eq!(ci_display_name("solo"), "CI solo");
    }

    #[test]
    fn http_response_plain_and_chunked() {
        let plain = b"HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n[1,2]";
        assert_eq!(
            parse_http_response(plain).unwrap(),
            (200, b"[1,2]".to_vec())
        );

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\n[1,\r\n2\r\n2]\r\n0\r\n\r\n";
        assert_eq!(
            parse_http_response(chunked).unwrap(),
            (200, b"[1,2]".to_vec())
        );

        let missing = b"HTTP/1.0 404 Not Found\r\n\r\n{\"message\":\"no such container\"}";
        assert_eq!(parse_http_response(missing).unwrap().0, 404);
        assert!(parse_http_response(b"garbage").is_err());
        assert!(
            parse_http_response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n")
                .is_err()
        );
    }

    #[test]
    fn docker_socket_handles_two_providers_transient_inspect_and_runner_health() {
        use std::os::unix::net::UnixListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::thread;

        let sock_path = std::env::temp_dir().join(format!(
            "aoostar-lcd-docker-test-{}.sock",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();
        let inspect_calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&inspect_calls);

        let list_body = r#"[
{"Id":"1111111111111111111111111111111111111111111111111111111111111111","Names":["/wp_1"],"State":"running","Status":"Up 2m","Created":1792000100,"Labels":{"wp_uuid":"u1","wp_step":"test"}},
{"Id":"2222222222222222222222222222222222222222222222222222222222222222","Names":["/GITEA-ACTIONS-TASK-42-WORKFLOW-App-CI-JOB-build-a1b2"],"State":"running","Status":"Up 1m","Created":1792000200,"Labels":{}},
{"Id":"3333333333333333333333333333333333333333333333333333333333333333","Names":["/GITEA-ACTIONS-TASK-43-WORKFLOW-App-CI-JOB-flaky-c3d4"],"State":"restarting","Status":"Restarting","Created":1792000250,"Labels":{}},
{"Id":"4444444444444444444444444444444444444444444444444444444444444444","Names":["/GITEA-ACTIONS-TASK-prefix-only"],"State":"running","Status":"Up 1m (unhealthy)","Created":1792000260,"Labels":{}},
{"Id":"5555555555555555555555555555555555555555555555555555555555555555","Names":["/runner-daemon"],"State":"running","Status":"Up 1d (unhealthy)","Created":1792000000,"Labels":{"com.docker.compose.project":"gitea-runner"}}
]"#;
        let inspect_body = r#"{"Config":{"Env":["CI_REPO=org/App-CI","CI_PIPELINE_NUMBER=42","CI_STEP_NAME=test","CI_PIPELINE_STARTED=1792000100","SECRET_TOKEN=must-not-leak"]}}"#;

        let server = thread::spawn(move || {
            // 2 refresh rounds: round 1 = list + inspect(500 transient), round 2 = list + inspect(200).
            for _ in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req_bytes = Vec::new();
                let mut buf = [0u8; 1024];
                while !req_bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = stream.read(&mut buf).unwrap();
                    if n == 0 {
                        break;
                    }
                    req_bytes.extend_from_slice(&buf[..n]);
                }
                let req = String::from_utf8_lossy(&req_bytes);
                let first = req.lines().next().unwrap_or("");
                if first.contains("/containers/json") {
                    let resp = format!(
                        "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{list_body}",
                        list_body.len()
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                } else {
                    let attempt = calls_ref.fetch_add(1, Ordering::SeqCst);
                    if attempt == 0 {
                        stream
                            .write_all(
                                b"HTTP/1.0 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n",
                            )
                            .unwrap();
                    } else {
                        let resp = format!(
                            "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{inspect_body}",
                            inspect_body.len()
                        );
                        stream.write_all(resp.as_bytes()).unwrap();
                    }
                }
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
        });

        let ci_cfg = CiConfig {
            providers: vec![CiProvider::Woodpecker, CiProvider::Gitea],
            gitea: GiteaConfig {
                name_pattern: Some(
                    r"^GITEA-ACTIONS-TASK-(?P<task>[0-9]+)-WORKFLOW-(?P<workflow>.+?)-JOB-(?P<job>.+)-[[:xdigit:]]+$"
                        .into(),
                ),
                ..GiteaConfig::default()
            },
            ..CiConfig::default()
        };
        let mut docker = Docker::new(&sock_path, &ci_cfg);

        // Round 1: Woodpecker inspect fails transiently -> Gitea pipeline still shown; restarting job marked ci_step.
        let s1 = docker.refresh().unwrap();
        assert_eq!(s1.pipelines.len(), 1);
        assert_eq!(s1.pipelines[0].provider, "gitea");
        assert!(
            s1.containers
                .iter()
                .find(|c| c.name.contains("TASK-43"))
                .unwrap()
                .ci_step
        );
        assert!(
            !s1.containers
                .iter()
                .find(|c| c.name == "GITEA-ACTIONS-TASK-prefix-only")
                .unwrap()
                .ci_step
        );
        assert!(
            !s1.containers
                .iter()
                .find(|c| c.name == "runner-daemon")
                .unwrap()
                .ci_step
        );

        // Round 2: Transient error was NOT cached -> retries and succeeds; both providers with #42 stay separate.
        let s2 = docker.refresh().unwrap();
        assert_eq!(inspect_calls.load(Ordering::SeqCst), 2);
        assert_eq!(s2.pipelines.len(), 2);
        let serialized = serde_json::to_string(&s2.pipelines).unwrap();
        assert!(!serialized.contains("must-not-leak"));

        server.join().unwrap();
        let _ = std::fs::remove_file(&sock_path);
    }
}
