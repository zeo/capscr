pub mod known_hosts;
pub mod records;

use anyhow::{anyhow, Result};
use bytes::Bytes;
use image::RgbaImage;
use reqwest::blocking::multipart::{Form, Part};
use std::io::{Cursor, Read};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub const MAX_UPLOAD_SIZE: usize = 32 * 1024 * 1024;

// File reads precede client setup. Keep the size rejection at upload_raw so a
// read error or client setup failure still takes precedence.
pub(crate) enum UploadData {
    Bytes(Vec<u8>),
    TooLarge(u64),
}

impl UploadData {
    pub(crate) fn read(path: &std::path::Path) -> std::io::Result<Self> {
        let file = std::fs::File::open(path)?;
        let hint = file.metadata().map_or(0, |m| m.len());
        Self::read_from(file, hint, MAX_UPLOAD_SIZE)
    }

    fn read_from(mut reader: impl Read, hint: u64, limit: usize) -> std::io::Result<Self> {
        // The size hint can be stale. Retain at most the accepted prefix, then
        // count any overflow through EOF for the same exact error and byte count.
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(hint.min(limit as u64) as usize)?;
        loop {
            let room = bytes.capacity().min(limit) - bytes.len();
            let read = reader.by_ref().take(room as u64).read_to_end(&mut bytes)?;
            if read < room {
                return Ok(Self::Bytes(bytes));
            }
            if bytes.len() == limit {
                let extra = std::io::copy(&mut reader, &mut std::io::sink())?;
                return Ok(if extra == 0 {
                    Self::Bytes(bytes)
                } else {
                    Self::TooLarge(limit as u64 + extra)
                });
            }

            // Only grow if there's more data. Letting read_to_end grow the Vec
            // itself can double a nearly full 32 MiB buffer for one extra byte.
            let mut probe = [0];
            match reader.read(&mut probe) {
                Ok(0) => return Ok(Self::Bytes(bytes)),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
                Ok(_) => {}
            }
            let growth = bytes.len().max(8192).min(limit - bytes.len());
            bytes.try_reserve_exact(growth)?;
            bytes.push(probe[0]);
        }
    }

    fn into_checked(self) -> Result<Bytes> {
        let size = match self {
            Self::Bytes(data) if data.len() <= MAX_UPLOAD_SIZE => return Ok(data.into()),
            Self::Bytes(data) => data.len() as u64,
            Self::TooLarge(size) => size,
        };
        Err(anyhow!("Upload too large ({size} bytes)"))
    }
}

// Every attempt needs a fresh reader, not another copy of the whole upload.
// Retain the known length so reqwest computes the same multipart Content-Length.
fn multipart_file(data: &Bytes, mime: &str, file_name: &str) -> reqwest::Result<Part> {
    Part::reader_with_length(Cursor::new(data.clone()), data.len() as u64)
        .file_name(file_name.to_string())
        .mime_str(mime)
}

const UPLOAD_TIMEOUT_SECS: u64 = 60;
const MAX_URL_LEN: usize = 2048;
const MAX_RESPONSE_SIZE: usize = 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const MAX_FORM_NAME_LEN: usize = 64;
const MAX_RESPONSE_PATH_LEN: usize = 128;

// public anonymous app id shared by every install; users can paste their own
pub const BUILTIN_IMGUR_CLIENT_ID: &str = "546c25a59c58ad7";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UploadService {
    #[default]
    Imgur,
    ImgurWithClientId(String),
    Custom(CustomUploader),
    Sftp(SftpTarget),
    S3(S3Target),
    /// id of the plugin whose upload hook takes the file
    Plugin(String),
}

impl UploadService {
    // destination name in plugin upload payloads
    pub fn label(&self) -> &'static str {
        match self {
            UploadService::Imgur | UploadService::ImgurWithClientId(_) => "imgur",
            UploadService::Custom(_) => "custom",
            UploadService::Sftp(_) => "sftp",
            UploadService::S3(_) => "s3",
            UploadService::Plugin(_) => "plugin",
        }
    }
}

/// (plugin id, bytes, mime, file name), registered once the app state exists
type PluginUpload = dyn Fn(&str, &[u8], &str, &str) -> Result<UploadResult> + Send + Sync;

static PLUGIN_UPLOAD: OnceLock<Box<PluginUpload>> = OnceLock::new();

