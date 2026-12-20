use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use hmac::{Hmac, Mac};
use reqwest::Method;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use url::Url;

use crate::model::DestinationInfo;

type HmacSha256 = Hmac<Sha256>;

const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

#[derive(Clone, Debug)]
pub struct S3Object {
    pub key: String,
    pub size: u64,
    pub last_modified: Option<DateTime<Utc>>,
}

#[derive(Clone)]
pub struct S3Client {
    http: reqwest::Client,
    endpoint: Url,
    bucket: String,
    region: String,
    access_key: String,
    secret_key: String,
    virtual_host: bool,
}

impl S3Client {
    pub fn from_destination(dest: &DestinationInfo) -> Result<Self> {
        if dest.bucket.trim().is_empty() {
            bail!("destination '{}' has no bucket configured", dest.name);
        }
        if !dest.has_credentials() {
            bail!(
                "destination '{}' has no static S3 credentials (env/IAM auth is not supported)",
                dest.name
            );
        }
        let mut endpoint = dest.endpoint.trim().to_string();
        if endpoint.is_empty() {
            if dest.region.trim().is_empty() {
                bail!("destination '{}' has no endpoint/region", dest.name);
            }
            endpoint = format!("https://s3.{}.amazonaws.com", dest.region.trim());
        }
        if !endpoint.starts_with("http://") && !endpoint.starts_with("https://") {
            endpoint = format!("https://{endpoint}");
        }
        let endpoint = Url::parse(&endpoint)
            .with_context(|| format!("invalid S3 endpoint '{}'", dest.endpoint))?;
        let region = if dest.region.trim().is_empty() {
            "us-east-1".to_string()
        } else {
            dest.region.trim().to_string()
        };
        let http = reqwest::Client::builder()
            .user_agent(concat!("dokploy-backuper/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(20))
            .build()
            .context("building S3 HTTP client")?;
        let host_lower = endpoint.host_str().unwrap_or_default().to_ascii_lowercase();
        // AWS no longer allows path-style addressing for buckets created after 2020;
        // every other S3-compatible provider (MinIO, R2, B2, Wasabi, ...) works with path-style.
        let virtual_host = host_lower == "amazonaws.com"
            || host_lower.ends_with(".amazonaws.com")
            || dest.provider.eq_ignore_ascii_case("aws");
        Ok(Self {
            http,
            endpoint,
            bucket: dest.bucket.trim().to_string(),
            region,
            access_key: dest.access_key.trim().to_string(),
            secret_key: dest.secret_access_key.trim().to_string(),
            virtual_host,
        })
    }

    fn host_header(&self) -> String {
        let host = self.endpoint.host_str().unwrap_or_default();
        match self.endpoint.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_string(),
        }
    }

    fn request_host(&self) -> String {
        if self.virtual_host {
            format!("{}.{}", self.bucket, self.host_header())
        } else {
            self.host_header()
        }
    }

    fn canonical_uri(&self, key: &str) -> String {
        let path = if self.virtual_host {
            format!("/{key}")
        } else {
            format!("/{}/{}", self.bucket, key)
        };
        uri_encode(&path, true)
    }

    fn build_request(
        &self,
        method: Method,
        key: &str,
        query: &[(String, String)],
    ) -> Result<reqwest::RequestBuilder> {
        let canonical_uri = self.canonical_uri(key);
        let mut encoded_query: Vec<(String, String)> = query
            .iter()
            .map(|(k, v)| (uri_encode(k, false), uri_encode(v, false)))
            .collect();
        encoded_query.sort();
        let canonical_query = encoded_query
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");

        let origin = format!(
            "{}://{}{}",
            self.endpoint.scheme(),
            self.request_host(),
            self.endpoint.path().trim_end_matches('/')
        );
        let mut url = format!("{origin}{canonical_uri}");
        if !canonical_query.is_empty() {
            url.push('?');
            url.push_str(&canonical_query);
        }

        let now = Utc::now();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = now.format("%Y%m%d").to_string();

        let canonical_headers = format!(
            "host:{}\nx-amz-content-sha256:{}\nx-amz-date:{}\n",
            self.request_host(),
            EMPTY_SHA256,
            amz_date
        );
        let signed_headers = "host;x-amz-content-sha256;x-amz-date";
        let canonical_request = format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            method.as_str(),
            canonical_uri,
            canonical_query,
            canonical_headers,
            signed_headers,
            EMPTY_SHA256
        );
        let scope = format!("{}/{}/s3/aws4_request", date_stamp, self.region);
        let string_to_sign = format!(
            "AWS4-HMAC-SHA256\n{}\n{}\n{}",
            amz_date,
            scope,
            sha256_hex(canonical_request.as_bytes())
        );
        let signing_key = signing_key(&self.secret_key, &date_stamp, &self.region);
        let signature = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes()));
        let authorization = format!(
            "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
            self.access_key, scope, signed_headers, signature
        );

        Ok(self
            .http
            .request(method, &url)
            .header("x-amz-date", amz_date)
            .header("x-amz-content-sha256", EMPTY_SHA256)
            .header("authorization", authorization))
    }

    pub async fn list_objects(&self, prefix: &str) -> Result<Vec<S3Object>> {
        let mut objects = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..1000 {
            let mut query: Vec<(String, String)> = vec![
                ("list-type".to_string(), "2".to_string()),
                ("max-keys".to_string(), "1000".to_string()),
                ("prefix".to_string(), prefix.to_string()),
            ];
            if let Some(t) = &token {
                query.push(("continuation-token".to_string(), t.clone()));
            }
            let resp = self
                .build_request(Method::GET, "", &query)?
                .send()
                .await
                .context("S3 ListObjectsV2 request")?;
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                let snippet: String = text.chars().take(500).collect();
                bail!("S3 ListObjectsV2 failed ({status}): {snippet}");
            }
            let page = parse_list_response(&text);
            let truncated = xml_first(&text, "IsTruncated")
                .map(|v| v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            objects.extend(page);
            if truncated {
                token = xml_first(&text, "NextContinuationToken");
                if token.is_none() {
                    break;
                }
            } else {
                break;
            }
        }
        Ok(objects)
    }

    pub async fn download_to_file(
        &self,
        key: &str,
        dest_path: &Path,
        mut on_progress: impl FnMut(u64, u64),
    ) -> Result<()> {
        let resp = self
            .build_request(Method::GET, key, &[])?
            .send()
            .await
            .with_context(|| format!("S3 GET {key}"))?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            let snippet: String = text.chars().take(400).collect();
            bail!("S3 GET {key} failed ({status}): {snippet}");
        }
        let total = resp.content_length().unwrap_or(0);
        stream_to_file(resp, dest_path, total, &mut on_progress).await
    }
}

