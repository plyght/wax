use crate::error::{Result, WaxError};
use flate2::read::GzDecoder;
use indicatif::ProgressBar;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use tar::Archive;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tracing::{debug, instrument};

/// Tracks aggregate downloaded / expected bytes across concurrent downloads (e.g. multiple casks).
#[derive(Clone, Default)]
pub struct DownloadTotals {
    pub downloaded: Arc<AtomicU64>,
    pub expected: Arc<AtomicU64>,
}

/// Maximum total bytes extracted from a single bottle tarball (5 GB).
const MAX_EXTRACT_BYTES: u64 = 5 * 1024 * 1024 * 1024;
const PROBE_SIZE_CACHE_TTL: Duration = Duration::from_secs(3600);

fn probe_size_cache() -> &'static Mutex<HashMap<String, (u64, Instant)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (u64, Instant)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cached_probe_size(url: &str) -> Option<u64> {
    let guard = probe_size_cache().lock().ok()?;
    let (size, fetched_at) = guard.get(url)?;
    if fetched_at.elapsed() > PROBE_SIZE_CACHE_TTL {
        return None;
    }
    Some(*size)
}

#[cfg(any(target_os = "windows", test))]
fn store_probe_size(url: &str, size: u64) {
    if size == 0 {
        return;
    }
    if let Ok(mut guard) = probe_size_cache().lock() {
        guard.insert(url.to_string(), (size, Instant::now()));
    }
}

pub struct BottleDownloader {
    client: reqwest::Client,
}