pub fn set_plugin_upload(upload: Box<PluginUpload>) {
    let _ = PLUGIN_UPLOAD.set(upload);
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct S3Target {
    pub bucket: String,
    pub region: String,
    pub endpoint: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub public_url_template: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SftpTarget {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub remote_dir: String,
    pub public_url_template: String,
    pub private_key_path: String,
    pub private_key_passphrase: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomUploader {
    pub name: String,
    pub request_url: String,
    pub file_form_name: String,
    pub response_url_path: String,
}

impl Default for CustomUploader {
    fn default() -> Self {
        Self {
            name: String::from("Custom"),
            request_url: String::new(),
            file_form_name: String::from("file"),
            response_url_path: String::from("url"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct UploadResult {
    pub url: String,
    pub delete_url: Option<String>,
    pub remote: records::RemoteRef,
}

pub struct ImageUploader {
    client: reqwest::blocking::Client,
}

static SHARED_UPLOADER: OnceLock<std::result::Result<ImageUploader, String>> = OnceLock::new();

// hostname connections use this resolver at connect time
// parsed-url checks cover literal addresses that bypass dns resolution
pub(crate) struct ValidatingResolver;

/// a reqwest DNS resolver that refuses any host resolving to a private/internal
/// address. share it with other outbound clients (the marketplace) so they get
/// the same SSRF guard the uploader has.
pub(crate) fn ssrf_validating_resolver() -> Arc<ValidatingResolver> {
    Arc::new(ValidatingResolver)
}

pub(crate) fn validate_outbound_url(raw: &str) -> Result<url::Url> {
    let parsed = url::Url::parse(raw).map_err(|_| anyhow!("Invalid URL format"))?;
    if parsed.scheme() != "https" {
        return Err(anyhow!("only https URLs are allowed"));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(anyhow!("URL credentials are not allowed"));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("URL has no host"))?;
    if host.is_empty() || host.len() > 253 {
        return Err(anyhow!("Invalid hostname length"));
    }

    let host_lower = host.to_lowercase();
    let blocked_hosts = [
        "localhost",
        "metadata.google.internal",
        "metadata.google.com",
        "metadata",
        "instance-data",
        "burpcollaborator.net",
        "oastify.com",
    ];
    if blocked_hosts
        .iter()
        .any(|blocked| host_lower == *blocked || host_lower.ends_with(&format!(".{blocked}")))
    {
        return Err(anyhow!("Host not allowed"));
    }

    let literal = host_lower.trim_matches(|character| character == '[' || character == ']');
    if literal
        .parse::<IpAddr>()
        .is_ok_and(ImageUploader::is_private_ip)
    {
        return Err(anyhow!("Private IP ranges are blocked"));
    }

    let port = parsed.port().unwrap_or(443);
    let blocked_ports = [0, 22, 23, 25, 110, 143, 445, 3306, 3389, 5432, 6379, 27017];
    if blocked_ports.contains(&port) {
        return Err(anyhow!("Port not allowed"));
    }
    Ok(parsed)
}

// resolve a hostname and keep only public addresses, rejecting the whole lookup
// if any resolved address is private/internal (a rebinding resolver mixing one
// public and one private answer must not slip the private one through)
fn resolve_public_addrs(host: &str) -> std::result::Result<Vec<SocketAddr>, String> {
    // getaddrinfo needs a port; the value is irrelevant to resolution
    let addrs: Vec<SocketAddr> = (host, 0u16)
        .to_socket_addrs()
        .map_err(|e| e.to_string())?
        .collect();
    if addrs.is_empty() {
        return Err("hostname did not resolve".into());
    }
    if let Some(bad) = addrs.iter().find(|a| ImageUploader::is_private_ip(a.ip())) {
        return Err(format!("host resolves to blocked address {}", bad.ip()));
    }
    Ok(addrs)
}

impl reqwest::dns::Resolve for ValidatingResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            match resolve_public_addrs(&host) {
                Ok(addrs) => {
                    let iter: reqwest::dns::Addrs = Box::new(addrs.into_iter());
                    Ok(iter)
                }
                Err(e) => Err(e.into()),
            }
        })
    }
}

impl ImageUploader {
    pub fn new() -> Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(UPLOAD_TIMEOUT_SECS))
            .user_agent("capscr/1.0")
            .https_only(true)
            .no_proxy()
            .dns_resolver(Arc::new(ValidatingResolver))
            // a cheap first pass on each redirect target; the dns resolver above
            // is what actually stops a redirect to a private/internal IP (SSRF)
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= MAX_REDIRECTS {
                    return attempt.error("too many redirects");
                }
                if validate_outbound_url(attempt.url().as_str()).is_err() {
                    return attempt.error("redirect target blocked");
                }
                attempt.follow()
            }))
            .build()?;
        Ok(Self { client })
    }

    pub(crate) fn is_private_ip(ip: IpAddr) -> bool {
        match ip {
            IpAddr::V4(ipv4) => {
                let octets = ipv4.octets();
                ipv4.is_loopback()
                    || ipv4.is_private()
                    || ipv4.is_link_local()
                    || ipv4.is_broadcast()
                    || ipv4.is_documentation()
                    || ipv4.is_multicast()
                    || ipv4.is_unspecified()
                    || octets[0] == 0
                    || octets[0] == 100 && (octets[1] & 0xC0) == 64
                    || octets[0] == 192 && octets[1] == 0 && octets[2] == 0
                    || octets[0] == 192 && octets[1] == 88 && octets[2] == 99
                    || octets[0] == 198 && (octets[1] & 0xFE) == 18
                    || octets[0] >= 240
            }
            IpAddr::V6(ipv6) => {
                if ipv6.is_loopback() || ipv6.is_unspecified() || ipv6.is_multicast() {
                    return true;
                }
                let o = ipv6.octets();
                // ULA: fc00::/7
                if o[0] & 0xFE == 0xFC {
                    return true;
                }
                // link-local: fe80::/10
                if o[0] == 0xFE && (o[1] & 0xC0) == 0x80 {
                    return true;
                }
                // deprecated site-local: fec0::/10
                if o[0] == 0xFE && (o[1] & 0xC0) == 0xC0 {
                    return true;
                }
                // benchmarking and documentation ranges
                if (o[..6] == [0x20, 0x01, 0x00, 0x02, 0x00, 0x00])
                    || (o[..4] == [0x20, 0x01, 0x0D, 0xB8])
                    || (o[0] == 0x3F && o[1] == 0xFF && (o[2] & 0xF0) == 0)
                {
                    return true;
                }
                // IPv4-mapped: ::ffff:0:0/96 — check the embedded IPv4
                if o[..10] == [0u8; 10] && o[10] == 0xFF && o[11] == 0xFF {
                    let v4 = IpAddr::V4(Ipv4Addr::new(o[12], o[13], o[14], o[15]));
                    return Self::is_private_ip(v4);
                }
                // local-use NAT64 64:ff9b:1::/48 (rfc 8215) is site-local by definition
                if o[..6] == [0x00, 0x64, 0xFF, 0x9B, 0x00, 0x01] {
                    return true;
                }
                // well-known NAT64 64:ff9b::/96 (rfc 6052) and 6to4 2002::/16
                // (rfc 3056) carry an IPv4 address a gateway routes to
                if o[..12] == [0x00, 0x64, 0xFF, 0x9B, 0, 0, 0, 0, 0, 0, 0, 0] {
                    return Self::is_private_ip(IpAddr::V4(Ipv4Addr::new(
                        o[12], o[13], o[14], o[15],
                    )));
                }
                if o[..2] == [0x20, 0x02] {
                    return Self::is_private_ip(IpAddr::V4(Ipv4Addr::new(o[2], o[3], o[4], o[5])));
                }
                false
            }
        }
    }

    fn validate_url_security(url: &str) -> Result<()> {
        let parsed = validate_outbound_url(url)?;
        let host = parsed
            .host_str()
            .ok_or_else(|| anyhow!("URL has no host"))?;
        let port = parsed.port().unwrap_or(443);
        let host_with_port = format!("{}:{}", host, port);
        let resolved_ips: Vec<IpAddr> = host_with_port
            .to_socket_addrs()
            .map(|addrs| addrs.map(|a| a.ip()).collect())
            .unwrap_or_default();

        if resolved_ips.is_empty() {
            return Err(anyhow!("Could not resolve hostname"));
        }

        for ip in &resolved_ips {
            if Self::is_private_ip(*ip) {
                return Err(anyhow!("URL resolves to private/internal IP"));
            }
        }

        std::thread::sleep(Duration::from_millis(100));

        let resolved_ips_second: Vec<IpAddr> = host_with_port
            .to_socket_addrs()
            .map(|addrs| addrs.map(|a| a.ip()).collect())
            .unwrap_or_default();

        for ip in &resolved_ips_second {
            if Self::is_private_ip(*ip) {
                return Err(anyhow!("DNS rebinding detected"));
            }
        }

        Ok(())
    }

    #[cfg(any(feature = "sftp", feature = "plugin-runtime"))]
    pub(crate) fn is_private_ip_string(host: &str) -> bool {
        // url::Url::host_str() wraps IPv6 in brackets; strip before pattern matching
        let host = host.trim_matches(|c| c == '[' || c == ']');
        if host.starts_with("10.") || host.starts_with("192.168.") {
            return true;
        }
        if host.starts_with("172.") {
            if let Some(second) = host
                .strip_prefix("172.")
                .and_then(|s| s.split('.').next())
                .and_then(|s| s.parse::<u8>().ok())
            {
                if (16..=31).contains(&second) {
                    return true;
                }
            }
        }
        host.starts_with("fc") || host.starts_with("fd") || host.starts_with("fe80")
    }

    fn validate_form_name(name: &str) -> Result<()> {
        if name.is_empty() {
            return Err(anyhow!("Form field name cannot be empty"));
        }
        if name.len() > MAX_FORM_NAME_LEN {
            return Err(anyhow!("Form field name too long"));
        }
        if !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            return Err(anyhow!("Form field name contains invalid characters"));
        }
        Ok(())
    }

    fn validate_response_path(path: &str) -> Result<()> {
        if path.is_empty() {
            return Err(anyhow!("Response path cannot be empty"));
        }
        if path.len() > MAX_RESPONSE_PATH_LEN {
            return Err(anyhow!("Response path too long"));
        }
        if !path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
        {
            return Err(anyhow!("Response path contains invalid characters"));
        }
        if path.starts_with('.') || path.ends_with('.') || path.contains("..") {
            return Err(anyhow!("Response path has invalid format"));
        }
        Ok(())
    }

    pub fn upload(
        &self,
        image: impl std::borrow::Borrow<RgbaImage>,
        service: &UploadService,
    ) -> Result<UploadResult> {
        let png = Self::encode(image.borrow())?;
        // An owned capture is no longer needed while transport or retries wait.
        drop(image);
        self.upload_png(png, service)
    }

    pub(crate) fn encode(image: &RgbaImage) -> Result<Bytes> {
        Self::encode_png(image, MAX_UPLOAD_SIZE)?.into_checked()
    }

    pub(crate) fn upload_png(&self, png: Bytes, service: &UploadService) -> Result<UploadResult> {
        self.send(png, "image/png", "screenshot.png", service)
    }

    pub(crate) fn upload_raw(
        &self,
        input: UploadData,
        mime: &str,
        file_name: &str,
        service: &UploadService,
    ) -> Result<UploadResult> {
        self.send(input.into_checked()?, mime, file_name, service)
    }

    fn send(
        &self,
        data: Bytes,
        mime: &str,
        file_name: &str,
        service: &UploadService,
    ) -> Result<UploadResult> {
        // retry transient network failures up to 3 times with exponential
        // backoff (300ms, 600ms). HTTP-status errors and parser errors are
        // NOT retried — those indicate a real problem at the destination,
        // not a flaky link.
        let attempts = 3u32;
        let mut delay_ms = 300u64;
        let mut last_err: Option<anyhow::Error> = None;
        for attempt in 0..attempts {
            let result = match service {
                UploadService::Imgur => {
                    self.upload_imgur(&data, mime, file_name, BUILTIN_IMGUR_CLIENT_ID)
                }
                UploadService::ImgurWithClientId(cid) => {
                    self.upload_imgur(&data, mime, file_name, cid)
                }
                UploadService::Custom(config) => self.upload_custom(&data, mime, file_name, config),
                UploadService::Sftp(target) => upload_sftp(&data, file_name, target),
                UploadService::S3(target) => upload_s3(&data, file_name, target),
                UploadService::Plugin(id) => upload_plugin(id, &data, mime, file_name),
            };
            match result {
                Ok(r) => return Ok(r),
                Err(e) => {
                    // a plugin may already have sent the file before failing, so
                    // a retry could post it twice
                    let transient = !matches!(service, UploadService::Plugin(_))
                        && is_transient_upload_error(&e);
                    if !transient || attempt + 1 == attempts {
                        return Err(e);
                    }
                    tracing::info!(
                        "upload attempt {} failed transiently ({e}); retrying in {}ms",
                        attempt + 1,
                        delay_ms
                    );
                    last_err = Some(e);
                    std::thread::sleep(Duration::from_millis(delay_ms));
                    delay_ms = delay_ms.saturating_mul(2);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow!("upload failed after retries")))
    }

    fn encode_png(image: &RgbaImage, limit: usize) -> Result<UploadData> {
        use std::io::{self, Write};

        // Once the encoded image can't fit, count the remaining writes
        // (including the trailer) without copying a doomed IDAT into a Vec.
        struct PngSink {
            bytes: Cursor<Vec<u8>>,
            total: u64,
            limit: u64,
        }
        impl Write for PngSink {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                let next = self
                    .total
                    .checked_add(data.len() as u64)
                    .ok_or(io::ErrorKind::InvalidData)?;
                if next <= self.limit {
                    self.bytes.write_all(data)?;
                }
                self.total = next;
                Ok(data.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                self.bytes.flush()
            }
        }
        let mut sink = PngSink {
            bytes: Cursor::new(Vec::new()),
            total: 0,
            limit: limit as u64,
        };
        crate::clipboard::write_png(&mut sink, image)?;
        Ok(if sink.total > sink.limit {
            UploadData::TooLarge(sink.total)
        } else {
            UploadData::Bytes(sink.bytes.into_inner())
        })
    }

    fn upload_imgur(
        &self,
        data: &Bytes,
        mime: &str,
        file_name: &str,
        client_id: &str,
    ) -> Result<UploadResult> {
        let form = Form::new().part("image", multipart_file(data, mime, file_name)?);

        let response = self
            .client
            .post("https://api.imgur.com/3/image")
            .header("Authorization", format!("Client-ID {}", client_id))
            .multipart(form)
            .send()?;

        let status = response.status();
        if !status.is_success() {
            return Err(anyhow!("Imgur upload failed with status: {}", status));
        }

        let content_length = response
            .content_length()
            .unwrap_or(MAX_RESPONSE_SIZE as u64 + 1);
        if content_length > MAX_RESPONSE_SIZE as u64 {
            return Err(anyhow!("Response too large"));
        }

        let text = response.text()?;
        if text.len() > MAX_RESPONSE_SIZE {
            return Err(anyhow!("Response too large"));
        }

        let json: serde_json::Value = serde_json::from_str(&text)?;

        let success = json
            .get("success")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !success {
            let error_msg = json
                .get("data")
                .and_then(|d| d.get("error"))
                .and_then(|e| e.as_str())
                .unwrap_or("Unknown error");
            return Err(anyhow!("Imgur error: {}", error_msg));
        }

        let link = json
            .get("data")
            .and_then(|d| d.get("link"))
            .and_then(|l| l.as_str())
            .ok_or_else(|| anyhow!("No link in response"))?;

        if link.len() > MAX_URL_LEN {
            return Err(anyhow!("URL too long"));
        }

        Self::validate_returned_url(link)?;

        let delete_hash = json
            .get("data")
            .and_then(|d| d.get("deletehash"))
            .and_then(|h| h.as_str())
            .filter(|hash| {
                (1..=64).contains(&hash.len()) && hash.bytes().all(|b| b.is_ascii_alphanumeric())
            });

        Ok(UploadResult {
            url: link.to_string(),
            delete_url: delete_hash.map(|hash| format!("https://imgur.com/delete/{hash}")),
            remote: delete_hash.map_or(records::RemoteRef::Url, |hash| records::RemoteRef::Imgur {
                delete_hash: hash.to_string(),
            }),
        })
    }

    pub fn delete_imgur(&self, delete_hash: &str, client_id: &str) -> Result<()> {
        let response = self
            .client
            .delete(format!("https://api.imgur.com/3/image/{delete_hash}"))
            .header("Authorization", format!("Client-ID {client_id}"))
            .send()?;
        let status = response.status();
        // a 404 means the image is already gone, which is what the user wanted
        if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
            return Err(anyhow!("Imgur delete failed with status: {status}"));
        }
        Ok(())
    }

    fn upload_custom(
        &self,
        data: &Bytes,
        mime: &str,
        file_name: &str,
        config: &CustomUploader,
    ) -> Result<UploadResult> {
        if config.request_url.is_empty() {
            return Err(anyhow!("Custom uploader URL not configured"));
        }

        if config.request_url.len() > MAX_URL_LEN {
            return Err(anyhow!("Request URL too long"));
        }

        Self::validate_url_security(&config.request_url)?;
        Self::validate_form_name(&config.file_form_name)?;
        Self::validate_response_path(&config.response_url_path)?;

        let form = Form::new().part(
            config.file_form_name.clone(),
            multipart_file(data, mime, file_name)?,
        );

        let response = self
            .client
            .post(&config.request_url)
            .multipart(form)
            .send()?;

        let status = response.status();
        if !status.is_success() {
            return Err(anyhow!("Upload failed with status: {}", status));
        }

        let content_length = response
            .content_length()
            .unwrap_or(MAX_RESPONSE_SIZE as u64 + 1);
        if content_length > MAX_RESPONSE_SIZE as u64 {
            return Err(anyhow!("Response too large"));
        }

        let text = response.text()?;
        if text.len() > MAX_RESPONSE_SIZE {
            return Err(anyhow!("Response too large"));
        }

        let url = self.extract_url_from_response(&text, &config.response_url_path)?;

        if url.len() > MAX_URL_LEN {
            return Err(anyhow!("URL too long"));
        }

        Self::validate_returned_url(&url)?;

        Ok(UploadResult {
            url,
            delete_url: None,
            remote: records::RemoteRef::Url,
        })
    }

    fn validate_returned_url(url: &str) -> Result<()> {
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return Err(anyhow!("Invalid URL scheme in response"));
        }

        if url.to_lowercase().starts_with("javascript:")
            || url.to_lowercase().starts_with("data:")
            || url.to_lowercase().starts_with("vbscript:")
            || url.to_lowercase().starts_with("file:")
        {
            return Err(anyhow!("Dangerous URL scheme in response"));
        }

        if url.contains('\0') || url.contains('\n') || url.contains('\r') {
            return Err(anyhow!("URL contains invalid characters"));
        }

        if let Ok(parsed) = url::Url::parse(url) {
            if parsed.host_str().is_none() {
                return Err(anyhow!("URL has no host"));
            }
        } else {
            return Err(anyhow!("Invalid URL format in response"));
        }

        Ok(())
    }

    fn extract_url_from_response(&self, text: &str, path: &str) -> Result<String> {
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(text) {
            let parts: Vec<&str> = path.split('.').collect();
            let mut current = &json;

            for part in parts {
                current = current
                    .get(part)
                    .ok_or_else(|| anyhow!("Path '{}' not found in response", path))?;
            }

            if let Some(url) = current.as_str() {
                return Ok(url.to_string());
            }
        }

        let trimmed = text.trim();
        if (trimmed.starts_with("http://") || trimmed.starts_with("https://"))
            && trimmed.len() <= MAX_URL_LEN
            && !trimmed.contains('\n')
        {
            return Ok(trimmed.to_string());
        }

        Err(anyhow!("Could not extract URL from response"))
    }
}

