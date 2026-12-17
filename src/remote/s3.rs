//! Amazon S3 and S3-compatible storage (MinIO, Wasabi, Backblaze B2, Cloudflare R2,
//! DigitalOcean Spaces, Ceph, ...).
//!
//! Paths are presented as `/bucket/prefix/key`. The root lists buckets unless the
//! site pins a single bucket. "Directories" are common prefixes; creating a folder
//! writes an empty `prefix/` marker object, as the AWS console does.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use chrono::{DateTime, Local};
use s3::BucketConfiguration;
use s3::bucket::Bucket;
use s3::bucket_ops::ListBucketsResponse;
use s3::command::Command;
use s3::creds::Credentials;
use s3::region::Region;
use s3::request::Request;
use s3::request::tokio_backend::ReqwestRequest;

use super::proxy::ProxyConfig;
use super::{Capabilities, ConnectParams, RemoteFs};
use crate::backend::{Backend, LogLevel, ProgressReader, ProgressWriter, TransferCtl, stall_guard};
use crate::model::{Entry, EntryKind, LogonType, rname};

/// How long one upload request (one part of up to 8 MiB) may take: about 18 KB/s per file,
/// with [`UPLOAD_PARTS_AT_ONCE`] parts sharing the line.
const UPLOAD_PART_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15 * 60);
/// Parts of one file uploaded at the same time.
const UPLOAD_PARTS_AT_ONCE: usize = 2;

pub struct S3Fs {
    region: Region,
    creds: Credentials,
    path_style: bool,
    fixed_bucket: Option<String>,
    buckets: HashMap<String, Box<Bucket>>,
    proxy: Option<ProxyConfig>,
    be: Backend,
    label: String,
}

/// Split "/bucket/a/b" into ("bucket", "a/b").
fn split(path: &str) -> (String, String) {
    let p = path.trim_start_matches('/');
    match p.split_once('/') {
        Some((b, k)) => (b.to_string(), k.trim_end_matches('/').to_string()),
        None => (p.to_string(), String::new()),
    }
}

fn parse_time(s: &str) -> Option<DateTime<Local>> {
    DateTime::parse_from_rfc3339(s).or_else(|_| DateTime::parse_from_rfc2822(s)).ok().map(|d| d.with_timezone(&Local))
}

fn s3err(e: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("S3: {e}")
}

impl S3Fs {
    pub async fn connect(p: &ConnectParams, be: &Backend) -> Result<Self> {
        let site = &p.site;
        let label = p.label();
        let region_name = if site.s3_region.trim().is_empty() { "us-east-1".to_string() } else { site.s3_region.trim().to_string() };
        // The same address a two-way sync record is checked against (Site::endpoint).
        let endpoint = site.s3_url();
        let region = if endpoint.is_empty() { region_name.parse::<Region>().map_err(s3err)? } else { Region::Custom { region: region_name, endpoint } };
        let creds = if site.logon == LogonType::Anonymous {
            Credentials::anonymous().map_err(s3err)?
        } else {
            Credentials::new(Some(site.user.trim()), Some(p.password.trim()), None, None, None).map_err(s3err)?
        };
        let fixed_bucket = {
            let b = site.s3_bucket.trim().trim_matches('/');
            if b.is_empty() { None } else { Some(b.to_string()) }
        };
        let mut me =
            Self { region, creds, path_style: site.s3_path_style, fixed_bucket, buckets: HashMap::new(), proxy: be.proxy_for(site), be: be.clone(), label };
        if let Some(px) = &me.proxy {
            be.log(LogLevel::Status, &me.label, format!("Using {}", px.describe()));
        }
        // Verify the credentials early.
        match me.fixed_bucket.clone() {
            Some(b) => {
                let bucket = me.bucket(&b)?;
                bucket
                    .list_page(String::new(), Some("/".into()), None, None, Some(1))
                    .await
                    .map_err(s3err)
                    .with_context(|| format!("Cannot access bucket {b}"))?;
            }
            None => {
                me.list_buckets().await.context("Listing buckets failed (set a bucket in the site settings if your key cannot list all buckets)")?;
            }
        }
        be.log(LogLevel::Status, &me.label, format!("S3 endpoint {} ready", me.region.endpoint()));
        Ok(me)
    }

    fn bucket(&mut self, name: &str) -> Result<Box<Bucket>> {
        if let Some(b) = self.buckets.get(name) {
            return Ok(b.clone());
        }
        let b = self.make_bucket(name, self.path_style)?;
        self.buckets.insert(name.to_string(), b.clone());
        Ok(b)
    }

