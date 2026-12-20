use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use crate::config::ServerConfig;
use crate::model::DestinationInfo;

#[derive(Clone)]
pub struct DokployClient {
    http: reqwest::Client,
    base_url: String,
    api_key: String,
}

impl DokployClient {
    pub fn new(cfg: &ServerConfig) -> Result<Self> {
        let base = cfg.base_url.trim().trim_end_matches('/').to_string();
        if base.is_empty() {
            bail!("server.base_url is not configured");
        }
        if cfg.api_key.trim().is_empty() {
            bail!("server.api_key is not configured");
        }
        let mut builder = reqwest::Client::builder()
            .user_agent(concat!("dokploy-backuper/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(180));
        if cfg.insecure_tls {
            builder = builder.danger_accept_invalid_certs(true);
        }
        let http = builder.build().context("building HTTP client")?;
        Ok(Self {
            http,
            base_url: base,
            api_key: cfg.api_key.trim().to_string(),
        })
    }

    fn procedure_url(&self, procedure: &str) -> String {
        format!("{}/api/trpc/{}", self.base_url, procedure)
    }

    /// tRPC query (HTTP GET). Input is sent as `?input=<urlencoded {"json": input}>`,
    /// which is what tRPC v10+ superjson clients send.
    pub async fn query(&self, procedure: &str, input: Option<&Value>) -> Result<Value> {
        let url = match input {
            Some(v) if !v.is_null() => {
                let encoded = serde_json::to_string(&json!({ "json": v }))?;
                format!(
                    "{}?input={}",
                    self.procedure_url(procedure),
                    percent_encode(&encoded)
                )
            }
            _ => self.procedure_url(procedure),
        };
        let resp = self
            .http
            .get(&url)
            .header("x-api-key", &self.api_key)
            .header("accept", "application/json")
            .send()
            .await
            .with_context(|| format!("GET {procedure}"))?;
        self.handle(resp, procedure).await
    }

    pub async fn mutate(&self, procedure: &str, input: &Value) -> Result<Value> {
        let body = json!({ "json": input }).to_string();
        let resp = self
            .http
            .post(self.procedure_url(procedure))
            .header("x-api-key", &self.api_key)
            .header("accept", "application/json")
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .with_context(|| format!("POST {procedure}"))?;
        self.handle(resp, procedure).await
    }

    async fn handle(&self, resp: reqwest::Response, procedure: &str) -> Result<Value> {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
            if let Some(err) = extract_error(&parsed) {
                return Err(anyhow!("Dokploy {procedure} error ({status}): {err}"));
            }
            if status.is_success() {
                return Ok(extract_data(parsed));
            }
        }
        if status.is_success() {
            return Ok(Value::Null);
        }
        let snippet: String = text.chars().take(400).collect();
        Err(anyhow!(
            "Dokploy {procedure} returned HTTP {status}: {snippet}"
        ))
    }

    pub async fn destination_all(&self) -> Result<Vec<DestinationInfo>> {
        let mut last_err: Option<anyhow::Error> = None;
        // Older/newer Dokploy versions may name this procedure differently.
        for procedure in ["destination.all", "destination.get", "destination.list"] {
            match self.query(procedure, None).await {
                Ok(v) => {
                    let dests: Vec<DestinationInfo> = value_to_vec(&v)
                        .iter()
                        .filter_map(parse_destination)
                        .collect();
                    return Ok(dests);
                }
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow!("cannot list destinations")))
    }

    pub async fn project_all(&self) -> Result<Value> {
        self.query("project.all", None).await
    }

    pub async fn service_one(&self, router: &str, id_field: &str, id: &str) -> Result<Value> {
        let procedure = format!("{router}.one");
        self.query(&procedure, Some(&json!({ id_field: id })))
            .await
    }

    pub async fn volume_backups_list(
        &self,
        volume_backup_type: &str,
        id: &str,
    ) -> Result<Vec<Value>> {
        let v = self
            .query(
                "volumeBackups.list",
                Some(&json!({ "id": id, "volumeBackupType": volume_backup_type })),
            )
            .await?;
        Ok(value_to_vec(&v))
    }

    /// Fallback listing via Dokploy's rclone-based API (returns `Path`, `Name`, `Size`, `IsDir`, `ModTime`).
    pub async fn backup_list_files_by_backup_id(&self, backup_id: &str) -> Result<Vec<Value>> {
        let v = self
            .query(
                "backup.listBackupFilesByBackupId",
                Some(&json!({ "backupId": backup_id })),
            )
            .await?;
        Ok(value_to_vec(&v))
    }

    /// Presigned download URL (valid ~15 minutes), generated server-side by Dokploy.
    pub async fn get_download_url(&self, backup_id: &str, file_name: &str) -> Result<String> {
        let v = self
            .mutate(
                "backup.getDownloadUrl",
                &json!({ "backupId": backup_id, "fileName": file_name }),
            )
            .await?;
        if let Some(url) = v.as_str() {
            return Ok(url.to_string());
        }
        if let Some(url) = v.get("url").and_then(|u| u.as_str()) {
            return Ok(url.to_string());
        }
        bail!("unexpected getDownloadUrl response: {v}");
    }
}

fn extract_error(v: &Value) -> Option<String> {
    let node = if let Some(arr) = v.as_array() {
        arr.first()?
    } else {
        v
    };
    let err = node.get("error")?;
    if err.is_null() {
        return None;
    }
    let msg = err
        .get("message")
        .and_then(|m| m.as_str())
        .map(|s| s.to_string())
        .or_else(|| {
            err.get("json")
                .and_then(|j| j.get("message"))
                .and_then(|m| m.as_str())
                .map(|s| s.to_string())
        })
        .or_else(|| {
            err.get("data")
                .and_then(|j| j.get("code"))
                .and_then(|m| m.as_str())
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| err.to_string());
    Some(msg)
}

fn extract_data(v: Value) -> Value {
    let node = match v {
        Value::Array(mut arr) => {
            if arr.is_empty() {
                return Value::Null;
            }
            arr.remove(0)
        }
        other => other,
    };
    let Some(result) = node.get("result") else {
        return node;
    };
    let Some(data) = result.get("data") else {
        return node;
    };
    // superjson envelope: { json: <value>, meta?: ... }
    if let Some(inner) = data.get("json") {
        return inner.clone();
    }
    data.clone()
}

fn value_to_vec(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(arr) => arr.clone(),
        Value::Object(_) => vec![v.clone()],
        _ => Vec::new(),
    }
}

pub fn parse_destination(v: &Value) -> Option<DestinationInfo> {
    let destination_id = str_field(v, "destinationId").or_else(|| str_field(v, "id"))?;
    let provider = str_field(v, "provider").unwrap_or_default();
    let region = str_field(v, "region").unwrap_or_default();
    let mut endpoint = str_field(v, "endpoint").unwrap_or_default();
    if endpoint.trim().is_empty() && provider.eq_ignore_ascii_case("aws") && !region.is_empty() {
        endpoint = format!("https://s3.{region}.amazonaws.com");
    }
    let additional_flags = v
        .get("additionalFlags")
        .map(|f| match f {
            Value::Array(items) => items
                .iter()
                .filter_map(|i| i.as_str().map(|s| s.to_string()))
                .collect(),
            Value::String(s) => s
                .split_whitespace()
                .map(|s| s.to_string())
                .collect(),
            _ => Vec::new(),
        })
        .unwrap_or_default();
    Some(DestinationInfo {
        destination_id,
        name: str_field(v, "name").unwrap_or_default(),
        provider,
        access_key: str_field(v, "accessKey").unwrap_or_default(),
        secret_access_key: str_field(v, "secretAccessKey").unwrap_or_default(),
        bucket: str_field(v, "bucket").unwrap_or_default(),
        region,
        endpoint,
        additional_flags,
        encryption_enabled: v
            .get("encryptionEnabled")
            .and_then(|b| b.as_bool())
            .unwrap_or(false),
        encryption_key: str_field(v, "encryptionKey").unwrap_or_default(),
        server_id: str_field(v, "serverId"),
    })
}

pub fn str_field(v: &Value, key: &str) -> Option<String> {
    match v.get(key) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        Some(Value::Bool(b)) => Some(b.to_string()),
        _ => None,
    }
}