/// Download from an arbitrary (presigned) URL.
pub async fn download_url_to_file(
    http: &reqwest::Client,
    url: &str,
    dest_path: &Path,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<()> {
    let resp = http
        .get(url)
        .send()
        .await
        .context("presigned download request")?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        let snippet: String = text.chars().take(400).collect();
        bail!("download failed ({status}): {snippet}");
    }
    let total = resp.content_length().unwrap_or(0);
    stream_to_file(resp, dest_path, total, &mut on_progress).await
}

async fn stream_to_file(
    resp: reqwest::Response,
    dest_path: &Path,
    total: u64,
    on_progress: &mut impl FnMut(u64, u64),
) -> Result<()> {
    if let Some(parent) = dest_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let part_path = part_path(dest_path);
    let mut file = tokio::fs::File::create(&part_path)
        .await
        .with_context(|| format!("creating {}", part_path.display()))?;
    let mut done: u64 = 0;
    on_progress(0, total);
    let mut stream = resp.bytes_stream();
    let result: Result<()> = async {
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.context("reading response body")?;
            file.write_all(&chunk).await.context("writing file")?;
            done += chunk.len() as u64;
            on_progress(done, total);
        }
        file.flush().await.context("flushing file")?;
        drop(file);
        tokio::fs::rename(&part_path, dest_path)
            .await
            .with_context(|| format!("renaming to {}", dest_path.display()))?;
        Ok(())
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&part_path).await;
    }
    result
}

pub fn part_path(dest_path: &Path) -> PathBuf {
    let mut s = dest_path.as_os_str().to_os_string();
    s.push(".part");
    PathBuf::from(s)
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key size");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn signing_key(secret: &str, date_stamp: &str, region: &str) -> Vec<u8> {
    let k_date = hmac_sha256(format!("AWS4{secret}").as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    hmac_sha256(&k_service, b"aws4_request")
}

/// RFC 3986 percent-encoding. When `keep_slash` is true, `/` is left as-is (path form).
pub fn uri_encode(input: &str, keep_slash: bool) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len() + 8);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b'/' && keep_slash {
            out.push('/');
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

fn parse_list_response(xml: &str) -> Vec<S3Object> {
    let mut out = Vec::new();
    for block in xml_elements(xml, "Contents") {
        let Some(key) = xml_first(&block, "Key") else {
            continue;
        };
        let size = xml_first(&block, "Size")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let last_modified = xml_first(&block, "LastModified").and_then(|s| {
            DateTime::parse_from_rfc3339(s.trim())
                .ok()
                .map(|dt| dt.with_timezone(&Utc))
        });
        out.push(S3Object {
            key,
            size,
            last_modified,
        });
    }
    out
}

fn xml_first(xml: &str, tag: &str) -> Option<String> {
    xml_elements(xml, tag).into_iter().next()
}

/// Minimal XML element extractor (namespace-prefix tolerant, handles CDATA-less S3 responses).
fn xml_elements(xml: &str, tag: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = xml.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let Some(rel_end) = xml[i..].find('>') else {
            break;
        };
        let end = i + rel_end;
        let inner = &xml[i + 1..end];
        if inner.starts_with('/') || inner.starts_with('!') || inner.starts_with('?') {
            i = end + 1;
            continue;
        }
        let self_closing = inner.trim_end().ends_with('/');
        let name = inner
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        let local = name.rsplit(':').next().unwrap_or(name);
        if local == tag && !self_closing {
            // find matching closing tag
            let content_start = end + 1;
            match find_close(xml, content_start, local) {
                Some((content_end, after)) => {
                    out.push(unescape_xml(&xml[content_start..content_end]));
                    i = after;
                    continue;
                }
                None => break,
            }
        }
        i = end + 1;
    }
    out
}