fn upload_plugin(id: &str, data: &[u8], mime: &str, file_name: &str) -> Result<UploadResult> {
    if id.is_empty() {
        return Err(anyhow!("no upload plugin is selected"));
    }
    let upload = PLUGIN_UPLOAD
        .get()
        .ok_or_else(|| anyhow!("plugins are not loaded yet"))?;
    let result = upload(id, data, mime, file_name)?;
    for url in std::iter::once(&result.url).chain(&result.delete_url) {
        if url.len() > MAX_URL_LEN {
            return Err(anyhow!(
                "upload plugin '{id}' returned a URL that is too long"
            ));
        }
        ImageUploader::validate_returned_url(url)
            .map_err(|e| anyhow!("upload plugin '{id}' returned a bad URL: {e}"))?;
    }
    Ok(result)
}

pub fn shared_uploader() -> Result<&'static ImageUploader> {
    let cached = SHARED_UPLOADER.get_or_init(|| ImageUploader::new().map_err(|e| e.to_string()));
    match cached {
        Ok(uploader) => Ok(uploader),
        Err(err) => Err(anyhow!(err.clone())),
    }
}

pub fn copy_url_to_clipboard(url: &str) -> Result<()> {
    if url.len() > MAX_URL_LEN {
        return Err(anyhow!("URL too long"));
    }
    // use ClipboardManager's retry logic so clipboard contention doesn't drop
    // the upload URL silently (direct arboard call fails immediately if busy)
    crate::clipboard::ClipboardManager::new()?.copy_text(url)
}

#[cfg(feature = "sftp")]
fn build_url(template: &str, filename: &str) -> Result<String> {
    if template.is_empty() {
        return Err(anyhow!(
            "public_url_template is empty; set it to something like https://files.example.com/{{filename}}"
        ));
    }
    if !template.starts_with("https://") && !template.starts_with("http://") {
        return Err(anyhow!(
            "public_url_template must start with https:// or http://"
        ));
    }
    let url = template.replace("{filename}", filename);
    if url.len() > MAX_URL_LEN {
        return Err(anyhow!("Constructed URL too long"));
    }
    Ok(url)
}

#[cfg(feature = "sftp")]
fn validate_remote_dir(dir: &str) -> Result<()> {
    if dir.contains("..") {
        return Err(anyhow!("remote_dir cannot contain '..'"));
    }
    if dir.len() > 256 {
        return Err(anyhow!("remote_dir too long"));
    }
    Ok(())
}

#[cfg(feature = "sftp")]
fn validate_host(host: &str) -> Result<()> {
    if host.is_empty() {
        return Err(anyhow!("host is empty"));
    }
    if host.len() > 253 {
        return Err(anyhow!("host too long"));
    }
    if !host
        .chars()
        .all(|c| c.is_alphanumeric() || c == '.' || c == '-' || c == ':')
    {
        return Err(anyhow!("host contains invalid characters"));
    }
    Ok(())
}

#[cfg(any(feature = "sftp", feature = "plugin-runtime"))]
const BLOCKED_HOSTS: &[&str] = &[
    "localhost",
    "127.0.0.1",
    "::1",
    "0.0.0.0",
    "metadata.google.internal",
    "metadata.google.com",
    "metadata",
    "instance-data",
    "burpcollaborator.net",
    "oastify.com",
];

/// reject hosts that resolve to private / loopback / cloud-metadata IP ranges,
/// and return the vetted socket addresses. the caller must connect to these
/// exact addresses rather than re-resolving the hostname: a rebinding resolver
/// can hand a public IP to a validation-only lookup and a private one to the
/// real connect, so pinning the checked address is what actually closes the gap.
#[cfg(any(feature = "sftp", feature = "plugin-runtime"))]
pub(crate) fn validate_resolved_host(host: &str, port: u16) -> Result<Vec<SocketAddr>> {
    let host_lower = host.to_lowercase();
    for blocked in BLOCKED_HOSTS {
        if host_lower == *blocked || host_lower.ends_with(&format!(".{}", blocked)) {
            return Err(anyhow!("Host not allowed: {}", blocked));
        }
    }
    if host_lower.starts_with("169.254.") || host_lower.contains("169.254.169.254") {
        return Err(anyhow!("Cloud metadata endpoints are blocked"));
    }
    if ImageUploader::is_private_ip_string(&host_lower) {
        return Err(anyhow!("Private IP ranges are blocked"));
    }

    let host_with_port = format!("{}:{}", host, port);
    let resolved: Vec<SocketAddr> = host_with_port
        .to_socket_addrs()
        .map_err(|e| anyhow!("Could not resolve hostname: {}", e))?
        .collect();
    if resolved.is_empty() {
        return Err(anyhow!("Could not resolve hostname"));
    }
    for addr in &resolved {
        if ImageUploader::is_private_ip(addr.ip()) {
            return Err(anyhow!("Host resolves to private/internal IP"));
        }
    }

    Ok(resolved)
}

// classify whether an upload error is worth retrying. We retry on
// timeouts, connection resets, dropped DNS, and 5xx-shaped server errors —
// not on auth failures or 4xx (retrying those would just hammer a server
// telling us "no"). Heuristic matches against the anyhow chain text, so we
// don't have to thread reqwest::Error types through every layer.
fn is_transient_upload_error(e: &anyhow::Error) -> bool {
    let text = format!("{:#}", e).to_lowercase();
    let transient_markers = [
        "timed out",
        "timeout",
        "connection reset",
        "connection refused",
        "broken pipe",
        "tls handshake",
        "name resolution",
        "name or service not known",
        "temporary failure",
        "server misbehaving",
        "stream closed",
    ];
    // match the status position only, so a 503 in a file name never retries
    let server_error = ["502", "503", "504"].iter().any(|code| {
        text.contains(&format!("status: {code}")) || text.contains(&format!("status {code}"))
    });
    server_error || transient_markers.iter().any(|m| text.contains(m))
}