pub fn non_empty_field(v: &Value, key: &str) -> Option<String> {
    str_field(v, key).filter(|s| !s.trim().is_empty())
}

pub fn bool_field(v: &Value, key: &str) -> Option<bool> {
    v.get(key).and_then(|b| b.as_bool())
}

pub fn u64_field(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(|n| n.as_u64())
}

pub fn array_field<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v.get(key)
        .and_then(|a| a.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[])
}

fn percent_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len() * 2);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_superjson_envelope() {
        let v = json!({"result": {"data": {"json": [1, 2, 3], "meta": {}}}});
        assert_eq!(extract_data(v), json!([1, 2, 3]));
    }

    #[test]
    fn extracts_plain_envelope() {
        let v = json!({"result": {"data": {"backupId": "abc"}}});
        assert_eq!(extract_data(v), json!({"backupId": "abc"}));
    }

    #[test]
    fn extracts_batch_error() {
        let v = json!([{"error": {"json": {"message": "Unauthorized"}}}]);
        assert_eq!(extract_error(&v).as_deref(), Some("Unauthorized"));
    }

    #[test]
    fn parses_destination_row() {
        let v = json!({
            "destinationId": "d1", "name": "main", "provider": "aws",
            "accessKey": "AK", "secretAccessKey": "SK", "bucket": "b",
            "region": "eu-central-1", "endpoint": "", "additionalFlags": ["--x"],
            "encryptionEnabled": true, "encryptionKey": "k"
        });
        let d = parse_destination(&v).unwrap();
        assert_eq!(d.destination_id, "d1");
        assert_eq!(d.endpoint, "https://s3.eu-central-1.amazonaws.com");
        assert_eq!(d.additional_flags, vec!["--x"]);
        assert!(d.encryption_enabled);
    }
}