    fn make_bucket(&self, name: &str, path_style: bool) -> Result<Box<Bucket>> {
        let mut b = Bucket::new(name, self.region.clone(), self.creds.clone()).map_err(s3err)?;
        if path_style {
            b = b.with_path_style();
        }
        if let Some(px) = &self.proxy {
            b = Box::new(b.set_proxy(px.reqwest()?).map_err(s3err)?);
        }
        Ok(b)
    }

    /// HTTP client for presigned requests, through the proxy if one is set.
    fn http(&self) -> Result<reqwest::Client> {
        let mut c = reqwest::Client::builder().timeout(self.be.timeout() * 2);
        if let Some(px) = &self.proxy {
            c = c.proxy(px.reqwest()?);
        }
        Ok(c.build()?)
    }

    /// ListBuckets. (`Bucket::list_buckets` can't use a proxy, so the request is issued
    /// on a proxied placeholder bucket, exactly as that function does internally.)
    async fn list_buckets(&self) -> Result<ListBucketsResponse> {
        let dummy = self.make_bucket("", true)?;
        let resp = ReqwestRequest::new(&dummy, "", Command::ListBuckets).await.map_err(s3err)?.response_data(false).await.map_err(s3err)?;
        quick_xml::de::from_str(resp.as_str().map_err(s3err)?).map_err(s3err)
    }

    fn bucket_key(&mut self, path: &str) -> Result<(Box<Bucket>, String)> {
        let (b, k) = split(path);
        if b.is_empty() {
            bail!("Operation not possible at the storage root; open a bucket first");
        }
        Ok((self.bucket(&b)?, k))
    }

    async fn list_all_keys(&mut self, bucket: &Bucket, prefix: &str) -> Result<Vec<String>> {
        let results = bucket.list(prefix.to_string(), None).await.map_err(s3err)?;
        Ok(results.into_iter().flat_map(|r| r.contents.into_iter().map(|o| o.key)).collect())
    }
}

#[async_trait]
impl RemoteFs for S3Fs {
    fn capabilities(&self) -> Capabilities {
        Capabilities { chmod: false, raw_commands: false, resume_upload: false, needs_mkdir: false }
    }

    async fn home(&mut self) -> Result<String> {
        Ok(match &self.fixed_bucket {
            Some(b) => format!("/{b}"),
            None => "/".to_string(),
        })
    }

    async fn list(&mut self, path: &str) -> Result<Vec<Entry>> {
        let (bname, key) = split(path);
        if bname.is_empty() {
            self.be.log(LogLevel::Command, &self.label, "ListBuckets");
            let resp = self.list_buckets().await?;
            let out: Vec<Entry> = resp
                .buckets
                .bucket
                .iter()
                .map(|b| Entry { name: b.name.clone(), kind: EntryKind::Dir, size: 0, modified: parse_time(&b.creation_date), perms: None, owner: None })
                .collect();
            return Ok(out);
        }
        let bucket = self.bucket(&bname)?;
        let prefix = if key.is_empty() { String::new() } else { format!("{key}/") };
        self.be.log(LogLevel::Command, &self.label, format!("ListObjectsV2 s3://{bname}/{prefix}"));
        let pages = bucket.list(prefix.clone(), Some("/".to_string())).await.map_err(s3err)?;
        let mut out = Vec::new();
        for page in pages {
            for cp in page.common_prefixes.unwrap_or_default() {
                let name = cp.prefix.strip_prefix(&prefix).unwrap_or(&cp.prefix).trim_end_matches('/').to_string();
                if !name.is_empty() {
                    out.push(Entry { name, kind: EntryKind::Dir, size: 0, modified: None, perms: None, owner: None });
                }
            }
            for o in page.contents {
                if o.key == prefix {
                    continue; // folder marker
                }
                let name = o.key.strip_prefix(&prefix).unwrap_or(&o.key).to_string();
                if name.is_empty() || name.contains('/') {
                    continue;
                }
                out.push(Entry {
                    name,
                    kind: EntryKind::File,
                    size: o.size,
                    modified: parse_time(&o.last_modified),
                    perms: o.storage_class.clone(),
                    owner: o.owner.as_ref().and_then(|ow| ow.display_name.clone()),
                });
            }
        }
        self.be.log(LogLevel::Status, &self.label, format!("Directory listing of {path} successful ({} entries)", out.len()));
        Ok(out)
    }