pub fn mime_for(ext: &str) -> Option<&'static str> {
    Some(match ext.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        "jxl" => "image/jxl",
        "mp4" => "video/mp4",
        _ => return None,
    })
}

#[cfg(feature = "sftp")]
#[derive(Debug, Clone, PartialEq)]
enum HostKeyRefusal {
    Unknown { fingerprint: String },
    Rejected(String),
}

#[cfg(feature = "sftp")]
fn accept_sftp_host_key(
    path: &std::path::Path,
    host_port: &str,
    fingerprint: &str,
    refusal: &Arc<std::sync::Mutex<Option<HostKeyRefusal>>>,
) -> bool {
    let reject = |why: HostKeyRefusal| {
        *refusal.lock().unwrap() = Some(why);
        false
    };
    if fingerprint.is_empty() {
        return reject(HostKeyRefusal::Rejected(format!(
            "SSH server {host_port} offered an empty host fingerprint"
        )));
    }
    match known_hosts::verify(path, host_port, fingerprint) {
        Ok(known_hosts::TrustDecision::Trusted) => true,
        Ok(known_hosts::TrustDecision::Unknown) => reject(HostKeyRefusal::Unknown {
            fingerprint: fingerprint.to_string(),
        }),
        Ok(known_hosts::TrustDecision::Mismatch { stored }) => {
            reject(HostKeyRefusal::Rejected(format!(
                "SSH host key mismatch for {host_port}: stored {stored}, server now offers \
                 {fingerprint}. If this is intentional, forget the host in Settings > SSH \
                 known hosts and reconnect."
            )))
        }
        Err(error) => reject(HostKeyRefusal::Rejected(format!(
            "SSH host trust check failed for {host_port}: {error:#}"
        ))),
    }
}

// confirm_new_key(host_port, fingerprint) decides whether an unseen server key gets
// pinned; the test then reruns once against the pinned key
#[cfg(feature = "sftp")]
pub fn test_connection_sftp(
    target: &SftpTarget,
    confirm_new_key: &dyn Fn(&str, &str) -> bool,
) -> Result<Vec<TestStep>> {
    use russh::client;
    use russh::keys::HashAlg;
    use russh_sftp::client::SftpSession;
    use std::sync::{Arc, Mutex};

    let mut steps: Vec<TestStep> = Vec::new();

    if let Err(e) = validate_host(&target.host) {
        steps.push(TestStep::fail("validate-host", e.to_string()));
        return Ok(steps);
    }
    steps.push(TestStep::ok("validate-host", target.host.clone()));

    if let Err(e) = validate_remote_dir(&target.remote_dir) {
        steps.push(TestStep::fail("validate-remote-dir", e.to_string()));
        return Ok(steps);
    }

    let addrs = match validate_resolved_host(&target.host, target.port.max(1)) {
        Ok(a) => a,
        Err(e) => {
            steps.push(TestStep::fail("resolve-host", e.to_string()));
            return Ok(steps);
        }
    };
    steps.push(TestStep::ok(
        "resolve-host",
        format!("{}:{}", target.host, target.port.max(1)),
    ));

    let known_hosts_path = match known_hosts::KnownHosts::default_path() {
        Some(p) => p,
        None => {
            steps.push(TestStep::fail(
                "known-hosts",
                "can't resolve config dir for ssh_known_hosts.toml".into(),
            ));
            return Ok(steps);
        }
    };

    let host = target.host.clone();
    let port = target.port.max(1);
    let username = target.username.clone();
    let password = target.password.clone();
    let key_path = target.private_key_path.clone();
    let key_pass = target.private_key_passphrase.clone();
    let remote_dir = target.remote_dir.clone();
    let host_port = known_hosts::host_key(&host, port);
    let mismatch_error: Arc<Mutex<Option<HostKeyRefusal>>> = Arc::new(Mutex::new(None));
    let mismatch_for_handler = Arc::clone(&mismatch_error);
    let (pin_host_port, pin_path) = (host_port.clone(), known_hosts_path.clone());

    struct VerifyHostKey {
        host_port: String,
        known_hosts_path: std::path::PathBuf,
        mismatch_error: Arc<Mutex<Option<HostKeyRefusal>>>,
    }

    impl client::Handler for VerifyHostKey {
        type Error = russh::Error;
        async fn check_server_key(
            &mut self,
            key: &russh::keys::PublicKeyOrCertificate,
        ) -> std::result::Result<bool, Self::Error> {
            let fp = key.public_key().fingerprint(HashAlg::Sha256).to_string();
            Ok(accept_sftp_host_key(
                &self.known_hosts_path,
                &self.host_port,
                &fp,
                &self.mismatch_error,
            ))
        }
    }

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            steps.push(TestStep::fail("runtime", e.to_string()));
            return Ok(steps);
        }
    };

    let result = runtime.block_on(async move {
        let handler = VerifyHostKey {
            host_port: host_port.clone(),
            known_hosts_path: known_hosts_path.clone(),
            mismatch_error: mismatch_for_handler,
        };
        let config = Arc::new(client::Config {
            inactivity_timeout: Some(std::time::Duration::from_secs(UPLOAD_TIMEOUT_SECS)),
            ..Default::default()
        });
        // dial the vetted address, not the hostname; the host key is still
        // verified against the hostname-keyed known_hosts entry
        let mut session = client::connect(config, &addrs[..], handler)
            .await
            .map_err(|e| format!("{}", e))?;
        steps.push(TestStep::ok("connect", format!("{}:{}", host, port)));

        let mut auth_ok = false;
        if !key_path.is_empty() {
            match load_private_key(&key_path, &key_pass) {
                Ok(pk) => {
                    let pkwha =
                        russh::keys::key::PrivateKeyWithHashAlg::new(std::sync::Arc::new(pk), None);
                    match session.authenticate_publickey(&username, pkwha).await {
                        Ok(r) if r.success() => {
                            steps.push(TestStep::ok("auth-publickey", key_path.clone()));
                            auth_ok = true;
                        }
                        Ok(_) => steps.push(TestStep::fail(
                            "auth-publickey",
                            "server rejected the key (not in authorized_keys?)".into(),
                        )),
                        Err(e) => steps.push(TestStep::fail("auth-publickey", e.to_string())),
                    }
                }
                Err(e) => steps.push(TestStep::fail("auth-publickey", e.to_string())),
            }
        }
        if !auth_ok && !password.is_empty() {
            match session.authenticate_password(&username, &password).await {
                Ok(r) if r.success() => {
                    steps.push(TestStep::ok("auth-password", username.clone()));
                    auth_ok = true;
                }
                Ok(_) => steps.push(TestStep::fail(
                    "auth-password",
                    "server rejected the password".into(),
                )),
                Err(e) => steps.push(TestStep::fail("auth-password", e.to_string())),
            }
        }
        if !auth_ok {
            return Err("no auth method succeeded".to_string());
        }

        let channel = session
            .channel_open_session()
            .await
            .map_err(|e| format!("channel: {e}"))?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|e| format!("sftp subsystem: {e}"))?;
        let sftp = SftpSession::new(channel.into_stream())
            .await
            .map_err(|e| format!("sftp session: {e}"))?;
        steps.push(TestStep::ok("sftp-subsystem", "opened".into()));

        let probe_path = if remote_dir.is_empty() {
            "."
        } else {
            remote_dir.as_str()
        };
        match sftp.read_dir(probe_path).await {
            Ok(_) => {
                steps.push(TestStep::ok(
                    "read-remote-dir",
                    format!("{} listed", probe_path),
                ));
            }
            Err(e) => steps.push(TestStep::fail("read-remote-dir", e.to_string())),
        }

        Ok::<Vec<TestStep>, String>(steps)
    });

    let refusal = mismatch_error.lock().unwrap().take();
    match refusal {
        Some(HostKeyRefusal::Unknown { fingerprint }) => {
            if !confirm_new_key(&pin_host_port, &fingerprint) {
                return Ok(vec![TestStep::fail(
                    "host-key",
                    format!("{pin_host_port} offered {fingerprint}, which was not trusted"),
                )]);
            }
            if let Err(error) = known_hosts::trust(&pin_path, &pin_host_port, &fingerprint) {
                return Ok(vec![TestStep::fail("host-key", format!("{error:#}"))]);
            }
            return test_connection_sftp(target, &|_, _| false);
        }
        Some(HostKeyRefusal::Rejected(msg)) => return Ok(vec![TestStep::fail("host-key", msg)]),
        None => {}
    }

    match result {
        Ok(steps) => Ok(steps),
        Err(e) => Err(anyhow!("{e}")),
    }
}