/// Installs a disposable extraction tree, consuming it on a same-volume rename.
pub fn copy_extracted_bottle_to_cellar(
    extract_dir: &Path,
    name: &str,
    cellar_version: &str,
    formula_cellar: &Path,
) -> Result<()> {
    crate::error::validate_package_name(name)?;
    crate::error::validate_version(cellar_version)?;
    if formula_cellar.is_symlink() || extract_dir.is_symlink() {
        return Err(WaxError::InstallError(
            "Refusing symlink as bottle root".into(),
        ));
    }
    let mut source = extract_dir.to_path_buf();
    // Never promote an archive symlink to a keg root or follow it to a version.
    for part in name.split('/').chain([cellar_version]) {
        let next = source.join(part);
        match next.symlink_metadata() {
            Ok(meta) if meta.is_dir() => source = next,
            Ok(_) => {
                return Err(WaxError::InstallError(format!(
                    "Expected a bottle directory at {}",
                    next.display()
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if source != extract_dir.join(name) {
                    source = extract_dir.to_path_buf();
                }
                break;
            }
            Err(e) => return Err(e.into()),
        }
    }
    // Unix rename can atomically replace the empty directory made by install.
    // Cross-device, nonempty or privileged destinations need the copy fallback.
    #[cfg(unix)]
    if std::fs::rename(&source, formula_cellar).is_ok() {
        return Ok(());
    }
    crate::ui::copy_dir_all(&source, formula_cellar)
}

impl BottleDownloader {
    const TRANSIENT_RETRY_ATTEMPTS: usize = 3;

    pub fn new() -> Self {
        Self {
            client: crate::http_client::download().clone(),
        }
    }

    // Minimum file size to bother splitting across multiple connections.
    const MULTIPART_THRESHOLD: u64 = 4 * 1024 * 1024; // 4 MB

    /// Global connection pool shared across all concurrent downloads.
    pub const GLOBAL_CONNECTION_POOL: usize = 32;

    /// Maximum connections a single download may use.
    pub const MAX_CONNECTIONS_PER_DOWNLOAD: usize = 8;

    /// Maximum total file size to use multipart download (2 GB).
    /// Larger files fall back to single-connection streaming to avoid
    /// excessive per-chunk memory usage.
    const MULTIPART_MAX_SIZE: u64 = 2 * 1024 * 1024 * 1024;

    /// Windows package sources choose a connection count before downloading.
    #[cfg(any(target_os = "windows", test))]
    pub async fn probe_size(&self, url: &str) -> u64 {
        if let Some(size) = cached_probe_size(url) {
            return size;
        }

        let auth_token: Option<String> = if url.contains("ghcr.io") {
            self.get_ghcr_token(url).await.ok()
        } else {
            None
        };
        let size = self
            .probe_url(url, &auth_token)
            .await
            .map(|(_, size, _)| size)
            .unwrap_or(0);
        store_probe_size(url, size);
        size
    }

    /// Returns how many connections to use for a file of the given size,
    /// capped by `max_connections` (the caller's share of the global pool).
    pub fn num_connections(size: u64, max_connections: usize) -> usize {
        let ideal = match size {
            s if s < 10 * 1024 * 1024 => 4, // <10 MB → up to 4
            s if s < 50 * 1024 * 1024 => 6, // <50 MB → up to 6
            _ => 8,                         // ≥50 MB → up to 8
        };
        ideal.min(max_connections).max(1)
    }

    #[instrument(skip(self, progress, totals))]
    pub async fn download(
        &self,
        url: &str,
        dest_path: &Path,
        progress: Option<&ProgressBar>,
        max_connections: usize,
        totals: Option<&DownloadTotals>,
    ) -> Result<()> {
        debug!("Downloading from {}", url);

        // Fetch auth token once (GHCR only — needed for the first redirect).
        let auth_token: Option<String> = if url.contains("ghcr.io") {
            self.get_ghcr_token(url).await.ok()
        } else {
            None
        };

        let multipart_sizes = Self::MULTIPART_THRESHOLD..=Self::MULTIPART_MAX_SIZE;
        let known_size = cached_probe_size(url);
        if max_connections <= 1 || known_size.is_some_and(|size| !multipart_sizes.contains(&size)) {
            let response = self.request_download(url, &auth_token).await?;
            return Self::stream_download(response, dest_path, 0, progress, totals).await;
        }

        // For a single registry bottle the first GET already follows the signed
        // redirect. Keep its body unless the CDN can serve multiple ranges.
        let (cdn_url, total_size, accepts_ranges) =
            if known_size.is_none() && url.starts_with("https://ghcr.io/v2/") {
                let response = self.request_download(url, &auth_token).await?;
                let size = response.content_length().unwrap_or(0);
                if !multipart_sizes.contains(&size)
                    || !response
                        .headers()
                        .get("accept-ranges")
                        .is_some_and(|v| v == "bytes")
                {
                    return Self::stream_download(response, dest_path, 0, progress, totals).await;
                }
                (response.url().to_string(), size, true)
            } else {
                self.probe_url(url, &auth_token)
                    .await
                    .unwrap_or_else(|_| (url.to_string(), 0, false))
            };

        if let Some(t) = totals {
            if total_size > 0 {
                t.expected.fetch_add(total_size, Ordering::Relaxed);
            }
        }

        debug!(
            "Download probe: size={} bytes, accepts_ranges={}, max_connections={}",
            total_size, accepts_ranges, max_connections
        );
        let totals_for_multipart = totals.cloned();
        if accepts_ranges && multipart_sizes.contains(&total_size) {
            match self
                .download_multipart(
                    &cdn_url,
                    dest_path,
                    total_size,
                    progress,
                    max_connections,
                    totals_for_multipart,
                )
                .await
            {
                Ok(()) => return Ok(()),
                Err(e) => tracing::info!(
                    "Multipart failed ({}), falling back to single-connection",
                    e
                ),
            }
        }

        let response = self.request_download(url, &auth_token).await?;
        Self::stream_download(response, dest_path, total_size, progress, totals).await
    }

    /// Makes a HEAD probe following all redirects to discover the final CDN URL,
    /// total content length, and range support.  Falls back to a range-GET
    /// (bytes=0-0) if the HEAD request fails (e.g. 405 Method Not Allowed).
    async fn probe_url(
        &self,
        url: &str,
        auth_token: &Option<String>,
    ) -> Result<(String, u64, bool)> {
        // Try HEAD first — cheap and avoids downloading any body.
        let mut head_req = self.client.head(url);
        if let Some(ref tok) = auth_token {
            head_req = head_req.header("Authorization", format!("Bearer {}", tok));
        }

        let resp = match Self::send_with_retry(head_req, "HEAD probe").await {
            Ok(r) if r.status().is_success() || r.status().as_u16() == 206 => r,
            _ => {
                // HEAD rejected or failed — fall back to a tiny range GET.
                // If HEAD was 404, retry with Homebrew UA first (some cask
                // servers gate on it).
                let hb_ua = crate::http_client::homebrew_user_agent();
                let range_get = |ua: Option<&str>| {
                    let mut req = self.client.get(url).header("Range", "bytes=0-0");
                    if let Some(ua) = ua {
                        req = req.header("User-Agent", ua);
                    }
                    if let Some(ref tok) = auth_token {
                        req = req.header("Authorization", format!("Bearer {}", tok));
                    }
                    req
                };

                let r = Self::send_with_retry(range_get(None), "range probe").await?;
                // If the server ignored the Range header and returned the full
                // body (200 instead of 206), abort early to avoid downloading
                // the entire file during a probe.
                if r.status().as_u16() == 200 {
                    let final_url = r.url().to_string();
                    let size = r.content_length().unwrap_or(0);
                    drop(r);
                    return Ok((final_url, size, false));
                }
                // Range probe also 404? Retry with Homebrew UA.
                if r.status() == reqwest::StatusCode::NOT_FOUND {
                    if let Ok(r2) =
                        Self::send_with_retry(range_get(Some(&hb_ua)), "range probe-hb-ua").await
                    {
                        if r2.status().as_u16() == 200 {
                            let final_url = r2.url().to_string();
                            let size = r2.content_length().unwrap_or(0);
                            drop(r2);
                            return Ok((final_url, size, false));
                        }
                        r2
                    } else {
                        r
                    }
                } else {
                    r
                }
            }
        };

        let final_url = resp.url().to_string();
        let status = resp.status().as_u16();
        let accepts_ranges = status == 206
            || resp
                .headers()
                .get("accept-ranges")
                .and_then(|v| v.to_str().ok())
                .map(|v| v == "bytes")
                .unwrap_or(false);

        // HEAD has an empty body, so reqwest's content_length() can be zero.
        // A range response's Content-Length describes only the requested slice.
        let total_size = resp
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split('/').next_back())
            .and_then(|s| s.parse::<u64>().ok())
            .or_else(|| {
                if status == 206 {
                    return None;
                }
                resp.headers()
                    .get("content-length")?
                    .to_str()
                    .ok()?
                    .parse()
                    .ok()
            })
            .unwrap_or(0);

        Ok((final_url, total_size, accepts_ranges))
    }

    async fn download_multipart(
        &self,
        url: &str,
        dest_path: &Path,
        total_size: u64,
        progress: Option<&ProgressBar>,
        max_connections: usize,
        totals: Option<DownloadTotals>,
    ) -> Result<()> {
        let n = Self::num_connections(total_size, max_connections);
        let chunk_size = total_size.div_ceil(n as u64);

        if let Some(pb) = progress {
            if total_size > 0 {
                pb.set_length(total_size);
            }
            // Append "[Nx]" badge to whichever field the caller used for the name.
            // Formula bars use set_message ({msg}); cask bars use set_prefix ({prefix}).
            if n > 1 {
                let msg = pb.message().to_string();
                if !msg.is_empty() {
                    pb.set_message(format!("{} [{}x]", msg, n));
                }
                let prefix = pb.prefix().to_string();
                if !prefix.is_empty() {
                    pb.set_prefix(format!("{} [{}x]", prefix, n));
                }
            }
        }

        // Pre-allocate the file so every chunk task can seek to its own offset
        // and write without holding the entire file in memory (aria2-style).
        {
            let f = tokio::fs::File::create(dest_path).await?;
            f.set_len(total_size).await?;
        }

        let downloaded_so_far = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let client = self.client.clone();
        let url = url.to_string();
        let dest_path_buf = dest_path.to_path_buf();

        let mut tasks = Vec::with_capacity(n);
        for i in 0..n {
            let start = i as u64 * chunk_size;
            let end = (start + chunk_size - 1).min(total_size - 1);

            let client = client.clone();
            let url = url.clone();
            let counter = Arc::clone(&downloaded_so_far);
            let dest = dest_path_buf.clone();
            let totals_chunk = totals.clone();

            tasks.push(tokio::spawn(async move {
                let response = client
                    .get(&url)
                    .header("Range", format!("bytes={}-{}", start, end))
                    .send()
                    .await
                    .map_err(WaxError::from)?;

                if response.status().as_u16() != 206
                    || !response
                        .headers()
                        .get("content-range")
                        .is_some_and(|range| range == &format!("bytes {start}-{end}/{total_size}"))
                {
                    return Err(WaxError::InstallError(format!(
                        "Chunk {} got an invalid range response (HTTP {})",
                        i,
                        response.status()
                    )));
                }

                // Stream chunk bytes directly to the file offset (no full-chunk buffer).
                let mut file = tokio::fs::OpenOptions::new()
                    .write(true)
                    .open(&dest)
                    .await?;
                file.seek(std::io::SeekFrom::Start(start))
                    .await
                    .map_err(WaxError::from)?;

                let mut remaining = end - start + 1;
                let mut response = response;
                while let Some(piece) = response.chunk().await.map_err(WaxError::from)? {
                    if crate::signal::is_shutdown_requested() {
                        return Err(WaxError::Interrupted);
                    }
                    let n = piece.len() as u64;
                    remaining = remaining.checked_sub(n).ok_or_else(|| {
                        WaxError::InstallError(format!("Chunk {i} exceeded its range"))
                    })?;
                    counter.fetch_add(n, Ordering::Relaxed);
                    if let Some(ref t) = totals_chunk {
                        t.downloaded.fetch_add(n, Ordering::Relaxed);
                    }
                    file.write_all(&piece).await.map_err(WaxError::from)?;
                }
                file.flush().await.map_err(WaxError::from)?;
                if remaining != 0 {
                    return Err(WaxError::InstallError(format!("Chunk {i} ended early")));
                }

                Ok::<(), WaxError>(())
            }));
        }

        // Update progress bar at ~150ms intervals — smoother display, less jitter.
        let counter_poll = Arc::clone(&downloaded_so_far);
        let pb_poll = progress.cloned();
        let poll_handle = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(150)).await;
                if let Some(ref pb) = pb_poll {
                    pb.set_position(counter_poll.load(Ordering::Relaxed));
                }
            }
        });

        let mut err: Option<String> = None;
        // Drain all writers before a single-stream retry truncates the same file.
        for task in tasks {
            match task.await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    err.get_or_insert_with(|| e.to_string());
                }
                Err(e) => {
                    err.get_or_insert_with(|| e.to_string());
                }
            }
        }
        poll_handle.abort();

        if err.is_some() {
            if let Some(ref t) = totals {
                let partial = downloaded_so_far.load(Ordering::Relaxed);
                if partial > 0 {
                    t.downloaded.fetch_sub(partial, Ordering::Relaxed);
                }
            }
        }

        if let Some(e) = err {
            return Err(WaxError::InstallError(format!(
                "Multipart download failed: {}",
                e
            )));
        }

        if let Some(pb) = progress {
            pb.set_position(total_size);
        }
        tracing::info!(
            "Multipart complete: {} connections, {} bytes",
            n,
            total_size
        );
        Ok(())
    }

    async fn request_download(
        &self,
        url: &str,
        auth_token: &Option<String>,
    ) -> Result<reqwest::Response> {
        let mut request = self.client.get(url);
        if let Some(ref tok) = auth_token {
            request = request.header("Authorization", format!("Bearer {}", tok));
        }

        let mut response = Self::send_with_retry(request, "download").await?;
        // ponytail: retry with Homebrew UA on 404. Some cask servers
        // (e.g. app.warp.dev/download/brew) require a Homebrew-style UA.
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            let hb_ua = crate::http_client::homebrew_user_agent();
            let mut retry = self.client.get(url).header("User-Agent", &hb_ua);
            if let Some(ref tok) = auth_token {
                retry = retry.header("Authorization", format!("Bearer {}", tok));
            }
            if let Ok(r) = Self::send_with_retry(retry, "download-hb-ua").await {
                if r.status().is_success() {
                    response = r;
                } else {
                    let status = response.status();
                    let body = response.text().await.unwrap_or_default();
                    return Err(WaxError::InstallError(format!(
                        "Download failed with HTTP {}: {}",
                        status,
                        body.chars().take(200).collect::<String>()
                    )));
                }
            } else {
                let status = response.status();
                let body = response.text().await.unwrap_or_default();
                return Err(WaxError::InstallError(format!(
                    "Download failed with HTTP {}: {}",
                    status,
                    body.chars().take(200).collect::<String>()
                )));
            }
        } else if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(WaxError::InstallError(format!(
                "Download failed with HTTP {}: {}",
                status,
                body.chars().take(200).collect::<String>()
            )));
        }

        Ok(response)
    }

    async fn stream_download(
        response: reqwest::Response,
        dest_path: &Path,
        content_length: u64,
        progress: Option<&ProgressBar>,
        totals: Option<&DownloadTotals>,
    ) -> Result<()> {
        let total_size = response.content_length().unwrap_or(content_length);
        if let Some(pb) = progress {
            if total_size > 0 {
                pb.set_length(total_size);
            }
        }
        if let Some(t) = totals {
            if content_length == 0 && total_size > 0 {
                t.expected.fetch_add(total_size, Ordering::Relaxed);
            }
        }

        let mut file = tokio::fs::File::create(dest_path).await?;
        let mut downloaded = 0u64;
        let mut response = response;
        while let Some(chunk) = response.chunk().await? {
            if crate::signal::is_shutdown_requested() {
                drop(file);
                let _ = tokio::fs::remove_file(dest_path).await;
                return Err(crate::error::WaxError::Interrupted);
            }
            file.write_all(&chunk).await?;
            let n = chunk.len() as u64;
            downloaded += n;
            if let Some(pb) = progress {
                pb.set_position(downloaded);
            }
            if let Some(t) = totals {
                t.downloaded.fetch_add(n, Ordering::Relaxed);
            }
        }

        file.flush().await?;
        debug!("Single-connection download: {} bytes", downloaded);
        Ok(())
    }

    async fn send_with_retry(
        request: reqwest::RequestBuilder,
        op_name: &str,
    ) -> std::result::Result<reqwest::Response, reqwest::Error> {
        for attempt in 1..=Self::TRANSIENT_RETRY_ATTEMPTS {
            let Some(cloned) = request.try_clone() else {
                return request.send().await;
            };

            match cloned.send().await {
                Ok(resp) => {
                    if !Self::is_retryable_status(resp.status())
                        || attempt == Self::TRANSIENT_RETRY_ATTEMPTS
                    {
                        return Ok(resp);
                    }
                    let backoff_ms = 300 * attempt as u64;
                    tracing::debug!(
                        "{} got HTTP {}, retrying attempt {}/{} in {}ms",
                        op_name,
                        resp.status(),
                        attempt + 1,
                        Self::TRANSIENT_RETRY_ATTEMPTS,
                        backoff_ms
                    );
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                }
                Err(e) => {
                    if attempt == Self::TRANSIENT_RETRY_ATTEMPTS {
                        return Err(e);
                    }
                    let backoff_ms = 300 * attempt as u64;
                    tracing::debug!(
                        "{} network error ({}), retrying attempt {}/{} in {}ms",
                        op_name,
                        e,
                        attempt + 1,
                        Self::TRANSIENT_RETRY_ATTEMPTS,
                        backoff_ms
                    );
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                }
            }
        }

        request.send().await
    }

    fn is_retryable_status(status: reqwest::StatusCode) -> bool {
        status == reqwest::StatusCode::REQUEST_TIMEOUT
            || status == reqwest::StatusCode::TOO_MANY_REQUESTS
            || status.is_server_error()
    }

    async fn get_ghcr_token(&self, url: &str) -> Result<String> {
        let repo_path = self.extract_repo_path(url)?;
        let token_url = format!("https://ghcr.io/token?scope=repository:{}:pull", repo_path);

        #[derive(serde::Deserialize)]
        struct TokenResponse {
            token: String,
        }

        let response = self.client.get(&token_url).send().await?;
        let token_resp: TokenResponse = response.json().await?;
        Ok(token_resp.token)
    }

    fn extract_repo_path(&self, url: &str) -> Result<String> {
        if let Some(start) = url.find("/v2/") {
            if let Some(end) = url.find("/blobs/") {
                let repo = &url[start + 4..end];
                return Ok(repo.to_string());
            }
        }
        Err(WaxError::InstallError(format!(
            "Invalid GHCR URL format: {}",
            url
        )))
    }

    #[cfg(unix)]
    fn normalize_path(path: &Path) -> PathBuf {
        let mut normalized = PathBuf::new();
        for component in path.components() {
            match component {
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    normalized.pop();
                }
                std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                    normalized = PathBuf::from(component.as_os_str());
                }
                std::path::Component::Normal(c) => {
                    normalized.push(c);
                }
            }
        }
        normalized
    }

    fn extract_symlink<R: std::io::Read>(
        #[cfg_attr(not(unix), allow(unused_variables))] entry: &mut tar::Entry<'_, R>,
        path: &Path,
        #[cfg_attr(not(unix), allow(unused_variables))] full_path: &Path,
        #[cfg_attr(not(unix), allow(unused_variables))] canonical_dest: &Path,
        #[cfg_attr(not(unix), allow(unused_variables))] homebrew_prefix: &Path,
        #[cfg_attr(not(unix), allow(unused_variables))] user_prefix: Option<&Path>,
    ) -> Result<()> {
        #[cfg(unix)]
        {
            let link_name = entry.link_name()?.ok_or_else(|| {
                WaxError::InstallError(format!(
                    "Symlink entry has no link name: {}",
                    path.display()
                ))
            })?;
            let target = Path::new(&*link_name);
            if target.is_absolute() {
                return Err(WaxError::InstallError(format!(
                    "Symlink target is absolute (path traversal): {}",
                    link_name.display()
                )));
            }

            let relative_to_dest = match full_path.strip_prefix(canonical_dest) {
                Ok(p) => p,
                Err(_) => path,
            };

            let mut is_safe = false;

            // Check 1: target resolves inside the temporary staging directory.
            if let Some(parent) = full_path.parent() {
                let resolved = Self::normalize_path(&parent.join(&*link_name));
                if resolved.starts_with(canonical_dest) {
                    is_safe = true;
                }
            }

            // Check 2 & 3: target resolves inside the intended Homebrew-style prefix.
            // Bottles contain <name>/<version>/... and are installed to
            // <prefix>/Cellar/<name>/<version>/... . Relative symlinks may
            // legitimately point back to <prefix>/opt or <prefix>/Cellar.
            if !is_safe {
                if let Some(rel_parent) = relative_to_dest
                    .parent()
                    .filter(|p| p.components().count() >= 2)
                {
                    for prefix in [Some(homebrew_prefix), user_prefix].into_iter().flatten() {
                        let simulated_parent = prefix.join("Cellar").join(rel_parent);
                        let resolved = Self::normalize_path(&simulated_parent.join(&*link_name));
                        if resolved.starts_with(prefix) {
                            is_safe = true;
                            break;
                        }
                    }
                }
            }

            if !is_safe {
                return Err(WaxError::InstallError(format!(
                    "Symlink escapes destination: {} -> {}",
                    path.display(),
                    link_name.display()
                )));
            }

            if let Some(parent) = full_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if full_path.symlink_metadata().is_ok() {
                std::fs::remove_file(full_path)?;
            }
            std::os::unix::fs::symlink(&*link_name, full_path)?;
            Ok(())
        }
        #[cfg(not(unix))]
        {
            Err(WaxError::InstallError(format!(
                "Symlinks not supported on this platform: {}",
                path.display()
            )))
        }
    }

    fn extract_hard_link<R: std::io::Read>(
        entry: &mut tar::Entry<'_, R>,
        path: &Path,
        full_path: &Path,
        canonical_dest: &Path,
    ) -> Result<()> {
        let link_name = entry.link_name()?.ok_or_else(|| {
            WaxError::InstallError(format!(
                "Hard link entry has no link name: {}",
                path.display()
            ))
        })?;
        let target = Path::new(&*link_name);
        if target.is_absolute()
            || target
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(WaxError::InstallError(format!(
                "Hard link target escapes destination: {}",
                link_name.display()
            )));
        }
        let link_target = canonical_dest.join(&*link_name);
        if !link_target.starts_with(canonical_dest) {
            return Err(WaxError::InstallError(format!(
                "Hard link target escapes destination: {}",
                link_name.display()
            )));
        }
        if let Some(parent) = full_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::hard_link(&link_target, full_path)?;
        Ok(())
    }

    fn ensure_on_disk_inside(full_path: &Path, canonical_dest: &Path) -> Result<()> {
        let mut ancestor = full_path.parent();
        while let Some(dir) = ancestor {
            if std::fs::symlink_metadata(dir).is_ok() {
                if !dunce::canonicalize(dir)?.starts_with(canonical_dest) {
                    return Err(WaxError::InstallError(format!(
                        "Tar entry escapes destination via symlink: {}",
                        full_path.display()
                    )));
                }
                break;
            }
            ancestor = dir.parent();
        }
        if let Ok(meta) = std::fs::symlink_metadata(full_path) {
            if meta.file_type().is_symlink() {
                std::fs::remove_file(full_path)?;
            }
        }
        Ok(())
    }

    pub fn extract(tarball_path: &Path, dest_dir: &Path) -> Result<()> {
        debug!("Extracting {:?} to {:?}", tarball_path, dest_dir);

        std::fs::create_dir_all(dest_dir)?;

        let file = std::fs::File::open(tarball_path)?;
        let decoder = GzDecoder::new(file);
        let mut archive = Archive::new(decoder);

        let canonical_dest = dunce::canonicalize(dest_dir)?;
        let homebrew_prefix = homebrew_prefix();
        let user_prefix = crate::ui::dirs::home_dir()
            .ok()
            .map(|h| h.join(".local").join("wax"));
        let mut extracted_bytes: u64 = 0;

        for entry in archive.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.into_owned();

            if path.is_absolute()
                || path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
            {
                return Err(WaxError::InstallError(format!(
                    "Tar entry contains unsafe path: {}",
                    path.display()
                )));
            }

            let full_path = canonical_dest.join(&path);
            if !full_path.starts_with(&canonical_dest) {
                return Err(WaxError::InstallError(format!(
                    "Tar entry escapes destination: {}",
                    path.display()
                )));
            }

            Self::ensure_on_disk_inside(&full_path, &canonical_dest)?;

            let entry_size = entry.header().size()?;
            extracted_bytes = extracted_bytes.saturating_add(entry_size);
            if extracted_bytes > MAX_EXTRACT_BYTES {
                return Err(WaxError::InstallError(format!(
                    "Bottle extraction exceeds size limit ({} bytes)",
                    MAX_EXTRACT_BYTES
                )));
            }

            match entry.header().entry_type() {
                t if t.is_symlink() => {
                    Self::extract_symlink(
                        &mut entry,
                        &path,
                        &full_path,
                        &canonical_dest,
                        homebrew_prefix.as_path(),
                        user_prefix.as_deref(),
                    )?;
                }
                t if t.is_hard_link() => {
                    Self::extract_hard_link(&mut entry, &path, &full_path, &canonical_dest)?;
                }
                _ if entry.header().entry_type().is_dir() => {
                    std::fs::create_dir_all(&full_path)?;
                }
                _ => {
                    if let Some(parent) = full_path.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    entry.unpack(&full_path)?;
                }
            }
        }

        debug!("Extraction complete");
        Ok(())
    }

    pub fn relocate_bottle(dir: &Path, prefix: &str) -> Result<()> {
        let placeholders = [
            "@@HOMEBREW_PREFIX@@",
            "@@HOMEBREW_CELLAR@@",
            "@@HOMEBREW_LIBRARY@@",
            "@@HOMEBREW_REPOSITORY@@",
        ];
        let repository = prefix;
        let cellar = format!("{}/Cellar", prefix);
        let library = format!("{}/Library", prefix);

        Self::relocate_dir(dir, &placeholders, prefix, &cellar, &library, repository)
    }

    fn relocate_dir(
        dir: &Path,
        placeholders: &[&str],
        prefix: &str,
        cellar: &str,
        library: &str,
        repository: &str,
    ) -> Result<()> {
        let entries: Vec<_> = std::fs::read_dir(dir)?.filter_map(|e| e.ok()).collect();

        for entry in entries {
            let path = entry.path();
            let file_type = entry.file_type()?;

            if file_type.is_dir() {
                Self::relocate_dir(&path, placeholders, prefix, cellar, library, repository)?;
            } else if file_type.is_file() {
                Self::relocate_file(&path, placeholders, prefix, cellar, library, repository)?;
            }
        }
        Ok(())
    }

    fn relocate_file(
        path: &Path,
        placeholders: &[&str],
        prefix: &str,
        cellar: &str,
        library: &str,
        repository: &str,
    ) -> Result<()> {
        let content = match std::fs::read(path) {
            Ok(c) => c,
            Err(_) => return Ok(()),
        };

        // Mach-O load commands (including universal slices) and ELF rpaths
        // store their paths verbatim. Inspect bytes before launching tools.
        let has_marker = has_homebrew_marker(&content);
        if content.starts_with(b"\x7fELF") {
            return Self::relocate_elf(path, prefix, cellar, library, repository, has_marker);
        }
        if !has_marker {
            return Ok(());
        }

        // Detect Mach-O binaries (macOS): 32-bit, 64-bit, and fat/universal
        if is_mach_o(&content) {
            return Self::relocate_macho(path, prefix, cellar, library, repository);
        }

        let mut content = content;
        let mut modified = false;
        for placeholder in placeholders {
            let replacement = match *placeholder {
                "@@HOMEBREW_CELLAR@@" => cellar.as_bytes(),
                "@@HOMEBREW_LIBRARY@@" => library.as_bytes(),
                "@@HOMEBREW_REPOSITORY@@" => repository.as_bytes(),
                _ => prefix.as_bytes(),
            };

            let placeholder_bytes = placeholder.as_bytes();
            let mut i = 0;
            while i + placeholder_bytes.len() <= content.len() {
                if &content[i..i + placeholder_bytes.len()] == placeholder_bytes {
                    content.splice(i..i + placeholder_bytes.len(), replacement.iter().copied());
                    modified = true;
                    i += replacement.len();
                } else {
                    i += 1;
                }
            }
        }

        if modified {
            #[cfg(unix)]
            let original_permissions = std::fs::metadata(path)?.permissions();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut perms = original_permissions.clone();
                perms.set_mode(perms.mode() | 0o200);
                std::fs::set_permissions(path, perms)?;
            }
            let written = std::fs::write(path, &content);
            #[cfg(unix)]
            {
                std::fs::set_permissions(path, original_permissions)?;
            }
            written?;
            debug!("Relocated: {:?}", path);
        }
        Ok(())
    }

    fn relocate_elf(
        path: &Path,
        prefix: &str,
        cellar: &str,
        library: &str,
        repository: &str,
        has_marker: bool,
    ) -> Result<()> {
        use std::process::Command;

        // A prefix loader still overrides the interpreter even without markers.
        let interpreter = format!("{}/lib/ld.so", prefix);
        let set_interpreter = Path::new(&interpreter).exists();
        if !has_marker && !set_interpreter {
            return Ok(());
        }

        let Some(patchelf) = which_patchelf() else {
            debug!("patchelf not found, skipping ELF relocation for {:?}", path);
            return Ok(());
        };

        #[cfg(unix)]
        let original_permissions = std::fs::metadata(path)?.permissions();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = original_permissions.clone();
            perms.set_mode(perms.mode() | 0o200);
            std::fs::set_permissions(path, perms)?;
        }

        let path_str = match path.to_str() {
            Some(path) => path,
            None => {
                debug!("Skipping ELF relocation: non-UTF-8 path {:?}", path);
                #[cfg(unix)]
                {
                    std::fs::set_permissions(path, original_permissions)?;
                }
                return Ok(());
            }
        };

        if set_interpreter {
            let output = Command::new(&patchelf)
                .args(["--set-interpreter", &interpreter, path_str])
                .output();
            if let Ok(out) = output {
                if !out.status.success() {
                    debug!(
                        "patchelf set-interpreter failed: {:?}",
                        String::from_utf8_lossy(&out.stderr)
                    );
                }
            }
        }

        if has_marker {
            if let Some(output) = Command::new(&patchelf)
                .args(["--print-rpath", path_str])
                .output()
                .ok()
                .filter(|out| out.status.success())
            {
                let rpath = String::from_utf8_lossy(&output.stdout);
                let new_rpath = rpath
                    .replace("@@HOMEBREW_PREFIX@@", prefix)
                    .replace("@@HOMEBREW_CELLAR@@", cellar)
                    .replace("@@HOMEBREW_LIBRARY@@", library)
                    .replace("@@HOMEBREW_REPOSITORY@@", repository);
                if new_rpath != rpath.as_ref() {
                    let _ = Command::new(&patchelf)
                        .args(["--set-rpath", new_rpath.trim(), path_str])
                        .output();
                    debug!("Relocated ELF rpath: {:?}", path);
                }
            }
        }

        #[cfg(unix)]
        {
            std::fs::set_permissions(path, original_permissions)?;
        }

        Ok(())
    }

    pub fn validate_runtime(dir: &Path) -> Result<()> {
        if std::env::consts::OS != "linux" {
            return Ok(());
        }
        validate_runtime_dir(dir)
    }

    fn relocate_macho(
        path: &Path,
        prefix: &str,
        cellar: &str,
        library: &str,
        repository: &str,
    ) -> Result<()> {
        use std::process::Command;

        #[cfg(unix)]
        let _perm_guard = PermissionGuard::new(path);

        let path_str = match path.to_str() {
            Some(s) => s,
            None => {
                debug!("Skipping Mach-O relocation: non-UTF-8 path {:?}", path);
                return Ok(());
            }
        };

        let mut modified = false;

        modified |=
            relocate_macho_install_name(path_str, path, prefix, cellar, library, repository);
        modified |= relocate_macho_dylib_paths(path_str, path, prefix, cellar, library, repository);
        modified |= relocate_macho_rpaths(path_str, path, prefix, cellar, library, repository);
        // Re-sign with an ad-hoc signature after any modification.
        // install_name_tool invalidates the code signature on Apple Silicon,
        // and macOS kills modified unsigned binaries with SIGKILL.
        if modified {
            let _ = Command::new("codesign")
                .args(["--force", "--sign", "-", path_str])
                .output();
            debug!("Re-signed Mach-O: {:?}", path);
        }

        Ok(())
    }
}

