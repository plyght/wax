use crate::bottle::{BottleDownloader, DownloadTotals};
use crate::digest::verify_sha256_file;
use crate::error::Result;
use crate::ui::{dirs, Stage};
use indicatif::ProgressBar;
use std::path::Path;

impl BottleDownloader {
    /// Split the pool between active downloads without a separate round of size probes.
    pub fn connection_budget(concurrent: usize) -> usize {
        (Self::GLOBAL_CONNECTION_POOL / concurrent.max(1))
            .clamp(1, Self::MAX_CONNECTIONS_PER_DOWNLOAD)
    }

    pub async fn download_verified(
        &self,
        url: &str,
        dest: &Path,
        sha256: &str,
        progress: &ProgressBar,
        connections: usize,
        totals: Option<&DownloadTotals>,
    ) -> Result<()> {
        let cache = dirs::wax_cache_dir()
            .ok()
            .filter(|_| sha256.len() == 64 && sha256.bytes().all(|c| c.is_ascii_hexdigit()))
            .map(|dir| dir.join("bottles").join(sha256));
        if let Some(path) = &cache {
            let lookup = Stage::new("bottle.cache_lookup");
            // Verify a private copy, never extract directly from a shared mutable file.
            if restore(path, dest, sha256) {
                drop(lookup);
                tracing::debug!("Using verified cached bottle {sha256}");
                return Ok(());
            }
        }
        let download = Stage::new("bottle.download");
        self.download(url, dest, Some(progress), connections, totals)
            .await?;
        drop(download);
        let verify = Stage::new("bottle.verify");
        verify_sha256_file(dest, sha256)?;
        drop(verify);
        if let Some(path) = cache {
            let _publish = Stage::new("bottle.cache_store");
            if let Err(err) = publish(dest, &path) {
                tracing::debug!("Unable to cache verified bottle: {err}");
            }
        }
        Ok(())
    }
}

fn restore(path: &Path, dest: &Path, sha256: &str) -> bool {
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) || std::fs::copy(path, dest).is_err() {
        return false;
    }
    let _verify = Stage::new("bottle.cache_verify");
    if verify_sha256_file(dest, sha256).is_ok() {
        return true;
    }
    let _ = std::fs::remove_file(dest);
    false
}

fn publish(dest: &Path, path: &Path) -> std::io::Result<()> {
    let dir = path.parent().unwrap();
    std::fs::create_dir_all(dir)?;
    let tmp = tempfile::NamedTempFile::new_in(dir)?;
    std::fs::copy(dest, tmp.path())?;
    tmp.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_bytes_must_still_match_the_expected_digest() {
        let tmp = tempfile::tempdir().unwrap();
        let archive = tmp.path().join("archive");
        let cached = tmp.path().join("cache/bottle");
        let dest = tmp.path().join("private");
        let sha = crate::digest::sha256_digest_hex(b"original");
        std::fs::write(&archive, b"original").unwrap();
        publish(&archive, &cached).unwrap();
        assert!(restore(&cached, &dest, &sha));
        std::fs::write(&cached, b"corrupted").unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"original");
        assert!(!restore(&cached, &dest, &sha));
        assert!(!dest.exists());
        publish(&archive, &cached).unwrap();
        assert!(restore(&cached, &dest, &sha));
    }
}