#[cfg(not(feature = "sftp"))]
pub fn test_connection_sftp(
    _target: &SftpTarget,
    _confirm_new_key: &dyn Fn(&str, &str) -> bool,
) -> Result<Vec<TestStep>> {
    Err(anyhow!(
        "SFTP support not compiled in — rebuild with --features sftp"
    ))
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct TestStep {
    pub step: String,
    pub ok: bool,
    pub detail: String,
}

impl TestStep {
    fn ok(step: &str, detail: String) -> Self {
        Self {
            step: step.to_string(),
            ok: true,
            detail,
        }
    }
    fn fail(step: &str, detail: String) -> Self {
        Self {
            step: step.to_string(),
            ok: false,
            detail,
        }
    }
}

// dry-run probe for Imgur: hits api.imgur.com/3/credits with the configured
// Client-ID. 200 = creds work and rate-limit is reported in the detail string.
// 401/403 = bad client-id. anything else = the API itself is unhappy.
pub fn test_connection_imgur(client_id: &str) -> Result<Vec<TestStep>> {
    let mut steps: Vec<TestStep> = Vec::new();
    let effective_cid = if client_id.trim().is_empty() {
        steps.push(TestStep::ok("client-id", "(shared bot key)".into()));
        BUILTIN_IMGUR_CLIENT_ID
    } else {
        steps.push(TestStep::ok("client-id", "(custom)".into()));
        client_id.trim()
    };

    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("capscr/1.0")
        .build()
        .map_err(|e| anyhow!("HTTP client init failed: {e}"))?;

    let resp = match client
        .get("https://api.imgur.com/3/credits")
        .header("Authorization", format!("Client-ID {}", effective_cid))
        .send()
    {
        Ok(r) => r,
        Err(e) => {
            steps.push(TestStep::fail("request", e.to_string()));
            return Ok(steps);
        }
    };
    let status = resp.status();
    let body = resp.text().unwrap_or_default();
    if status.is_success() {
        // try to surface the rate-limit fields without pulling serde_json
        // — quick string carving is fine for an opportunistic probe
        let snippet = body
            .chars()
            .take(200)
            .collect::<String>()
            .replace('\n', " ");
        steps.push(TestStep::ok("api-credits", snippet));
    } else if status.as_u16() == 401 || status.as_u16() == 403 {
        steps.push(TestStep::fail(
            "api-credits",
            format!("{} — client-id rejected", status),
        ));
    } else {
        steps.push(TestStep::fail(
            "api-credits",
            format!(
                "HTTP {} — {}",
                status,
                body.chars().take(200).collect::<String>()
            ),
        ));
    }
    Ok(steps)
}

// dry-run probe for Custom HTTP: sends an OPTIONS request to the configured
// URL. 2xx/3xx/405 = endpoint exists and is reachable. anything else = the
// configured URL is wrong, the host is down, or the SSRF guard rejected it.
pub fn test_connection_custom(uploader: &CustomUploader) -> Result<Vec<TestStep>> {
    let mut steps: Vec<TestStep> = Vec::new();
    let url = uploader.request_url.trim();
    if url.is_empty() {
        steps.push(TestStep::fail("url", "post url is empty".into()));
        return Ok(steps);
    }
    steps.push(TestStep::ok("url", url.into()));

    let parsed = match url::Url::parse(url) {
        Ok(u) => u,
        Err(e) => {
            steps.push(TestStep::fail("parse-url", e.to_string()));
            return Ok(steps);
        }
    };
    if parsed.scheme() != "https" {
        steps.push(TestStep::fail(
            "scheme",
            "https only — plain http is rejected by the uploader".into(),
        ));
        return Ok(steps);
    }
    steps.push(TestStep::ok("scheme", "https".into()));

    if let Err(error) = ImageUploader::validate_url_security(url) {
        steps.push(TestStep::fail("validate-url", error.to_string()));
        return Ok(steps);
    }
    if let Some(host) = parsed.host_str() {
        steps.push(TestStep::ok(
            "resolve-host",
            format!("{}:{}", host, parsed.port_or_known_default().unwrap_or(443)),
        ));
    }

    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("capscr/1.0")
        .https_only(true)
        .no_proxy()
        .dns_resolver(ssrf_validating_resolver())
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| anyhow!("HTTP client init failed: {e}"))?;

    let resp = match client.request(reqwest::Method::OPTIONS, url).send() {
        Ok(r) => r,
        Err(e) => {
            steps.push(TestStep::fail("options-request", e.to_string()));
            return Ok(steps);
        }
    };
    let status = resp.status();
    // OPTIONS isn't universally supported. treat 2xx, 3xx, and 405
    // (Method Not Allowed — server is reachable but doesn't speak OPTIONS) as
    // OK; anything else means we couldn't reach a working endpoint
    let ok = status.is_success() || status.is_redirection() || status.as_u16() == 405;
    if ok {
        steps.push(TestStep::ok(
            "options-request",
            format!("HTTP {} — endpoint reachable", status),
        ));
    } else {
        let body = resp.text().unwrap_or_default();
        steps.push(TestStep::fail(
            "options-request",
            format!(
                "HTTP {} — {}",
                status,
                body.chars().take(200).collect::<String>()
            ),
        ));
    }
    Ok(steps)
}

#[cfg(feature = "sftp")]
enum SftpOp<'a> {
    // run_sftp blocks until the write completes. Borrow the checked upload
    // instead of copying up to 32 MiB for each attempt.
    Write { path: String, data: &'a [u8] },
    Remove { path: String },
}

#[cfg(feature = "sftp")]
fn sftp_remote_path(remote_dir: &str, filename: &str) -> String {
    if remote_dir.is_empty() {
        filename.to_string()
    } else {
        format!("{}/{}", remote_dir.trim_end_matches('/'), filename)
    }
}

#[cfg(feature = "sftp")]
pub fn upload_sftp(data: &[u8], file_name: &str, target: &SftpTarget) -> Result<UploadResult> {
    validate_remote_dir(&target.remote_dir)?;
    let filename = uniquify_remote_filename(&sanitize_remote_filename(file_name));
    let remote_path = sftp_remote_path(&target.remote_dir, &filename);
    run_sftp(
        target,
        SftpOp::Write {
            path: remote_path.clone(),
            data,
        },
    )?;
    Ok(UploadResult {
        url: build_url(&target.public_url_template, &filename)?,
        delete_url: None,
        remote: records::RemoteRef::Sftp {
            host: target.host.clone(),
            port: target.port.max(1),
            username: target.username.clone(),
            remote_path,
        },
    })
}

#[cfg(feature = "sftp")]
pub fn delete_sftp(target: &SftpTarget, remote: &records::RemoteRef) -> Result<()> {
    let records::RemoteRef::Sftp {
        host,
        port,
        username,
        remote_path,
    } = remote
    else {
        return Err(anyhow!("not an SFTP upload"));
    };
    if *host != target.host || *port != target.port.max(1) || *username != target.username {
        return Err(anyhow!(
            "the SFTP server settings changed since this upload; remove {remote_path} on {host} by hand"
        ));
    }
    run_sftp(
        target,
        SftpOp::Remove {
            path: remote_path.clone(),
        },
    )
}

#[cfg(feature = "sftp")]
fn run_sftp(target: &SftpTarget, op: SftpOp<'_>) -> Result<()> {
    use russh::client;
    use russh::keys::HashAlg;
    use russh_sftp::client::SftpSession;
    use russh_sftp::protocol::OpenFlags;
    use std::sync::{Arc, Mutex};
    use tokio::io::AsyncWriteExt;

    validate_host(&target.host)?;
    let addrs = validate_resolved_host(&target.host, target.port.max(1))?;

    let host = target.host.clone();
    let port = target.port.max(1);
    let username = target.username.clone();
    let password = target.password.clone();
    let target_key_path = target.private_key_path.clone();
    let target_key_passphrase = target.private_key_passphrase.clone();

    // uploads only talk to pinned host keys: an unseen key is refused because no
    // one may be watching (hotkey capture), and a changed key aborts until the
    // user forgets the stored one, since rotation and mitm look the same here
    let known_hosts_path = known_hosts::KnownHosts::default_path()
        .ok_or_else(|| anyhow!("can't resolve config dir for ssh_known_hosts.toml"))?;
    // mismatch_error captures the structured rejection reason inside the
    // async handler so we can surface a friendly message after block_on returns
    let mismatch_error: Arc<Mutex<Option<HostKeyRefusal>>> = Arc::new(Mutex::new(None));

    struct VerifyHostKey {
        host_port: String,
        known_hosts_path: std::path::PathBuf,
        mismatch_error: Arc<Mutex<Option<HostKeyRefusal>>>,
    }

    impl client::Handler for VerifyHostKey {
        type Error = russh::Error;
        async fn check_server_key(
            &mut self,
            key: &russh::keys::PublicKeyOrCertificate,
        ) -> std::result::Result<bool, Self::Error> {
            let fp = key.public_key().fingerprint(HashAlg::Sha256).to_string();
            Ok(accept_sftp_host_key(
                &self.known_hosts_path,
                &self.host_port,
                &fp,
                &self.mismatch_error,
            ))
        }
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| anyhow!("SFTP runtime init failed: {e}"))?;

    let host_port = known_hosts::host_key(&host, port);
    let mismatch_error_for_handler = Arc::clone(&mismatch_error);
    let connect_result: Result<()> = runtime.block_on(async move {
        let handler = VerifyHostKey {
            host_port: host_port.clone(),
            known_hosts_path: known_hosts_path.clone(),
            mismatch_error: mismatch_error_for_handler,
        };
        let config = Arc::new(client::Config {
            inactivity_timeout: Some(std::time::Duration::from_secs(UPLOAD_TIMEOUT_SECS)),
            ..Default::default()
        });
        // dial the vetted address, not the hostname; the host key is still
        // verified against the hostname-keyed known_hosts entry
        let mut session = client::connect(config, &addrs[..], handler)
            .await
            .map_err(|e| anyhow!("SFTP connect to {}:{} failed: {}", host, port, e))?;

        // try public-key auth first when a key path is configured; fall
        // through to password only on key-auth failure with a password set.
        // key path + password BOTH empty errors out below.
        let key_path = target_key_path.clone();
        let key_pass = target_key_passphrase.clone();
        let mut auth_ok = false;
        let mut auth_diag: Vec<String> = Vec::new();
        if !key_path.is_empty() {
            match load_private_key(&key_path, &key_pass) {
                Ok(pk) => {
                    let pkwha =
                        russh::keys::key::PrivateKeyWithHashAlg::new(std::sync::Arc::new(pk), None);
                    match session.authenticate_publickey(&username, pkwha).await {
                        Ok(r) if r.success() => auth_ok = true,
                        Ok(_) => auth_diag.push(
                            "publickey: server rejected the key (not in authorized_keys?)".into(),
                        ),
                        Err(e) => auth_diag.push(format!("publickey: {e}")),
                    }
                }
                Err(e) => auth_diag.push(format!("publickey: {e}")),
            }
        }
        if !auth_ok && !password.is_empty() {
            match session.authenticate_password(&username, &password).await {
                Ok(r) if r.success() => auth_ok = true,
                Ok(_) => auth_diag.push("password: server rejected the password".into()),
                Err(e) => auth_diag.push(format!("password: {e}")),
            }
        }
        if !auth_ok {
            let summary = if auth_diag.is_empty() {
                "no authentication method configured (set a private key or password)".to_string()
            } else {
                auth_diag.join("; ")
            };
            return Err(anyhow!("SFTP authentication failed — {summary}"));
        }

        let channel = session
            .channel_open_session()
            .await
            .map_err(|e| anyhow!("SFTP channel_open_session failed: {e}"))?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|e| anyhow!("SFTP request_subsystem failed: {e}"))?;

        let sftp = SftpSession::new(channel.into_stream())
            .await
            .map_err(|e| anyhow!("SFTP session init failed: {e}"))?;

        match op {
            SftpOp::Write { path, data } => {
                let mut file = sftp
                    .open_with_flags(
                        &path,
                        OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE,
                    )
                    .await
                    .map_err(|e| anyhow!("SFTP open '{}' for write failed: {e}", path))?;

                if let Err(e) = file.write_all(data).await {
                    // best-effort cleanup so a partial upload doesn't leave a 0-byte
                    // or truncated file on the server.
                    let _ = file.shutdown().await;
                    let _ = sftp.remove_file(&path).await;
                    return Err(anyhow!("SFTP write_all failed: {e}"));
                }
                if let Err(e) = file.shutdown().await {
                    return Err(anyhow!("SFTP file close failed: {e}"));
                }
            }
            SftpOp::Remove { path } => match sftp.remove_file(&path).await {
                Ok(()) => {}
                // already gone counts as deleted
                Err(russh_sftp::client::error::Error::Status(status))
                    if matches!(
                        status.status_code,
                        russh_sftp::protocol::StatusCode::NoSuchFile
                    ) => {}
                Err(e) => return Err(anyhow!("SFTP remove '{path}' failed: {e}")),
            },
        }

        Ok(())
    });

    // host-key mismatch surfaces as a connection-aborted-by-handler russh
    // error; prefer the structured message captured by VerifyHostKey so the
    // user knows it's a fingerprint problem and not a network blip.
    let refusal = mismatch_error.lock().unwrap().take();
    match refusal {
        Some(HostKeyRefusal::Unknown { fingerprint }) => {
            return Err(anyhow!(
                "unknown SFTP host key {fingerprint} for {}; run Test connection in \
                 Destinations to review and trust it",
                known_hosts::host_key(&target.host, target.port.max(1))
            ))
        }
        Some(HostKeyRefusal::Rejected(msg)) => return Err(anyhow!("{msg}")),
        None => {}
    }
    connect_result
}