fn has_homebrew_marker(content: &[u8]) -> bool {
    const MARKER: &[u8] = b"@@HOMEBREW_";
    content.contains(&b'@') && content.windows(MARKER.len()).any(|window| window == MARKER)
}

fn relocate_homebrew_placeholders(
    value: &str,
    prefix: &str,
    cellar: &str,
    library: &str,
    repository: &str,
) -> String {
    value
        .replace("@@HOMEBREW_CELLAR@@", cellar)
        .replace("@@HOMEBREW_PREFIX@@", prefix)
        .replace("@@HOMEBREW_LIBRARY@@", library)
        .replace("@@HOMEBREW_REPOSITORY@@", repository)
}

fn macho_install_name(output: &str) -> Option<&str> {
    output
        .lines()
        .nth(1)
        .map(str::trim)
        .filter(|line| !line.is_empty())
}

fn macho_loaded_libraries(output: &str) -> Vec<&str> {
    output
        .lines()
        .skip(1)
        .filter_map(|line| line.trim().split_once(" (").map(|(path, _)| path))
        .filter(|path| !path.is_empty())
        .collect()
}

fn macho_rpaths(output: &str) -> Vec<&str> {
    let mut rpaths = Vec::new();
    let mut in_rpath = false;
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed == "cmd LC_RPATH" {
            in_rpath = true;
            continue;
        }
        if trimmed.starts_with("cmd ") {
            in_rpath = false;
        }
        if in_rpath && trimmed.starts_with("path ") {
            let path = if let Some(end) = trimmed.find(" (offset") {
                &trimmed["path ".len()..end]
            } else {
                &trimmed["path ".len()..]
            };
            let path = path.trim();
            if !path.is_empty() {
                rpaths.push(path);
            }
            in_rpath = false;
        }
    }
    rpaths
}