fn find_close(xml: &str, from: usize, local: &str) -> Option<(usize, usize)> {
    let mut search = from;
    while let Some(rel) = xml[search..].find("</") {
        let start = search + rel;
        let end_rel = xml[start..].find('>')?;
        let end = start + end_rel;
        let name = xml[start + 2..end].trim();
        let close_local = name.rsplit(':').next().unwrap_or(name);
        if close_local == local {
            return Some((start, end + 1));
        }
        search = end + 1;
    }
    None
}

fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        rest = &rest[pos..];
        let Some(semi) = rest.find(';') else {
            out.push_str(rest);
            return out;
        };
        let entity = &rest[1..semi];
        let decoded = match entity {
            "amp" => Some("&".to_string()),
            "lt" => Some("<".to_string()),
            "gt" => Some(">".to_string()),
            "quot" => Some("\"".to_string()),
            "apos" => Some("'".to_string()),
            e if e.starts_with("#x") || e.starts_with("#X") => {
                u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32).map(|c| c.to_string())
            }
            e if e.starts_with('#') => e[1..]
                .parse::<u32>()
                .ok()
                .and_then(char::from_u32)
                .map(|c| c.to_string()),
            _ => None,
        };
        match decoded {
            Some(d) => out.push_str(&d),
            None => out.push_str(&rest[..=semi]),
        }
        rest = &rest[semi + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_list_objects_v2() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Name>bucket</Name>
  <Prefix>backups/app/</Prefix>
  <IsTruncated>false</IsTruncated>
  <Contents>
    <Key>backups/app/db-2026-11-05T12-34-56-789Z.sql.gz</Key>
    <LastModified>2026-11-05T12:34:57.000Z</LastModified>
    <ETag>&quot;abc&quot;</ETag>
    <Size>12345</Size>
  </Contents>
  <Contents>
    <Key>backups/app/a&amp;b.sql.gz</Key>
    <LastModified>2026-11-04T12:34:57.000Z</LastModified>
    <Size>99</Size>
  </Contents>
</ListBucketResult>"#;
        let objs = parse_list_response(xml);
        assert_eq!(objs.len(), 2);
        assert_eq!(objs[0].key, "backups/app/db-2026-11-05T12-34-56-789Z.sql.gz");
        assert_eq!(objs[0].size, 12345);
        assert_eq!(objs[1].key, "backups/app/a&b.sql.gz");
        assert!(objs[0].last_modified.is_some());
    }

    #[test]
    fn encodes_uris() {
        assert_eq!(uri_encode("a b/c", false), "a%20b%2Fc");
        assert_eq!(uri_encode("a b/c", true), "a%20b/c");
        assert_eq!(uri_encode("a+b", false), "a%2Bb");
    }

    fn dest(provider: &str, endpoint: &str, bucket: &str) -> DestinationInfo {
        DestinationInfo {
            destination_id: "d1".into(),
            name: "test".into(),
            provider: provider.into(),
            access_key: "AK".into(),
            secret_access_key: "SK".into(),
            bucket: bucket.into(),
            region: "us-east-1".into(),
            endpoint: endpoint.into(),
            additional_flags: Vec::new(),
            encryption_enabled: false,
            encryption_key: String::new(),
            server_id: None,
        }
    }

    #[test]
    fn selects_addressing_style() {
        let aws = S3Client::from_destination(&dest(
            "aws",
            "https://s3.eu-central-1.amazonaws.com",
            "my-bucket",
        ))
        .unwrap();
        assert!(aws.virtual_host);
        assert_eq!(
            aws.request_host(),
            "my-bucket.s3.eu-central-1.amazonaws.com"
        );
        assert_eq!(aws.canonical_uri("backups/app/a b.sql.gz"), "/backups/app/a%20b.sql.gz");

        let minio = S3Client::from_destination(&dest(
            "minio",
            "https://minio.example.com:9000",
            "my-bucket",
        ))
        .unwrap();
        assert!(!minio.virtual_host);
        assert_eq!(minio.request_host(), "minio.example.com:9000");
        assert_eq!(
            minio.canonical_uri("backups/app/a b.sql.gz"),
            "/my-bucket/backups/app/a%20b.sql.gz"
        );
    }
}