#[cfg(not(feature = "sftp"))]
pub fn delete_sftp(_target: &SftpTarget, _remote: &records::RemoteRef) -> Result<()> {
    Err(anyhow!("SFTP support not compiled in"))
}

#[cfg(not(feature = "sftp"))]
pub fn upload_sftp(_data: &[u8], _file_name: &str, _target: &SftpTarget) -> Result<UploadResult> {
    Err(anyhow!(
        "SFTP support not compiled in — rebuild with --features sftp (or restore the default feature set)"
    ))
}

#[cfg(feature = "sftp")]
fn load_private_key(path: &str, passphrase: &str) -> Result<russh::keys::ssh_key::PrivateKey> {
    use russh::keys::ssh_key::PrivateKey;

    let path_buf = std::path::PathBuf::from(path);
    let canonical = path_buf
        .canonicalize()
        .map_err(|e| anyhow!("can't canonicalize SSH key path '{}': {e}", path))?;
    // canonicalize collapses any '..' before we read; this rejects nothing
    // operationally (the user picks the file) but means logs always show the
    // real on-disk location instead of whatever they typed.
    let body = std::fs::read(&canonical)
        .map_err(|e| anyhow!("can't read SSH key from {:?}: {e}", canonical))?;
    let key = PrivateKey::from_openssh(&body)
        .map_err(|e| anyhow!("SSH key parse failed (expected OpenSSH PEM): {e}"))?;
    if key.is_encrypted() {
        if passphrase.is_empty() {
            return Err(anyhow!(
                "SSH key at {:?} is passphrase-protected — set the passphrase in Destinations",
                canonical
            ));
        }
        key.decrypt(passphrase.as_bytes())
            .map_err(|e| anyhow!("SSH key decrypt failed (bad passphrase?): {e}"))
    } else {
        Ok(key)
    }
}

fn sanitize_remote_filename(name: &str) -> String {
    let trimmed = std::path::Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("upload");
    let cleaned: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .take(120)
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "upload".to_string()
    } else {
        cleaned
    }
}

fn uniquify_remote_filename(name: &str) -> String {
    let path = std::path::Path::new(name);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("upload");
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("bin");
    let now = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
    let id = &uuid::Uuid::new_v4().as_simple().to_string()[..8];
    format!("{}_{}_{}.{}", stem, now, id, ext)
}

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

fn hmac_sha256(key: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let mut mac = HmacSha256::new_from_slice(key).map_err(|e| anyhow!("invalid hmac key: {e}"))?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().to_vec())
}

fn sign_s3_request(
    method: &str,
    request_url: &url::Url,
    region: &str,
    access_key_id: &str,
    secret_access_key: &str,
    payload_sha256: &str,
    date_utc: chrono::DateTime<chrono::Utc>,
) -> Result<String> {
    let date_str = date_utc.format("%Y%m%dT%H%M%SZ").to_string();
    let date_only = date_utc.format("%Y%m%d").to_string();

    let path = request_url.path();
    let query = request_url.query().unwrap_or("");
    let host = request_url
        .host_str()
        .ok_or_else(|| anyhow!("no host in url"))?;
    let host_header = if let Some(port) = request_url.port() {
        format!("{}:{}", host, port)
    } else {
        host.to_string()
    };

    let canonical_headers = format!(
        "host:{}\nx-amz-content-sha256:{}\nx-amz-date:{}\n",
        host_header, payload_sha256, date_str
    );
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";

    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        method, path, query, canonical_headers, signed_headers, payload_sha256
    );

    let mut hasher = Sha256::new();
    hasher.update(canonical_request.as_bytes());
    let canonical_request_hash = hex::encode(hasher.finalize());

    let credential_scope = format!("{}/{}/s3/aws4_request", date_only, region);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{}\n{}",
        date_str, credential_scope, canonical_request_hash
    );

    let k_secret = format!("AWS4{}", secret_access_key);
    let k_date = hmac_sha256(k_secret.as_bytes(), date_only.as_bytes())?;
    let k_region = hmac_sha256(&k_date, region.as_bytes())?;
    let k_service = hmac_sha256(&k_region, b"s3")?;
    let k_signing = hmac_sha256(&k_service, b"aws4_request")?;

    let signature_bytes = hmac_sha256(&k_signing, string_to_sign.as_bytes())?;
    let signature = hex::encode(signature_bytes);

    let auth_header = format!(
        "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
        access_key_id, credential_scope, signed_headers, signature
    );

    Ok(auth_header)
}

fn validate_s3_target(target: &S3Target) -> Result<()> {
    if target.bucket.is_empty() || target.bucket.len() > 255 {
        return Err(anyhow!("S3 bucket name has an invalid length"));
    }
    let region = target.region.as_bytes();
    if region.is_empty()
        || region.len() > 64
        || !region[0].is_ascii_alphanumeric()
        || !region[region.len() - 1].is_ascii_alphanumeric()
        || !region
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
    {
        return Err(anyhow!("S3 region has an invalid format"));
    }
    if target.endpoint.is_empty() {
        let bucket = target.bucket.as_bytes();
        let valid_labels = target.bucket.split('.').all(|label| {
            let bytes = label.as_bytes();
            !bytes.is_empty()
                && bytes[0].is_ascii_alphanumeric()
                && bytes[bytes.len() - 1].is_ascii_alphanumeric()
                && bytes.iter().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-'
                })
        });
        if bucket.len() < 3
            || bucket.len() > 63
            || !valid_labels
            || target.bucket.parse::<Ipv4Addr>().is_ok()
        {
            return Err(anyhow!("S3 bucket name has an invalid format"));
        }
    }
    Ok(())
}

fn s3_object_url(target: &S3Target, filename: &str) -> Result<url::Url> {
    let request_url_str = if target.endpoint.is_empty() {
        format!(
            "https://{}.s3.{}.amazonaws.com/{}",
            target.bucket, target.region, filename
        )
    } else {
        let mut ep = target.endpoint.clone();
        if !ep.contains("://") {
            ep = format!("https://{}", ep);
        }
        let mut url =
            url::Url::parse(&ep).map_err(|e| anyhow!("invalid custom endpoint URL: {e}"))?;
        {
            let mut path_segments = url
                .path_segments_mut()
                .map_err(|_| anyhow!("cannot modify path of endpoint"))?;
            path_segments.push(&target.bucket);
            path_segments.push(filename);
        }
        url.to_string()
    };

    let request_url = url::Url::parse(&request_url_str)?;
    validate_outbound_url(request_url.as_str())?;
    Ok(request_url)
}

fn s3_client() -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(UPLOAD_TIMEOUT_SECS))
        .user_agent("capscr/1.0")
        .https_only(true)
        .no_proxy()
        .dns_resolver(ssrf_validating_resolver())
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

fn s3_failure(what: &str, response: reqwest::blocking::Response) -> Result<anyhow::Error> {
    let status = response.status();
    let mut err_body = Vec::new();
    response
        .take(MAX_RESPONSE_SIZE as u64 + 1)
        .read_to_end(&mut err_body)?;
    let truncated = err_body.len() > MAX_RESPONSE_SIZE;
    err_body.truncate(MAX_RESPONSE_SIZE);
    let mut err_body = String::from_utf8_lossy(&err_body).into_owned();
    if truncated {
        err_body.push_str("...");
    }
    Ok(anyhow!("S3 {what} failed with status {status}: {err_body}"))
}

/// sha256 of an empty body, the payload hash a DELETE signs
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