/// Returns true if the first 4 bytes match any Mach-O magic number.
pub fn is_mach_o(data: &[u8]) -> bool {
    data.len() >= 4
        && matches!(
            &data[0..4],
            b"\xCE\xFA\xED\xFE" | b"\xCF\xFA\xED\xFE" | b"\xBE\xBA\xFE\xCA" | b"\xCA\xFE\xBA\xBE"
        )
}

fn which_patchelf() -> Option<String> {
    for path in [
        "/home/linuxbrew/.linuxbrew/bin/patchelf",
        "/usr/bin/patchelf",
        "/usr/local/bin/patchelf",
        "patchelf",
    ] {
        if let Ok(output) = std::process::Command::new(path).arg("--version").output() {
            if output.status.success() {
                return Some(path.to_string());
            }
        }
    }
    None
}

fn validate_runtime_dir(dir: &Path) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;

        if file_type.is_dir() {
            validate_runtime_dir(&path)?;
            continue;
        }

        if !file_type.is_file() {
            continue;
        }

        let content = match std::fs::read(&path) {
            Ok(content) => content,
            Err(_) => continue,
        };

        if content.len() < 4 || &content[0..4] != b"\x7fELF" {
            continue;
        }

        if binary_has_homebrew_placeholders(&path) {
            return Err(WaxError::InstallError(format!(
                "Installed Linux binary still contains unresolved Homebrew placeholders: {}",
                path.display()
            )));
        }

        if let Some(interpreter) = elf_interpreter(&path) {
            if interpreter.contains("@@HOMEBREW_") {
                return Err(WaxError::InstallError(format!(
                    "Installed binary has unresolved runtime loader placeholder: {} -> {}",
                    path.display(),
                    interpreter
                )));
            }
            if interpreter.starts_with('/') && !Path::new(&interpreter).exists() {
                return Err(WaxError::InstallError(format!(
                    "Installed binary has missing runtime loader: {} -> {}",
                    path.display(),
                    interpreter
                )));
            }
        }

        if let Some(missing_lib) = elf_missing_dependency(&path) {
            return Err(WaxError::InstallError(format!(
                "Installed binary has unresolved shared library dependency: {} -> {}",
                path.display(),
                missing_lib
            )));
        }
    }

    Ok(())
}