    async fn stat(&mut self, path: &str) -> Result<Option<Entry>> {
        let (bucket, key) = self.bucket_key(path)?;
        if key.is_empty() {
            return Ok(None);
        }
        match bucket.head_object(&key).await {
            Ok((h, _)) => Ok(Some(Entry {
                name: rname(path).to_string(),
                kind: EntryKind::File,
                size: h.content_length.unwrap_or(0).max(0) as u64,
                modified: h.last_modified.as_deref().and_then(parse_time),
                perms: None,
                owner: None,
            })),
            Err(e) if head_absent(&e) => Ok(None),
            Err(e) => Err(anyhow!("Cannot check whether {path} exists: {e}")),
        }
    }

    async fn mkdir(&mut self, path: &str) -> Result<()> {
        let (bname, key) = split(path);
        if key.is_empty() {
            self.be.log(LogLevel::Command, &self.label, format!("CreateBucket {bname}"));
            if let Region::Custom { region, .. } = &self.region
                && region == "us-east-1"
            {
                // rust-s3 always sends a LocationConstraint for custom regions, but
                // us-east-1 must be created without one (AWS, MinIO, Wasabi, moto...).
                let bucket = self.bucket(&bname)?;
                let url = bucket.presign_put("/", 300, None, None).await.map_err(s3err)?;
                let resp = self.http()?.put(url).header(reqwest::header::CONTENT_LENGTH, "0").body(Vec::new()).send().await?;
                if !resp.status().is_success() {
                    let code = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    bail!("S3: CreateBucket failed ({code}): {body}");
                }
                return Ok(());
            }
            // Same request as `Bucket::create[_with_path_style]`, issued on a proxied bucket.
            let mut config = BucketConfiguration::default();
            config.set_region(self.region.clone());
            let bucket = self.make_bucket(&bname, self.path_style)?;
            let resp = ReqwestRequest::new(&bucket, "", Command::CreateBucket { config }).await.map_err(s3err)?.response_data(false).await.map_err(s3err)?;
            if !(200..300).contains(&resp.status_code()) {
                bail!("S3: CreateBucket failed ({}): {}", resp.status_code(), resp.as_str().unwrap_or_default());
            }
            return Ok(());
        }
        let bucket = self.bucket(&bname)?;
        self.be.log(LogLevel::Command, &self.label, format!("PutObject s3://{bname}/{key}/"));
        bucket.put_object(format!("{key}/"), &[]).await.map_err(s3err)?;
        Ok(())
    }

    async fn delete_file(&mut self, path: &str) -> Result<()> {
        let (bucket, key) = self.bucket_key(path)?;
        self.be.log(LogLevel::Command, &self.label, format!("DeleteObject {key}"));
        bucket.delete_object(&key).await.map_err(s3err)?;
        Ok(())
    }

    async fn delete_dir(&mut self, path: &str) -> Result<()> {
        let (bname, key) = split(path);
        let bucket = self.bucket(&bname)?;
        if key.is_empty() {
            self.be.log(LogLevel::Command, &self.label, format!("DeleteBucket {bname}"));
            bucket.delete().await.map_err(s3err)?;
            self.buckets.remove(&bname);
            return Ok(());
        }
        // remove the folder marker if present; prefixes vanish by themselves
        let _ = bucket.delete_object(format!("{key}/")).await;
        Ok(())
    }

    async fn rename(&mut self, from: &str, to: &str, is_dir: bool) -> Result<()> {
        let (fb, fk) = split(from);
        let (tb, tk) = split(to);
        if fb != tb {
            bail!("Moving between buckets is not supported");
        }
        if fk.is_empty() {
            bail!("Buckets cannot be renamed");
        }
        let bucket = self.bucket(&fb)?;
        if !is_dir {
            self.be.log(LogLevel::Command, &self.label, format!("CopyObject {fk} -> {tk}"));
            bucket.copy_object_internal(&fk, &tk).await.map_err(s3err)?;
            bucket.delete_object(&fk).await.map_err(s3err)?;
            return Ok(());
        }
        let src_prefix = format!("{fk}/");
        let dst_prefix = format!("{tk}/");
        let keys = self.list_all_keys(&bucket, &src_prefix).await?;
        for k in &keys {
            let nk = format!("{dst_prefix}{}", &k[src_prefix.len()..]);
            self.be.log(LogLevel::Command, &self.label, format!("CopyObject {k} -> {nk}"));
            bucket.copy_object_internal(k, &nk).await.map_err(s3err)?;
        }
        for k in &keys {
            bucket.delete_object(k).await.map_err(s3err)?;
        }
        Ok(())
    }