pub fn delete_s3(target: &S3Target, remote: &records::RemoteRef) -> Result<()> {
    let records::RemoteRef::S3 { object_url, key } = remote else {
        return Err(anyhow!("not an S3 upload"));
    };
    validate_s3_target(target)?;
    let request_url = s3_object_url(target, key)?;
    // the stored url must be what the current settings would sign, so the
    // current credentials never go to a bucket they weren't uploaded with
    if request_url.as_str() != object_url {
        return Err(anyhow!(
            "the S3 bucket or endpoint changed since this upload; remove {key} there by hand"
        ));
    }
    let date_utc = chrono::Utc::now();
    let auth_header = sign_s3_request(
        "DELETE",
        &request_url,
        &target.region,
        &target.access_key_id,
        &target.secret_access_key,
        EMPTY_SHA256,
        date_utc,
    )?;
    let response = s3_client()?
        .delete(request_url)
        .header("Authorization", auth_header)
        .header("x-amz-date", date_utc.format("%Y%m%dT%H%M%SZ").to_string())
        .header("x-amz-content-sha256", EMPTY_SHA256)
        .send()
        .map_err(|e| anyhow!("S3 delete request failed: {e}"))?;
    if !response.status().is_success() {
        return Err(s3_failure("delete", response)?);
    }
    Ok(())
}

// Hash and send the same immutable bytes. A retry gets a fresh body but
// shares the original allocation, just like multipart uploads.
fn s3_payload(data: &Bytes) -> (String, reqwest::blocking::Body) {
    (hex::encode(Sha256::digest(data)), data.clone().into())
}

pub fn upload_s3(data: &Bytes, file_name: &str, target: &S3Target) -> Result<UploadResult> {
    validate_s3_target(target)?;
    let safe = sanitize_remote_filename(file_name);
    let filename = uniquify_remote_filename(&safe);
    let request_url = s3_object_url(target, &filename)?;

    let (payload_sha256, body) = s3_payload(data);

    let date_utc = chrono::Utc::now();
    let date_str = date_utc.format("%Y%m%dT%H%M%SZ").to_string();

    let auth_header = sign_s3_request(
        "PUT",
        &request_url,
        &target.region,
        &target.access_key_id,
        &target.secret_access_key,
        &payload_sha256,
        date_utc,
    )?;

    let response = s3_client()?
        .put(request_url.clone())
        .header("Authorization", auth_header)
        .header("x-amz-date", date_str)
        .header("x-amz-content-sha256", payload_sha256)
        .body(body)
        .send()
        .map_err(|e| anyhow!("S3 upload request failed: {e}"))?;

    if !response.status().is_success() {
        return Err(s3_failure("upload", response)?);
    }

    let public_url = if !target.public_url_template.is_empty() {
        target.public_url_template.replace("{filename}", &filename)
    } else if target.endpoint.is_empty() {
        format!(
            "https://{}.s3.{}.amazonaws.com/{}",
            target.bucket, target.region, filename
        )
    } else {
        request_url.to_string()
    };

    Ok(UploadResult {
        url: public_url,
        delete_url: None,
        remote: records::RemoteRef::S3 {
            object_url: request_url.to_string(),
            key: filename,
        },
    })
}