fn binary_has_homebrew_placeholders(path: &Path) -> bool {
    let Ok(output) = Command::new("readelf")
        .args(["-d", path.to_str().unwrap_or_default()])
        .output()
    else {
        return false;
    };

    if !output.status.success() {
        return false;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    text.contains("@@HOMEBREW_PREFIX@@") || text.contains("@@HOMEBREW_CELLAR@@")
}

fn elf_missing_dependency(path: &Path) -> Option<String> {
    let output = Command::new("ldd")
        .arg(path.to_str().unwrap_or_default())
        .output()
        .ok()?;

    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    for line in combined.lines() {
        if let Some((name, _)) = line.split_once("=> not found") {
            return Some(name.trim().to_string());
        }
    }

    None
}

fn elf_interpreter(path: &Path) -> Option<String> {
    if let Some(patchelf) = which_patchelf() {
        if let Ok(output) = Command::new(&patchelf)
            .args(["--print-interpreter", path.to_str()?])
            .output()
        {
            if output.status.success() {
                let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if !value.is_empty() {
                    return Some(value);
                }
            }
        }
    }

    if let Ok(output) = Command::new("readelf")
        .args(["-l", path.to_str()?])
        .output()
    {
        if output.status.success() {
            for line in String::from_utf8_lossy(&output.stdout).lines() {
                if let (Some(start), Some(end)) = (line.find('['), line.find(']')) {
                    let value = line[start + 1..end].trim();
                    if value.starts_with('/') {
                        return Some(value.to_string());
                    }
                }
            }
        }
    }

    None
}

impl Default for BottleDownloader {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)]
pub enum SafeCommand {
    Brew,
    SwVers,
}

impl SafeCommand {
    fn as_str(&self) -> &'static str {
        match self {
            SafeCommand::Brew => "brew",
            SafeCommand::SwVers => "sw_vers",
        }
    }
}

pub fn run_command_with_timeout(
    cmd: SafeCommand,
    args: &[&str],
    timeout_secs: u64,
) -> Option<String> {
    let (tx, rx) = mpsc::channel();
    let cmd_str = cmd.as_str().to_string();
    let args_vec: Vec<String> = args.iter().map(|s| s.to_string()).collect();

    thread::spawn(move || {
        let output = Command::new(&cmd_str).args(&args_vec).output();
        let _ = tx.send(output);
    });

    match rx.recv_timeout(Duration::from_secs(timeout_secs)) {
        Ok(Ok(output)) if output.status.success() => String::from_utf8(output.stdout)
            .ok()
            .map(|s| s.trim().to_string()),
        _ => None,
    }
}

pub fn detect_platform() -> String {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;

    match (os, arch) {
        ("macos", arch) => {
            let prefix = if arch == "aarch64" { "arm64_" } else { "" };
            let codename = macos_codename();
            format!("{}{}", prefix, codename)
        }
        ("linux", "x86_64") => "x86_64_linux".to_string(),
        ("linux", "aarch64" | "arm") => "arm64_linux".to_string(),
        _ => "unknown".to_string(),
    }
}

fn macos_codename() -> &'static str {
    let version = macos_version();
    match version.as_str() {
        "27" => "golden_gate",
        "16" | "26" => "tahoe",
        "15" => "sequoia",
        "14" => "sonoma",
        "13" => "ventura",
        "12" => "monterey",
        v => {
            if let Ok(major) = v.parse::<u32>() {
                if major > 27 {
                    "golden_gate"
                } else if major > 26 {
                    "tahoe"
                } else {
                    "sequoia"
                }
            } else {
                "sequoia"
            }
        }
    }
}

pub(crate) fn macos_version() -> String {
    #[cfg(target_os = "macos")]
    {
        if let Some(version) =
            run_command_with_timeout(SafeCommand::SwVers, &["-productVersion"], 1)
        {
            if let Some(major) = version.split('.').next() {
                return major.to_string();
            }
        }
        "14".to_string()
    }
    #[cfg(not(target_os = "macos"))]
    {
        "14".to_string()
    }
}

pub fn homebrew_prefix() -> PathBuf {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;

    let standard_prefix = match os {
        "macos" => match arch {
            "aarch64" => PathBuf::from("/opt/homebrew"),
            _ => PathBuf::from("/usr/local"),
        },
        "linux" => {
            let linuxbrew = PathBuf::from("/home/linuxbrew/.linuxbrew");
            if linuxbrew.join("Cellar").exists() {
                linuxbrew
            } else if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
                let user_lb = home.join(".linuxbrew");
                if user_lb.join("Cellar").exists() {
                    user_lb
                } else {
                    PathBuf::from("/usr/local")
                }
            } else {
                PathBuf::from("/usr/local")
            }
        }
        _ => PathBuf::from("/usr/local"),
    };

    if let Some(prefix_str) = run_command_with_timeout(SafeCommand::Brew, &["--prefix"], 2) {
        let brew_prefix = PathBuf::from(&prefix_str);
        if brew_prefix.join("Cellar").exists() {
            if brew_prefix != standard_prefix {
                debug!(
                    "Using custom Homebrew prefix from brew --prefix: {:?}",
                    brew_prefix
                );
            }
            return brew_prefix;
        }
    }

    standard_prefix
}

