//! A read-only client confined to one configured HTTPS origin. Only the transport
//! survives between polls; rotating an API token needs no daemon restart.
use std::path::PathBuf;

use anyhow::{anyhow, ensure};
use serde::{Deserialize, de::DeserializeOwned};
use ureq::http::HeaderValue;
use ureq::tls::{PemItem, RootCerts, TlsConfig, parse_pem};

use crate::collect::file::{Access, read_regular_bounded};
use crate::collect::{build_agent, describe_http_error, http_agent};
use crate::config::proxmox::ProxmoxConfig;
use crate::model::proxmox::Kind;

const MAX_RESPONSE: u64 = 4 * 1024 * 1024;

pub(super) struct Client {
    agent: ureq::Agent,
    base: String,
    kind: Kind,
    token_file: PathBuf,
}

#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}

impl Client {
    pub(super) fn new(config: &ProxmoxConfig) -> anyhow::Result<Self> {
        let agent = if let Some(path) = &config.ca_file {
            let pem = read_regular_bounded(path, "proxmox.ca_file", 512 * 1024, Access::Regular)
                .map_err(anyhow::Error::msg)?;
            let certs = parse_pem(&pem)
                .map(|item| match item {
                    Ok(PemItem::Certificate(cert)) => Ok(cert),
                    _ => Err(anyhow!("proxmox.ca_file: expected PEM certificates")),
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            ensure!(!certs.is_empty(), "proxmox.ca_file: no certificates");
            let tls = TlsConfig::builder()
                .root_certs(RootCerts::from(certs))
                .build();
            build_agent(tls)
        } else {
            http_agent().clone()
        };
        Ok(Self {
            agent,
            base: format!("{}/api2/json", config.url.trim_end_matches('/')),
            kind: config.kind,
            token_file: config.token_file.clone(),
        })
    }

    pub(super) fn get<T: DeserializeOwned>(&self, path: &str) -> anyhow::Result<T> {
        let token = read_regular_bounded(
            &self.token_file,
            "proxmox.token_file",
            4096,
            Access::Private,
        )
        .map_err(anyhow::Error::msg)?;
        let response = self
            .agent
            .get(format!("{}{path}", self.base))
            .header("Authorization", authorization(self.kind, &token)?)
            .header("Accept", "application/json")
            .call()
            .map_err(|e| anyhow!("{}", describe_http_error(&e)))?;
        ensure!(
            response.status().is_success(),
            "unexpected HTTP status {}",
            response.status().as_u16()
        );
        let bytes = response
            .into_body()
            .into_with_config()
            .limit(MAX_RESPONSE)
            .read_to_vec()
            .map_err(|e| anyhow!("{}", describe_http_error(&e)))?;
        let envelope = serde_json::from_slice::<Envelope<T>>(&bytes)
            .map_err(|_| anyhow!("invalid Proxmox response"))?;
        Ok(envelope.data)
    }
}

fn authorization(kind: Kind, token: &[u8]) -> anyhow::Result<HeaderValue> {
    let (prefix, separator) = match kind {
        Kind::Pve => ("PVEAPIToken", '='),
        Kind::Pbs => ("PBSAPIToken", ':'),
    };
    let invalid = || anyhow!("proxmox.token_file: invalid {} token", kind.as_str());
    let raw = std::str::from_utf8(token)
        .map_err(|_| invalid())?
        .trim_end_matches(['\r', '\n']);
    let valid = raw.split_once(separator).is_some_and(|(auth, key)| {
        !key.is_empty()
            && auth.split_once('!').is_some_and(|(user, id)| {
                !id.is_empty()
                    && user
                        .split_once('@')
                        .is_some_and(|(name, realm)| !name.is_empty() && !realm.is_empty())
            })
    });
    ensure!(
        valid && raw.bytes().all(|b| b.is_ascii_graphic()),
        invalid()
    );
    let mut value = HeaderValue::from_str(&format!("{prefix}={raw}")).map_err(|_| invalid())?;
    value.set_sensitive(true);
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_use_product_specific_syntax_and_redact_errors() {
        for (kind, token, expected) in [
            (
                Kind::Pve,
                "panel@pve!id=sample\n",
                "PVEAPIToken=panel@pve!id=sample",
            ),
            (
                Kind::Pbs,
                "panel@pbs!id:sample",
                "PBSAPIToken=panel@pbs!id:sample",
            ),
        ] {
            let value = authorization(kind, token.as_bytes()).unwrap();
            assert_eq!(value, expected);
            assert!(!format!("{value:?}").contains("sample"));
        }
        for token in [
            "sample",
            "user@pve!test:sample",
            "user@pve!test=sample\nX: b",
        ] {
            let err = authorization(Kind::Pve, token.as_bytes()).unwrap_err();
            assert!(!err.to_string().contains("sample"));
        }
    }
}