pub fn test_connection_s3(target: &S3Target) -> Result<Vec<TestStep>> {
    let mut steps = Vec::new();

    if let Err(error) = validate_s3_target(target) {
        steps.push(TestStep::fail("config", error.to_string()));
        return Ok(steps);
    }
    if target.access_key_id.is_empty() {
        steps.push(TestStep::fail("config", "Access Key ID is empty".into()));
        return Ok(steps);
    }
    if target.secret_access_key.is_empty() {
        steps.push(TestStep::fail(
            "config",
            "Secret Access Key is empty".into(),
        ));
        return Ok(steps);
    }
    steps.push(TestStep::ok(
        "config",
        "Configuration parameters valid".into(),
    ));

    let test_data = Bytes::from_static(b"capscr connection test");
    let file_name = "connection_test.txt";

    match upload_s3(&test_data, file_name, target) {
        Ok(res) => {
            steps.push(TestStep::ok(
                "upload",
                format!("Uploaded test file successfully! Public URL: {}", res.url),
            ));
        }
        Err(e) => {
            steps.push(TestStep::fail("upload", format!("Upload failed: {e}")));
        }
    }

    Ok(steps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "sftp")]
    #[test]
    fn sftp_host_key_check_accepts_known_and_rejects_changed_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ssh_known_hosts.toml");
        let rejection = Arc::new(std::sync::Mutex::new(None));
        known_hosts::trust(&path, "host:22", "SHA256:first").unwrap();

        let check = |fingerprint| accept_sftp_host_key(&path, "host:22", fingerprint, &rejection);

        assert!(check("SHA256:first"));
        assert!(rejection.lock().unwrap().is_none());

        assert!(!check("SHA256:changed"));
        let Some(HostKeyRefusal::Rejected(message)) = rejection.lock().unwrap().clone() else {
            panic!("expected a rejection");
        };
        assert!(message.contains("mismatch"), "{message}");
        assert!(message.contains("SHA256:first"), "{message}");
    }

    #[cfg(feature = "sftp")]
    #[test]
    fn sftp_host_key_check_refuses_an_unseen_key_without_storing_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ssh_known_hosts.toml");
        let rejection = Arc::new(std::sync::Mutex::new(None));
        assert!(!accept_sftp_host_key(
            &path,
            "host:22",
            "SHA256:new",
            &rejection
        ));
        assert_eq!(
            rejection.lock().unwrap().clone(),
            Some(HostKeyRefusal::Unknown {
                fingerprint: "SHA256:new".into()
            })
        );
        assert!(!path.exists());
    }

    #[cfg(feature = "sftp")]
    #[test]
    fn sftp_host_key_check_rejects_an_empty_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let rejection = Arc::new(std::sync::Mutex::new(None));
        let path = dir.path().join("ssh_known_hosts.toml");
        assert!(!accept_sftp_host_key(&path, "host:22", "", &rejection));
        assert!(rejection.lock().unwrap().is_some());
        assert!(!path.exists());
    }

    #[test]
    fn test_sign_s3_request_validity() {
        let method = "PUT";
        let request_url =
            url::Url::parse("https://my-bucket.s3.us-east-1.amazonaws.com/test_file.png").unwrap();
        let region = "us-east-1";
        let access_key_id = "AKIAIOSFODNN7EXAMPLE";
        let secret_access_key = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
        let payload_sha256 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let date_utc = chrono::DateTime::parse_from_rfc3339("2013-05-24T15:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);

        let result = sign_s3_request(
            method,
            &request_url,
            region,
            access_key_id,
            secret_access_key,
            payload_sha256,
            date_utc,
        );

        assert!(result.is_ok());
        let auth_header = result.unwrap();
        assert!(auth_header.contains("AWS4-HMAC-SHA256"));
        assert!(auth_header
            .contains("Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request"));
        assert!(auth_header.contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date"));
        assert!(auth_header.contains("Signature="));
    }

    #[test]
    fn s3_delete_signature_matches_an_independent_sigv4() {
        // reference value from a separate sigv4 implementation that reproduces
        // the aws "GET Object" example signature
        let request_url =
            url::Url::parse("https://my-bucket.s3.us-east-1.amazonaws.com/test_file.png").unwrap();
        let date_utc = chrono::DateTime::parse_from_rfc3339("2013-05-24T15:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let auth_header = sign_s3_request(
            "DELETE",
            &request_url,
            "us-east-1",
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            EMPTY_SHA256,
            date_utc,
        )
        .unwrap();
        assert!(auth_header.ends_with(
            "Signature=ea5a29147eae1a3b3444f40af42d3767a080650c17eadf16b08a945974574551"
        ));
    }

    #[test]
    fn s3_delete_refuses_a_bucket_the_upload_did_not_use() {
        let target = S3Target {
            bucket: "new-bucket".into(),
            region: "us-east-1".into(),
            ..Default::default()
        };
        let remote = records::RemoteRef::S3 {
            object_url: "https://old-bucket.s3.us-east-1.amazonaws.com/a.png".into(),
            key: "a.png".into(),
        };
        let error = delete_s3(&target, &remote).unwrap_err();
        assert!(
            error.to_string().contains("changed since this upload"),
            "{error}"
        );
    }

    #[cfg(feature = "sftp")]
    #[test]
    fn sftp_delete_refuses_a_server_the_upload_did_not_use() {
        let target = SftpTarget {
            host: "new.example".into(),
            port: 22,
            username: "me".into(),
            password: String::new(),
            remote_dir: String::new(),
            public_url_template: String::new(),
            private_key_path: String::new(),
            private_key_passphrase: String::new(),
        };
        let remote = records::RemoteRef::Sftp {
            host: "old.example".into(),
            port: 22,
            username: "me".into(),
            remote_path: "a.png".into(),
        };
        let error = delete_sftp(&target, &remote).unwrap_err();
        assert!(
            error.to_string().contains("changed since this upload"),
            "{error}"
        );
    }

    #[test]
    fn s3_rejects_cleartext_http_endpoint() {
        // an http:// custom endpoint is refused before any network call so the
        // sigv4 credentials never go out in the clear
        let target = S3Target {
            bucket: "b".into(),
            region: "us-east-1".into(),
            endpoint: "http://minio.local:9000".into(),
            access_key_id: "AK".into(),
            secret_access_key: "SK".into(),
            public_url_template: String::new(),
        };
        let err = upload_s3(&Bytes::from_static(b"x"), "f.png", &target).unwrap_err();
        assert!(err.to_string().contains("https"), "got: {err}");
    }

    #[test]
    fn s3_rejects_private_literal_endpoints_before_connecting() {
        for endpoint in ["https://127.0.0.1:4443", "https://[::1]:4443"] {
            let target = S3Target {
                bucket: "captures".into(),
                region: "us-east-1".into(),
                endpoint: endpoint.into(),
                access_key_id: "AK".into(),
                secret_access_key: "SK".into(),
                public_url_template: String::new(),
            };
            let error = upload_s3(&Bytes::from_static(b"x"), "f.png", &target).expect_err(endpoint);
            assert!(error.to_string().contains("Private IP"), "got: {error}");
        }
    }

    #[test]
    fn default_s3_endpoint_requires_dns_safe_bucket_and_region() {
        let mut target = S3Target {
            bucket: "user@127.0.0.1".into(),
            region: "us-east-1".into(),
            endpoint: String::new(),
            access_key_id: "AK".into(),
            secret_access_key: "SK".into(),
            public_url_template: String::new(),
        };
        assert!(validate_s3_target(&target).is_err());
        target.bucket = "valid-captures".into();
        target.region = "us-east-1/../../".into();
        assert!(validate_s3_target(&target).is_err());
    }

    #[test]
    fn outbound_url_validation_rejects_private_literals() {
        for url in [
            "https://0.0.0.1/resource",
            "https://127.0.0.2/resource",
            "https://10.0.0.5/resource",
            "https://192.0.0.1/resource",
            "https://198.18.0.1/resource",
            "https://240.0.0.1/resource",
            "https://[::1]/resource",
            "https://[fc00::1]/resource",
            "https://[fec0::1]/resource",
            "https://[2001:2::1]/resource",
            "https://[2001:db8::1]/resource",
            "https://[3fff::1]/resource",
        ] {
            assert!(validate_outbound_url(url).is_err(), "{url} should be blocked");
        }
    }

    #[test]
    fn transient_classifier_retries_network_failures() {
        assert!(is_transient_upload_error(&anyhow!("operation timed out")));
        assert!(is_transient_upload_error(&anyhow!(
            "connection reset by peer"
        )));
        assert!(is_transient_upload_error(&anyhow!(
            "Upload failed with status: 503 Service Unavailable"
        )));
        assert!(is_transient_upload_error(&anyhow!(
            "S3 upload failed with status 502 Bad Gateway: x"
        )));
        assert!(is_transient_upload_error(&anyhow!("tls handshake failed")));
    }

    #[test]
    fn transient_classifier_ignores_codes_outside_the_status() {
        let e = anyhow!("Upload failed with status: 401 Unauthorized")
            .context("uploading 20260504.png");
        assert!(!is_transient_upload_error(&e));
    }

    #[test]
    fn upload_data_uses_actual_length_even_if_the_file_changes() {
        for hint in [0, 3, 4, u64::MAX] {
            for size in 0..=7 {
                let input = &b"abcdefg"[..size];
                let data = UploadData::read_from(input, hint, 4).unwrap();
                if size <= 4 {
                    assert_eq!(data.into_checked().unwrap(), input);
                } else {
                    assert_eq!(
                        data.into_checked().unwrap_err().to_string(),
                        format!("Upload too large ({size} bytes)")
                    );
                }
            }
        }
    }

    #[test]
    fn s3_attempts_keep_the_hashed_bytes_alive_without_copying() {
        let payload = [0, 0xff, 13, 10, 0x80];
        let bytes = payload.to_vec();
        let storage = bytes.as_ptr();
        let data = UploadData::Bytes(bytes).into_checked().unwrap();
        let attempts = [s3_payload(&data), s3_payload(&data)];
        drop(data);
        for (hash, body) in attempts {
            let sent = body.as_bytes().unwrap();
            assert_eq!(sent.as_ptr(), storage);
            assert_eq!(sent, payload);
            assert_eq!(hash, hex::encode(Sha256::digest(payload)));
        }
    }

    #[test]
    fn png_limit_counts_the_complete_file_and_accepts_an_exact_fit() {
        let mut seed = 123u32;
        let frame = RgbaImage::from_fn(171, 93, |_, _| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            image::Rgba(seed.to_le_bytes())
        });
        let mut expected = Vec::new();
        crate::clipboard::write_png(&mut expected, &frame).unwrap();
        let size = expected.len();
        for limit in [
            0,
            1,
            8,
            33,
            size / 2,
            size - 17,
            size - 16,
            size - 12,
            size - 4,
            size - 1,
            size,
            size + 1,
        ] {
            match ImageUploader::encode_png(&frame, limit).unwrap() {
                UploadData::TooLarge(count) => {
                    assert!(limit < size);
                    assert_eq!(count, size as u64);
                }
                UploadData::Bytes(bytes) => {
                    assert!(limit >= size);
                    assert_eq!(bytes, expected);
                }
            }
        }
    }

    #[test]
    fn png_limit_preserves_errors_and_ignores_trailing_storage() {
        for (w, h) in [(0, 1), (1, 0), (1, 1), (17, 11)] {
            let frame = RgbaImage::from_raw(w, h, vec![17; (w * h * 4 + 8) as usize]).unwrap();
            let mut reference = Cursor::new(Vec::new());
            let old = frame.write_to(&mut reference, image::ImageFormat::Png);
            let new = ImageUploader::encode_png(&frame, MAX_UPLOAD_SIZE)
                .and_then(UploadData::into_checked);
            match old {
                Ok(()) => {
                    let decoded = image::load_from_memory(&new.unwrap()).unwrap().into_rgba8();
                    assert_eq!(decoded.dimensions(), (w, h));
                    assert_eq!(decoded.as_raw()[..], frame.as_raw()[..(w * h * 4) as usize]);
                }
                Err(e) => assert_eq!(new.unwrap_err().to_string(), e.to_string()),
            }
        }
    }

    #[test]
    fn multipart_attempts_share_the_payload_and_restart_at_zero() {
        let payload = [0, 0xff, 13, 10, 0x80];
        let bytes = payload.to_vec();
        let storage = bytes.as_ptr();
        let data = UploadData::Bytes(bytes).into_checked().unwrap();
        assert_eq!(data.as_ptr(), storage);
        let form = || {
            Form::new().part(
                "image",
                multipart_file(&data, "image/png", "shot.png").unwrap(),
            )
        };
        let attempts = [form(), form()];
        drop(data);
        for attempt in attempts {
            let mut body = Vec::new();
            attempt.into_reader().read_to_end(&mut body).unwrap();
            let start = body.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
            assert_eq!(&body[start..start + payload.len()], &payload);
        }
    }

    #[test]
    fn upload_data_growth_stops_at_the_limit() {
        let source = std::io::repeat(0).take(8192);
        let UploadData::Bytes(bytes) = UploadData::read_from(source, 8191, 8192).unwrap() else {
            panic!("expected an exact fit");
        };
        assert_eq!(bytes.len(), 8192);
        assert!(bytes.capacity() <= 8192);
    }

    #[test]
    fn upload_data_keeps_read_errors_after_the_limit() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("late read error"))
            }
        }
        let source = b"abcde".as_slice().chain(Broken);
        let Err(error) = UploadData::read_from(source, 5, 4) else {
            panic!("expected a read error");
        };
        assert_eq!(error.to_string(), "late read error");
    }

    #[test]
    fn mime_for_covers_every_capture_format() {
        for format in crate::config::ImageFormat::all() {
            assert!(mime_for(format.extension()).is_some(), "{format:?}");
        }
        assert_eq!(mime_for("MP4"), Some("video/mp4"));
        assert_eq!(mime_for("txt"), None);
    }

    #[test]
    fn transient_classifier_skips_real_failures() {
        assert!(!is_transient_upload_error(&anyhow!("401 unauthorized")));
        assert!(!is_transient_upload_error(&anyhow!(
            "imgur error: Image too big"
        )));
        assert!(!is_transient_upload_error(&anyhow!(
            "invalid JSON in response"
        )));
    }

    #[test]
    fn embedded_ipv4_in_nat64_and_6to4_is_checked() {
        for (address, private) in [
            ("64:ff9b::7f00:1", true),
            ("64:ff9b::a00:1", true),
            ("64:ff9b::808:808", false),
            ("2002:7f00:1::", true),
            ("2002:c0a8:101::", true),
            ("2002:808:808::", false),
            ("64:ff9b:1::1", true),
            ("2606:4700::1111", false),
        ] {
            assert_eq!(
                ImageUploader::is_private_ip(address.parse().unwrap()),
                private,
                "{address}"
            );
        }
    }

    #[test]
    fn test_extract_json_url() {
        let uploader = ImageUploader::new().unwrap();
        let json = r#"{"data": {"url": "https://example.com/image.png"}}"#;
        let result = uploader.extract_url_from_response(json, "data.url");
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "https://example.com/image.png");
    }

    #[test]
    fn test_extract_plain_url() {
        let uploader = ImageUploader::new().unwrap();
        let text = "https://example.com/image.png";
        let result = uploader.extract_url_from_response(text, "url");
        assert!(result.is_ok());
    }

    #[test]
    fn test_custom_uploader_requires_https() {
        let uploader = ImageUploader::new().unwrap();
        let config = CustomUploader {
            request_url: "http://insecure.example.com".to_string(),
            ..Default::default()
        };
        let data = Bytes::from_static(&[0u8; 100]);
        let result = uploader.upload_custom(&data, "image/png", "test.png", &config);
        assert!(result.is_err());
    }

    #[test]
    fn test_shared_uploader_singleton() {
        let first = shared_uploader().unwrap() as *const ImageUploader;
        let second = shared_uploader().unwrap() as *const ImageUploader;
        assert_eq!(first, second);
    }

    #[test]
    fn resolved_host_rejects_loopback() {
        let err = validate_resolved_host("127.0.0.1", 22).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("Private") || msg.contains("Host not allowed") || msg.contains("private"),
            "expected loopback rejection, got: {msg}"
        );
    }

    #[test]
    fn resolved_host_rejects_rfc1918_literal() {
        let err = validate_resolved_host("10.0.0.5", 22).unwrap_err();
        assert!(err.to_string().contains("Private"));
    }

    #[test]
    fn resolved_host_rejects_aws_metadata() {
        let err = validate_resolved_host("169.254.169.254", 22).unwrap_err();
        assert!(err.to_string().contains("metadata"));
    }

    #[test]
    fn resolved_host_rejects_localhost_label() {
        let err = validate_resolved_host("localhost", 22).unwrap_err();
        assert!(err.to_string().contains("not allowed"));
    }

    #[test]
    fn resolver_rejects_private_literal() {
        // the http/redirect ssrf guard: a name resolving to a private address
        // must be refused before connect
        assert!(resolve_public_addrs("127.0.0.1").is_err());
        assert!(resolve_public_addrs("10.0.0.5").is_err());
        assert!(resolve_public_addrs("localhost").is_err());
    }

    #[test]
    fn resolver_accepts_public_literal() {
        let addrs = resolve_public_addrs("93.184.216.34").expect("public ip should pass");
        assert!(addrs.iter().all(|a| !ImageUploader::is_private_ip(a.ip())));
    }
}