#[cfg(unix)]
struct PermissionGuard {
    path: std::path::PathBuf,
    original_mode: u32,
    changed: bool,
}
#[cfg(unix)]
impl PermissionGuard {
    fn new(path: &Path) -> Option<Self> {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = std::fs::metadata(path) {
            let perms = metadata.permissions();
            let mode = perms.mode();
            if mode & 0o200 == 0 {
                let mut new_perms = perms;
                new_perms.set_mode(mode | 0o200);
                if std::fs::set_permissions(path, new_perms).is_ok() {
                    return Some(Self {
                        path: path.to_path_buf(),
                        original_mode: mode,
                        changed: true,
                    });
                }
                return None;
            }
            Some(Self {
                path: path.to_path_buf(),
                original_mode: mode,
                changed: false,
            })
        } else {
            None
        }
    }
}
#[cfg(unix)]
impl Drop for PermissionGuard {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        if !self.changed {
            return;
        }
        if let Ok(metadata) = std::fs::metadata(&self.path) {
            let mut perms = metadata.permissions();
            perms.set_mode(self.original_mode);
            let _ = std::fs::set_permissions(&self.path, perms);
        }
    }
}

fn relocate_macho_install_name(
    path_str: &str,
    path: &Path,
    prefix: &str,
    cellar: &str,
    library: &str,
    repository: &str,
) -> bool {
    use std::process::Command;
    let mut modified = false;
    if let Ok(output) = Command::new("otool").args(["-D", path_str]).output() {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            if let Some(install_name) = macho_install_name(&text) {
                let new_name = relocate_homebrew_placeholders(
                    install_name,
                    prefix,
                    cellar,
                    library,
                    repository,
                );
                if new_name != install_name {
                    match Command::new("install_name_tool")
                        .args(["-id", &new_name, path_str])
                        .output()
                    {
                        Ok(out) if out.status.success() => {
                            modified = true;
                            debug!("Relocated Mach-O install name: {:?}", path);
                        }
                        Ok(out) => {
                            debug!(
                                "install_name_tool -id failed for {:?}: {}",
                                path,
                                String::from_utf8_lossy(&out.stderr)
                            );
                        }
                        Err(err) => {
                            debug!("install_name_tool -id failed for {:?}: {}", path, err);
                        }
                    }
                }
            }
        }
    }
    modified
}

fn relocate_macho_dylib_paths(
    path_str: &str,
    path: &Path,
    prefix: &str,
    cellar: &str,
    library: &str,
    repository: &str,
) -> bool {
    use std::process::Command;
    let mut modified = false;
    if let Ok(output) = Command::new("otool").args(["-L", path_str]).output() {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            for lib_path in macho_loaded_libraries(&text) {
                if !lib_path.contains("@@HOMEBREW_CELLAR@@")
                    && !lib_path.contains("@@HOMEBREW_PREFIX@@")
                    && !lib_path.contains("@@HOMEBREW_LIBRARY@@")
                    && !lib_path.contains("@@HOMEBREW_REPOSITORY@@")
                {
                    continue;
                }

                let new_path =
                    relocate_homebrew_placeholders(lib_path, prefix, cellar, library, repository);

                let result = Command::new("install_name_tool")
                    .args(["-change", lib_path, &new_path, path_str])
                    .output();

                if let Ok(out) = result {
                    if !out.status.success() {
                        debug!(
                            "install_name_tool -change failed for {:?}: {}",
                            path,
                            String::from_utf8_lossy(&out.stderr)
                        );
                    } else {
                        debug!(
                            "Relocated Mach-O dep {} -> {} in {:?}",
                            lib_path, new_path, path
                        );
                        modified = true;
                    }
                }
            }
        }
    }
    modified
}

