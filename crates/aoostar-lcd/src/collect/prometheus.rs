//! CI queue depth and oldest queued task age from Prometheus via user-configured `PromQL`.

use anyhow::{Context, anyhow};
use serde_json::Value;

use crate::config::CiConfig;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Queue {
    pub queued: Option<u32>,
    pub oldest_secs: Option<u64>,
}

pub fn fetch(config: &CiConfig) -> anyhow::Result<Queue> {
    let base_url = config
        .prometheus_url
        .as_deref()
        .ok_or_else(|| anyhow!("ci.prometheus_url not configured"))?;
    let queue_query = config
        .queue_query
        .as_deref()
        .filter(|q| !q.trim().is_empty())
        .ok_or_else(|| anyhow!("ci.queue_query not configured"))?;

    let queued = query(base_url, queue_query)?;
    let oldest = match config
        .oldest_query
        .as_deref()
        .filter(|q| !q.trim().is_empty())
    {
        Some(expr) => query(base_url, expr)?,
        None => None,
    };
    Ok(Queue {
        // An empty `sum` means nothing is queued.
        queued: Some(to_count(queued.unwrap_or(0.0))),
        oldest_secs: oldest.map(|secs| secs.max(0.0).round() as u64),
    })
}

fn to_count(value: f64) -> u32 {
    value.max(0.0).round().min(f64::from(u32::MAX)) as u32
}

fn query(base_url: &str, expression: &str) -> anyhow::Result<Option<f64>> {
    let url = format!("{}/api/v1/query", base_url.trim_end_matches('/'));
    let response = super::http_agent()
        .get(url)
        .query("query", expression)
        .call()
        .map_err(|error| anyhow!("prometheus {}", super::describe_http_error(&error)))?;
    if response.status() != ureq::http::StatusCode::OK {
        anyhow::bail!("prometheus HTTP {}", response.status().as_u16());
    }
    let body = super::read_http_body(response).map_err(|error| {
        anyhow!(
            "reading prometheus response: {}",
            super::describe_http_error(&error)
        )
    })?;
    parse_scalar(&body)
}

/// First sample of an instant-vector response; `None` for an empty vector.
pub fn parse_scalar(json: &str) -> anyhow::Result<Option<f64>> {
    let root: Value = serde_json::from_str(json).context("prometheus json")?;
    if root.get("status").and_then(Value::as_str) != Some("success") {
        return Err(anyhow!("prometheus query failed"));
    }
    let Some(first) = root
        .pointer("/data/result")
        .and_then(Value::as_array)
        .and_then(|samples| samples.first())
    else {
        return Ok(None);
    };
    let value = first
        .pointer("/value/1")
        .and_then(Value::as_str)
        .and_then(|text| text.parse::<f64>().ok())
        .filter(|value| value.is_finite())
        .ok_or_else(|| anyhow!("prometheus sample has no numeric value"))?;
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vector_with_value() {
        let json = r#"{"status":"success","data":{"resultType":"vector","result":[{"metric":{},"value":[1792398600.123,"3"]}]}}"#;
        assert_eq!(parse_scalar(json).unwrap(), Some(3.0));
        let fractional =
            r#"{"status":"success","data":{"result":[{"metric":{},"value":[1,"412.5"]}]}}"#;
        assert_eq!(parse_scalar(fractional).unwrap(), Some(412.5));
    }

    #[test]
    fn empty_vector_is_none() {
        let json = r#"{"status":"success","data":{"resultType":"vector","result":[]}}"#;
        assert_eq!(parse_scalar(json).unwrap(), None);
    }

    #[test]
    fn errors_and_nan() {
        assert!(parse_scalar(r#"{"status":"error","error":"bad query"}"#).is_err());
        assert!(parse_scalar("not json").is_err());
        let nan = r#"{"status":"success","data":{"result":[{"metric":{},"value":[1,"NaN"]}]}}"#;
        assert!(parse_scalar(nan).is_err());
    }

    #[test]
    fn counts_are_rounded_and_clamped() {
        assert_eq!(to_count(2.6), 3);
        assert_eq!(to_count(-4.0), 0);
        assert_eq!(to_count(1e20), u32::MAX);
    }

    #[test]
    fn fetches_configured_promql_and_errors_when_unavailable() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let mut seen_queries = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                seen_queries.push(req.lines().next().unwrap_or("").to_owned());
                let body = if req.contains("custom_oldest") {
                    r#"{"status":"success","data":{"result":[{"value":[1,"95"]}]}}"#
                } else {
                    r#"{"status":"success","data":{"result":[{"value":[1,"4"]}]}}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).unwrap();
            }
            seen_queries
        });

        let cfg = CiConfig {
            prometheus_url: Some(format!("http://{addr}")),
            queue_query: Some("sum(custom_queued)".into()),
            oldest_query: Some("max(custom_oldest)".into()),
            ..CiConfig::default()
        };
        let q = fetch(&cfg).unwrap();
        assert_eq!(q.queued, Some(4));
        assert_eq!(q.oldest_secs, Some(95));
        let seen = server.join().unwrap();
        assert!(seen[0].contains("custom_queued"));
        assert!(seen[1].contains("custom_oldest"));

        // 500 error -> redacted HTTP status, no query leak.
        let err_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let err_addr = err_listener.local_addr().unwrap();
        let err_server = thread::spawn(move || {
            let (mut stream, _) = err_listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(
                b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        });
        let http_err_cfg = CiConfig {
            prometheus_url: Some(format!("http://{err_addr}")),
            queue_query: Some("sum(secret_metric)".into()),
            ..CiConfig::default()
        };
        let http_err = fetch(&http_err_cfg).unwrap_err().to_string();
        assert_eq!(http_err, "prometheus HTTP 500");
        assert!(!http_err.contains("secret_metric"));
        err_server.join().unwrap();

        // Closed port -> error.
        let err_cfg = CiConfig {
            prometheus_url: Some("http://127.0.0.1:1".into()),
            queue_query: Some("sum(x)".into()),
            ..CiConfig::default()
        };
        assert!(fetch(&err_cfg).is_err());
    }
}