    async fn download(&mut self, remote: &str, local: &Path, offset: u64, ctl: &TransferCtl) -> Result<()> {
        let (mut bucket, key) = self.bucket_key(remote)?;
        // The library's limit covers the whole request, so a large download could never
        // finish within it. Instead the download fails only when no data comes for a while.
        bucket.request_timeout = None;
        self.be.log(LogLevel::Command, &self.label, format!("GetObject {key}"));
        // Opened at the first byte: the library checks the reply before sending any, so a
        // request the server refuses (403, 404) leaves the local file as it was.
        let mut file = crate::backend::LazyFile::new(local, offset);
        let mut w = ProgressWriter::new(&mut file, ctl.clone());
        let get = async {
            if offset > 0 {
                bucket.get_object_range_to_writer(&key, offset, None, &mut w).await.map_err(s3err)
            } else {
                bucket.get_object_to_writer(&key, &mut w).await.map_err(s3err)
            }
        };
        let r = stall_guard(get, ctl, Some(self.be.timeout() * 2)).await;
        if ctl.cancelled() {
            bail!(crate::backend::Cancelled);
        }
        // 200 instead of 206: the server sent the whole object, not the rest of it. The
        // library reports the status only after writing it all, so take that back.
        let status = r?;
        if offset > 0 && !range_honoured(status) {
            file.abandon().await?;
            bail!("The server can't resume downloads (it sent the whole file): download it again");
        }
        file.finish().await?;
        Ok(())
    }

    async fn upload(&mut self, local: &Path, remote: &str, _offset: u64, ctl: &TransferCtl) -> Result<()> {
        let (mut bucket, key) = self.bucket_key(remote)?;
        if key.is_empty() {
            bail!("Files must be uploaded into a bucket");
        }
        // Each request sends one part of up to 8 MiB, read ahead of time, so progress doesn't
        // show a stalled part: the limit is per request instead. Two parts at a time (the
        // library would send up to ten) keep each part's share of a slow line large enough.
        bucket.request_timeout = Some(UPLOAD_PART_TIMEOUT);
        self.be.log(LogLevel::Command, &self.label, format!("PutObject {key}"));
        let file = tokio::fs::File::open(local).await.with_context(|| format!("Cannot open {}", local.display()))?;
        let mut r = ProgressReader::new(file, ctl.clone());
        let put = async { bucket.put_object_stream_builder(&key).with_max_concurrent_chunks(UPLOAD_PARTS_AT_ONCE).execute_stream(&mut r).await.map_err(s3err) };
        // No stall limit (see above), but Cancel still ends it at once.
        let res = stall_guard(put, ctl, None).await;
        if ctl.cancelled() {
            bail!(crate::backend::Cancelled);
        }
        res?;
        Ok(())
    }

    async fn keepalive(&mut self) -> Result<()> {
        Ok(())
    }

    async fn close(&mut self) {}
}

/// Whether a ranged GET's status means only the requested part was sent.
fn range_honoured(status: u16) -> bool {
    status == 206
}

/// Whether a failed HEAD means the object doesn't exist. Only "404 Not Found" does: a refusal
/// (a key that may upload but not read) or a server error says nothing.
fn head_absent(e: &s3::error::S3Error) -> bool {
    matches!(e, s3::error::S3Error::HttpFailWithBody(404, _))
}

#[cfg(test)]
mod stat_tests {
    use super::*;

    #[test]
    fn a_resume_needs_a_partial_reply() {
        assert!(range_honoured(206));
        assert!(!range_honoured(200), "the whole object would be appended to the partial file");
    }

    #[test]
    fn only_not_found_means_absent() {
        assert!(head_absent(&s3::error::S3Error::HttpFailWithBody(404, String::new())));
        // A key that may upload but not read, an SSE-C object, a server error: the object may
        // well exist, so it must not be overwritten as if it didn't.
        assert!(!head_absent(&s3::error::S3Error::HttpFailWithBody(403, String::new())));
        assert!(!head_absent(&s3::error::S3Error::HttpFailWithBody(400, String::new())));
        assert!(!head_absent(&s3::error::S3Error::HttpFailWithBody(503, String::new())));
        assert!(!head_absent(&s3::error::S3Error::HttpFail));
    }
}