fn relocate_macho_rpaths(
    path_str: &str,
    path: &Path,
    prefix: &str,
    cellar: &str,
    library: &str,
    repository: &str,
) -> bool {
    use std::process::Command;
    let mut modified = false;
    if let Ok(output) = Command::new("otool").args(["-l", path_str]).output() {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            for rpath in macho_rpaths(&text) {
                if rpath.contains("@@HOMEBREW_CELLAR@@")
                    || rpath.contains("@@HOMEBREW_PREFIX@@")
                    || rpath.contains("@@HOMEBREW_LIBRARY@@")
                    || rpath.contains("@@HOMEBREW_REPOSITORY@@")
                {
                    let new_rpath =
                        relocate_homebrew_placeholders(rpath, prefix, cellar, library, repository);
                    let result = Command::new("install_name_tool")
                        .args(["-rpath", rpath, &new_rpath, path_str])
                        .output();
                    if let Ok(out) = result {
                        if out.status.success() {
                            debug!("Relocated rpath {} -> {} in {:?}", rpath, new_rpath, path);
                            modified = true;
                        } else {
                            debug!(
                                "install_name_tool -rpath failed for {:?}: {}",
                                path,
                                String::from_utf8_lossy(&out.stderr)
                            );
                        }
                    }
                }
            }
        }
    }
    modified
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[cfg(unix)]
    fn archive_with_symlink(link_path: &str, target: &str) -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let tarball = temp.path().join("archive.tar.gz");
        let file = std::fs::File::create(&tarball).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();

        header.set_entry_type(tar::EntryType::Symlink);
        header.set_mode(0o777);
        header.set_size(0);
        header.set_cksum();
        builder.append_link(&mut header, link_path, target).unwrap();
        builder.finish().unwrap();
        let encoder = builder.into_inner().unwrap();
        encoder.finish().unwrap();

        (temp, tarball)
    }

    fn archive_with_hardlink(link_path: &str, target: &str) -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let tarball = temp.path().join("archive.tar.gz");
        let file = std::fs::File::create(&tarball).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        let mut header = tar::Header::new_gnu();

        header.set_entry_type(tar::EntryType::Link);
        header.set_mode(0o644);
        header.set_size(0);
        header.set_cksum();
        builder.append_link(&mut header, link_path, target).unwrap();
        builder.finish().unwrap();
        let encoder = builder.into_inner().unwrap();
        encoder.finish().unwrap();

        (temp, tarball)
    }

    #[test]
    #[cfg(unix)]
    fn test_homebrew_prefix() {
        let prefix = homebrew_prefix();
        assert!(
            prefix.is_absolute(),
            "Homebrew prefix must be an absolute path"
        );

        let os = std::env::consts::OS;
        let arch = std::env::consts::ARCH;

        match os {
            "macos" => {
                if arch == "aarch64" {
                    assert!(
                        prefix.as_path() == std::path::Path::new("/opt/homebrew")
                            || prefix.join("Cellar").exists(),
                        "Prefix should be standard /opt/homebrew or a valid custom prefix"
                    );
                } else {
                    assert!(
                        prefix.as_path() == std::path::Path::new("/usr/local")
                            || prefix.join("Cellar").exists(),
                        "Prefix should be standard /usr/local or a valid custom prefix"
                    );
                }
            }
            "linux" => {
                let is_standard_linux = prefix.as_path()
                    == std::path::Path::new("/home/linuxbrew/.linuxbrew")
                    || prefix.as_path() == std::path::Path::new("/usr/local");
                let is_user_linux = if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
                {
                    prefix == home.join(".linuxbrew")
                } else {
                    false
                };

                assert!(
                    is_standard_linux || is_user_linux || prefix.join("Cellar").exists(),
                    "Prefix should be standard linux path, user local path, or a valid custom prefix"
                );
            }
            _ => {
                assert_eq!(
                    prefix,
                    PathBuf::from("/usr/local"),
                    "Non-macOS/Linux platforms should default to /usr/local"
                );
            }
        }
    }

    #[tokio::test]
    async fn small_download_reuses_size_probe_and_counts_bytes_once() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            for method in ["HEAD", "GET"] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut lines = BufReader::new(&stream).lines();
                assert_eq!(
                    lines.next().unwrap().unwrap(),
                    format!("{method} / HTTP/1.1")
                );
                while !lines.next().unwrap().unwrap().is_empty() {}
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\n")
                    .unwrap();
                if method == "GET" {
                    stream.write_all(b"wax").unwrap();
                }
            }
        });
        let dl = BottleDownloader {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
        };
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("bottle");
        let totals = DownloadTotals::default();
        assert_eq!(dl.probe_size(&url).await, 3);
        dl.download(&url, &dest, None, 8, Some(&totals))
            .await
            .unwrap();
        server.join().unwrap();
        assert_eq!(std::fs::read(dest).unwrap(), b"wax");
        assert_eq!(totals.expected.load(Ordering::Relaxed), 3);
        assert_eq!(totals.downloaded.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn multipart_rejects_mismatched_ranges_and_rolls_back_progress() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            for invalid in [false, true] {
                for _ in 0..2 {
                    let (mut stream, _) = listener.accept().unwrap();
                    let headers: Vec<_> = BufReader::new(&stream)
                        .lines()
                        .map(|line| line.unwrap().to_ascii_lowercase())
                        .take_while(|line| !line.is_empty())
                        .collect();
                    let range = headers
                        .iter()
                        .find_map(|line| line.strip_prefix("range: bytes="))
                        .unwrap();
                    let (returned, body) = match range {
                        "0-3" => ("0-3", "abcd"),
                        "4-6" if invalid => ("3-5", "def"),
                        "4-6" => ("4-6", "efg"),
                        _ => panic!("unexpected range {range}"),
                    };
                    write!(stream, "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {returned}/7\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                }
            }
        });
        let dl = BottleDownloader {
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
        };
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("bottle");
        let totals = DownloadTotals::default();
        for invalid in [false, true] {
            let result = dl
                .download_multipart(&url, &dest, 7, None, 2, Some(totals.clone()))
                .await;
            assert_eq!(result.is_err(), invalid);
            if !invalid {
                assert_eq!(std::fs::read(&dest).unwrap(), b"abcdefg");
            }
            assert_eq!(totals.downloaded.load(Ordering::Relaxed), 7);
        }
        server.join().unwrap();
    }

    // ── num_connections ──────────────────────────────────────────────────────

    #[test]
    fn num_connections_tiny_file() {
        // <10 MB → ideally 4, but capped by max_connections
        assert_eq!(BottleDownloader::num_connections(1024, 8), 4);
    }

    #[test]
    fn num_connections_medium_file() {
        // 20 MB → ideally 6
        assert_eq!(BottleDownloader::num_connections(20 * 1024 * 1024, 8), 6);
    }

    #[test]
    fn num_connections_large_file() {
        // 60 MB → ideally 8
        assert_eq!(BottleDownloader::num_connections(60 * 1024 * 1024, 8), 8);
    }

    #[test]
    fn num_connections_caps_at_max() {
        // max_connections=2 caps even if ideal is higher
        assert_eq!(BottleDownloader::num_connections(60 * 1024 * 1024, 2), 2);
    }

    #[test]
    fn num_connections_minimum_one() {
        // max_connections=0 still returns at least 1
        assert_eq!(BottleDownloader::num_connections(1024, 0), 1);
    }

    // ── verify_checksum ──────────────────────────────────────────────────────

    #[test]
    fn verify_checksum_correct() {
        use sha2::{Digest, Sha256};
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(b"hello world").unwrap();
        let hash = crate::digest::sha256_hex(&Sha256::digest(b"hello world"));
        let result = crate::digest::verify_sha256_file(f.path(), &hash);
        assert!(result.is_ok(), "{:?}", result);
    }

    #[test]
    fn verify_checksum_mismatch_returns_error() {
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(b"hello world").unwrap();
        let wrong = "0000000000000000000000000000000000000000000000000000000000000000";
        let result = crate::digest::verify_sha256_file(f.path(), wrong);
        assert!(result.is_err(), "expected checksum mismatch error");
        let msg = format!("{:?}", result.unwrap_err());
        assert!(
            msg.contains("mismatch") || msg.contains("Checksum"),
            "error message: {msg}"
        );
    }

    #[test]
    fn verify_checksum_missing_file_returns_error() {
        let path = std::path::Path::new("/tmp/wax-test-nonexistent-file-xyz-123.tar.gz");
        let result = crate::digest::verify_sha256_file(path, "abc123");
        assert!(result.is_err());
    }

    #[cfg(unix)]
    #[test]
    fn extract_keeps_safe_relative_symlink() {
        let (_archive_dir, tarball) = archive_with_symlink("bin/tool", "../lib/tool");
        let dest = tempfile::tempdir().unwrap();

        BottleDownloader::extract(&tarball, dest.path()).unwrap();

        let link = dest.path().join("bin/tool");
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(
            std::fs::read_link(link).unwrap(),
            PathBuf::from("../lib/tool")
        );
    }

    #[cfg(unix)]
    #[test]
    fn extract_rejects_entries_written_through_chained_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let tarball = temp.path().join("archive.tar.gz");
        let file = std::fs::File::create(&tarball).unwrap();
        let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
        let mut builder = tar::Builder::new(encoder);
        for (link, target) in [("a/b/l", "../.."), ("a/b/l/c/m", "../..")] {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_mode(0o777);
            header.set_size(0);
            header.set_cksum();
            builder.append_link(&mut header, link, target).unwrap();
        }
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o644);
        header.set_size(1);
        header.set_cksum();
        builder
            .append_data(&mut header, "a/b/l/c/m/escaped", &b"x"[..])
            .unwrap();
        builder.into_inner().unwrap().finish().unwrap();

        let root = tempfile::tempdir().unwrap();
        let dest = root.path().join("dest");
        assert!(BottleDownloader::extract(&tarball, &dest).is_err());
        assert!(!root.path().join("escaped").exists());
    }

    #[cfg(unix)]
    #[test]
    fn extract_rejects_relative_symlink_that_escapes_destination() {
        let (_archive_dir, tarball) = archive_with_symlink("bin/tool", "../../outside");
        let dest = tempfile::tempdir().unwrap();

        let result = BottleDownloader::extract(&tarball, dest.path());
        assert!(result.is_err());
        assert!(dest.path().join("bin/tool").symlink_metadata().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn extract_rejects_absolute_symlink_target() {
        let (_archive_dir, tarball) = archive_with_symlink("bin/tool", "/tmp/outside");
        let dest = tempfile::tempdir().unwrap();

        let result = BottleDownloader::extract(&tarball, dest.path());

        assert!(result.is_err());
        assert!(format!("{:?}", result.unwrap_err()).contains("absolute"));
    }

    #[cfg(unix)]
    #[test]
    fn extract_allows_homebrew_style_symlink_to_opt() {
        let (_archive_dir, tarball) = archive_with_symlink(
            "yt-dlp/2026.7.4/libexec/bin/python3.14",
            "../../../../../opt/python@3.14/bin/python3.14",
        );
        let dest = tempfile::tempdir().unwrap();

        BottleDownloader::extract(&tarball, dest.path()).unwrap();

        let link = dest.path().join("yt-dlp/2026.7.4/libexec/bin/python3.14");
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(
            std::fs::read_link(link).unwrap(),
            PathBuf::from("../../../../../opt/python@3.14/bin/python3.14")
        );
    }

    #[cfg(unix)]
    #[test]
    fn extract_allows_homebrew_style_symlink_to_cellar() {
        let (_archive_dir, tarball) = archive_with_symlink(
            "yt-dlp/2026.7.4/libexec/bin/python3.14",
            "../../../../../Cellar/python@3.14/3.14.0/bin/python3.14",
        );
        let dest = tempfile::tempdir().unwrap();

        BottleDownloader::extract(&tarball, dest.path()).unwrap();

        let link = dest.path().join("yt-dlp/2026.7.4/libexec/bin/python3.14");
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(
            std::fs::read_link(link).unwrap(),
            PathBuf::from("../../../../../Cellar/python@3.14/3.14.0/bin/python3.14")
        );
    }

    #[cfg(unix)]
    #[test]
    fn extract_rejects_homebrew_style_symlink_that_escapes_prefix() {
        let (_archive_dir, tarball) = archive_with_symlink(
            "yt-dlp/2026.7.4/libexec/bin/python3.14",
            "../../../../../../etc/passwd",
        );
        let dest = tempfile::tempdir().unwrap();

        let result = BottleDownloader::extract(&tarball, dest.path());

        assert!(result.is_err());
        assert!(dest
            .path()
            .join("yt-dlp/2026.7.4/libexec/bin/python3.14")
            .symlink_metadata()
            .is_err());
    }

    #[test]
    fn extract_rejects_hardlink_parent_traversal() {
        let (_archive_dir, tarball) = archive_with_hardlink("bin/tool", "../outside");
        let dest = tempfile::tempdir().unwrap();

        let result = BottleDownloader::extract(&tarball, dest.path());

        assert!(result.is_err());
        assert!(format!("{:?}", result.unwrap_err()).contains("Hard link target"));
    }

    #[test]
    fn relocation_marker_scan_checks_binary_paths_beyond_the_header() {
        assert!(!has_homebrew_marker(b"\xcf\xfa\xed\xfe\0@rpath/lib"));
        assert!(!has_homebrew_marker(b"\x7fELF\0$ORIGIN/lib"));
        let mut universal = b"\xca\xfe\xba\xbe".to_vec();
        universal.resize(65532, 0);
        universal.extend_from_slice(b"@@HOMEBREW_LIBRARY@@/lib");
        assert!(has_homebrew_marker(&universal));
        assert!(has_homebrew_marker(b"\x7fELF\0@@HOMEBREW_REPOSITORY@@"));
    }

    #[cfg(unix)]
    #[test]
    fn relocate_bottle_preserves_read_only_modes_and_ignores_symlinks() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let mut outside = NamedTempFile::new().unwrap();
        outside.write_all(b"@@HOMEBREW_PREFIX@@").unwrap();
        symlink(outside.path(), dir.path().join("link")).unwrap();
        let plain = dir.path().join("plain");
        let script = dir.path().join("script");
        std::fs::write(&plain, b"unchanged").unwrap();
        std::fs::write(&script, b"@@HOMEBREW_PREFIX@@@@HOMEBREW_PREFIX@@").unwrap();
        for path in [&plain, &script] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o555)).unwrap();
        }
        BottleDownloader::relocate_bottle(dir.path(), "/opt").unwrap();
        assert_eq!(std::fs::read(&script).unwrap(), b"/opt/opt");
        assert_eq!(
            std::fs::read(outside.path()).unwrap(),
            b"@@HOMEBREW_PREFIX@@"
        );
        for path in [&plain, &script] {
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o555);
        }
    }

    #[test]
    fn relocate_file_replaces_longer_text_paths() {
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(b"exec @@HOMEBREW_CELLAR@@/odin/bin/odin\nlib @@HOMEBREW_LIBRARY@@/Homebrew\nrepo @@HOMEBREW_REPOSITORY@@/bin\n")
            .unwrap();

        BottleDownloader::relocate_file(
            f.path(),
            &[
                "@@HOMEBREW_CELLAR@@",
                "@@HOMEBREW_PREFIX@@",
                "@@HOMEBREW_LIBRARY@@",
                "@@HOMEBREW_REPOSITORY@@",
            ],
            "/opt/homebrew",
            "/opt/homebrew/Cellar",
            "/opt/homebrew/Library",
            "/opt/homebrew",
        )
        .unwrap();

        let contents = std::fs::read_to_string(f.path()).unwrap();
        assert!(contents.contains("/opt/homebrew/Cellar/odin/bin/odin"));
        assert!(contents.contains("/opt/homebrew/Library/Homebrew"));
        assert!(contents.contains("/opt/homebrew/bin"));
        assert!(!contents.contains("@@HOMEBREW_CELLAR@@"));
        assert!(!contents.contains("@@HOMEBREW_LIBRARY@@"));
        assert!(!contents.contains("@@HOMEBREW_REPOSITORY@@"));
    }

    #[test]
    fn macho_install_name_parser_skips_header() {
        let output =
            "/tmp/libexample.dylib:\n@@HOMEBREW_CELLAR@@/example/1.0/lib/libexample.dylib\n";

        assert_eq!(
            macho_install_name(output),
            Some("@@HOMEBREW_CELLAR@@/example/1.0/lib/libexample.dylib")
        );
    }

    #[test]
    fn macho_load_parser_extracts_only_library_paths() {
        let output = "/tmp/tool:\n\t@@HOMEBREW_PREFIX@@/opt/zstd/lib/libzstd.1.dylib (compatibility version 1.0.0, current version 1.5.7)\n\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0, current version 1351.0.0)\n";

        assert_eq!(
            macho_loaded_libraries(output),
            vec![
                "@@HOMEBREW_PREFIX@@/opt/zstd/lib/libzstd.1.dylib",
                "/usr/lib/libSystem.B.dylib"
            ]
        );
    }

    #[test]
    fn macho_rpath_parser_extracts_lc_rpath_paths() {
        let output = "Load command 12\n          cmd LC_RPATH\n      cmdsize 48\n         path @@HOMEBREW_PREFIX@@/lib (offset 12)\nLoad command 13\n          cmd LC_LOAD_DYLIB\n";

        assert_eq!(macho_rpaths(output), vec!["@@HOMEBREW_PREFIX@@/lib"]);
    }

    #[test]
    fn homebrew_placeholder_relocation_updates_all_macho_fields() {
        let relocated = relocate_homebrew_placeholders(
            "@@HOMEBREW_PREFIX@@/lib:@@HOMEBREW_CELLAR@@/pkg/1/lib:@@HOMEBREW_LIBRARY@@/Homebrew:@@HOMEBREW_REPOSITORY@@/repo",
            "/opt/homebrew",
            "/opt/homebrew/Cellar",
            "/opt/homebrew/Library",
            "/opt/homebrew",
        );

        assert_eq!(
            relocated,
            "/opt/homebrew/lib:/opt/homebrew/Cellar/pkg/1/lib:/opt/homebrew/Library/Homebrew:/opt/homebrew/repo"
        );
    }

    #[test]
    fn copy_extracted_bottle_merges_nonempty_destination() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("new"), b"new").unwrap();
        std::fs::write(dst.path().join("old"), b"old").unwrap();
        copy_extracted_bottle_to_cellar(src.path(), "myformula", "1.0.0", dst.path()).unwrap();
        assert_eq!(std::fs::read(dst.path().join("new")).unwrap(), b"new");
        assert_eq!(std::fs::read(dst.path().join("old")).unwrap(), b"old");
    }

    #[cfg(unix)]
    #[test]
    fn copy_extracted_bottle_rejects_symlink_layout_roots() {
        use std::os::unix::fs::symlink;
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(outside.path().join("1.0.0")).unwrap();
        for root in ["myformula", "myformula/1.0.0"] {
            let src = tempfile::tempdir().unwrap();
            let link = src.path().join(root);
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(outside.path(), link).unwrap();
            let dst = src.path().join("cellar");
            assert!(
                copy_extracted_bottle_to_cellar(src.path(), "myformula", "1.0.0", &dst).is_err()
            );
            assert!(!dst.exists());
            assert!(outside.path().join("1.0.0").is_dir());
        }
    }

    #[test]
    fn copy_extracted_bottle_to_cellar_uses_actual_content_dir() {
        let extract_dir = tempfile::tempdir().unwrap();
        let name = "myformula";
        let cellar_version = "1.0.0";
        let formula_cellar = tempfile::tempdir().unwrap();

        // extract_dir/name/cellar_version
        let actual_content_dir = extract_dir.path().join(name).join(cellar_version);
        std::fs::create_dir_all(&actual_content_dir).unwrap();
        std::fs::write(actual_content_dir.join("file.txt"), b"actual").unwrap();

        copy_extracted_bottle_to_cellar(
            extract_dir.path(),
            name,
            cellar_version,
            formula_cellar.path(),
        )
        .unwrap();

        let contents = std::fs::read_to_string(formula_cellar.path().join("file.txt")).unwrap();
        assert_eq!(contents, "actual");
        #[cfg(unix)]
        assert!(!actual_content_dir.exists());
    }

    #[test]
    fn copy_extracted_bottle_to_cellar_uses_name_dir() {
        let extract_dir = tempfile::tempdir().unwrap();
        let name = "myformula";
        let cellar_version = "1.0.0";
        let formula_cellar = tempfile::tempdir().unwrap();

        // extract_dir/name
        let name_dir = extract_dir.path().join(name);
        std::fs::create_dir_all(&name_dir).unwrap();
        std::fs::write(name_dir.join("file.txt"), b"name").unwrap();

        copy_extracted_bottle_to_cellar(
            extract_dir.path(),
            name,
            cellar_version,
            formula_cellar.path(),
        )
        .unwrap();

        let contents = std::fs::read_to_string(formula_cellar.path().join("file.txt")).unwrap();
        assert_eq!(contents, "name");
    }

    #[test]
    fn copy_extracted_bottle_to_cellar_uses_extract_dir() {
        let extract_dir = tempfile::tempdir().unwrap();
        let name = "myformula";
        let cellar_version = "1.0.0";
        let formula_cellar = tempfile::tempdir().unwrap();

        // extract_dir directly
        std::fs::write(extract_dir.path().join("file.txt"), b"extract").unwrap();

        copy_extracted_bottle_to_cellar(
            extract_dir.path(),
            name,
            cellar_version,
            formula_cellar.path(),
        )
        .unwrap();

        let contents = std::fs::read_to_string(formula_cellar.path().join("file.txt")).unwrap();
        assert_eq!(contents, "extract");
    }

    #[test]
    fn test_detect_platform() {
        let os = std::env::consts::OS;
        let arch = std::env::consts::ARCH;

        let expected = match (os, arch) {
            ("macos", arch) => {
                let prefix = if arch == "aarch64" { "arm64_" } else { "" };
                let codename = macos_codename();
                format!("{}{}", prefix, codename)
            }
            ("linux", "x86_64") => "x86_64_linux".to_string(),
            ("linux", "aarch64" | "arm") => "arm64_linux".to_string(),
            _ => "unknown".to_string(),
        };

        let actual = detect_platform();
        assert_eq!(actual, expected);
        assert!(!actual.is_empty());
        assert!(!actual.contains(' '));
    }
}
