use crate::api::{Cask, Formula};
use crate::error::{Result, WaxError};
use crate::formula_parser::FormulaParser;
use crate::ui::dirs;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tokio::fs;
use tracing::{debug, info, instrument};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TapKind {
    GitHub { user: String, repo: String },
    Git { url: String },
    LocalDir { path: PathBuf },
    LocalFile { path: PathBuf },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tap {
    pub full_name: String,
    pub kind: TapKind,
    pub path: PathBuf,
}

impl Tap {
    pub fn from_spec(spec: &str) -> Result<Self> {
        let expanded = shellexpand::tilde(spec).to_string();
        let path = Path::new(&expanded);

        if path.exists() {
            if path.is_file() {
                if path.extension().and_then(|s| s.to_str()) == Some("rb") {
                    return Self::new_local_file(path);
                } else {
                    return Err(WaxError::TapError(
                        "Local file must have .rb extension".to_string(),
                    ));
                }
            } else if path.is_dir() {
                return Self::new_local_dir(path);
            }
        }

        if expanded.starts_with("http://") {
            return Err(WaxError::TapError(
                "Insecure tap URLs are not supported; use https://, git@, or a local path"
                    .to_string(),
            ));
        }

        if expanded.starts_with("https://") || expanded.starts_with("git@") {
            return Self::new_git(&expanded);
        }

        let parts: Vec<&str> = spec.split('/').collect();
        if parts.len() == 2 && !spec.contains('.') && !spec.starts_with('/') {
            return Self::new_github(parts[0], parts[1]);
        }

        Err(WaxError::TapError(format!(
            "Invalid tap specification: {}. Use 'user/repo', a Git URL, or a local path",
            spec
        )))
    }

    pub fn new_github(user: &str, repo: &str) -> Result<Self> {
        let full_name = format!("{}/{}", user, repo);
        let path = Self::tap_directory()?
            .join(user)
            .join(format!("homebrew-{}", repo));

        Ok(Self {
            full_name,
            kind: TapKind::GitHub {
                user: user.to_string(),
                repo: repo.to_string(),
            },
            path,
        })
    }

    pub fn new_git(url: &str) -> Result<Self> {
        let name = Self::extract_name_from_url(url);
        let path = Self::tap_directory()?.join("custom").join(&name);

        Ok(Self {
            full_name: format!("custom/{}", name),
            kind: TapKind::Git {
                url: url.to_string(),
            },
            path,
        })
    }

    pub fn new_local_dir(dir: &Path) -> Result<Self> {
        let canonicalized = dunce::canonicalize(dir)?;
        let name = canonicalized
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| WaxError::TapError("Invalid directory path".to_string()))?;

        Ok(Self {
            full_name: format!("local/{}", name),
            kind: TapKind::LocalDir {
                path: canonicalized.clone(),
            },
            path: canonicalized,
        })
    }

    pub fn new_local_file(file: &Path) -> Result<Self> {
        let canonicalized = dunce::canonicalize(file)?;
        let name = canonicalized
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| WaxError::TapError("Invalid file path".to_string()))?;

        Ok(Self {
            full_name: format!("local/{}", name),
            kind: TapKind::LocalFile {
                path: canonicalized.clone(),
            },
            path: canonicalized,
        })
    }

    fn extract_name_from_url(url: &str) -> String {
        let path_part = url
            .trim_end_matches(".git")
            .split('/')
            .next_back()
            .unwrap_or("custom-tap");
        path_part.to_string()
    }

    fn tap_directory() -> Result<PathBuf> {
        Ok(dirs::wax_dir()?.join("taps"))
    }

    pub fn formula_dir(&self) -> PathBuf {
        match &self.kind {
            TapKind::LocalFile { .. } => self.path.parent().unwrap_or(&self.path).to_path_buf(),
            _ => {
                let formula_subdir = self.path.join("Formula");
                if formula_subdir.exists() {
                    formula_subdir
                } else {
                    self.path.clone()
                }
            }
        }
    }

    pub fn cask_dir(&self) -> PathBuf {
        match &self.kind {
            TapKind::LocalFile { path } => path.parent().unwrap_or(path).to_path_buf(),
            TapKind::LocalDir { .. } | TapKind::GitHub { .. } | TapKind::Git { .. } => {
                self.path.join("Casks")
            }
        }
    }

    pub fn url(&self) -> Option<String> {
        match &self.kind {
            TapKind::GitHub { user, repo } => {
                Some(format!("https://github.com/{}/homebrew-{}.git", user, repo))
            }
            TapKind::Git { url } => Some(url.clone()),
            TapKind::LocalDir { path } => Some(format!("file://{}", path.display())),
            TapKind::LocalFile { path } => Some(format!("file://{}", path.display())),
        }
    }
}

pub struct TapManager {
    taps: HashMap<String, Tap>,
    state_path: PathBuf,
}

impl TapManager {
    pub fn new() -> Result<Self> {
        let state_path = dirs::wax_dir()?.join("taps.json");
        Ok(Self {
            taps: HashMap::new(),
            state_path,
        })
    }

    #[cfg(test)]
    pub(crate) fn for_test(tap: Tap, state_path: PathBuf) -> Self {
        Self {
            taps: HashMap::from([(tap.full_name.clone(), tap)]),
            state_path,
        }
    }

    pub async fn load(&mut self) -> Result<()> {
        if !self.state_path.exists() {
            return Ok(());
        }

        let json = fs::read_to_string(&self.state_path).await?;

        match serde_json::from_str(&json) {
            Ok(taps) => {
                self.taps = taps;
            }
            Err(_) => {
                debug!("Migrating legacy taps.json format");
                self.taps = Self::migrate_legacy_taps(&json)?;
                self.save().await?;
            }
        }

        Ok(())
    }

    fn migrate_legacy_taps(json: &str) -> Result<HashMap<String, Tap>> {
        let legacy: HashMap<String, serde_json::Value> = serde_json::from_str(json)
            .map_err(|e| WaxError::CacheError(format!("Failed to parse taps.json: {}", e)))?;

        let mut taps = HashMap::new();

        for (name, value) in legacy {
            let full_name = value
                .get("full_name")
                .and_then(|v| v.as_str())
                .unwrap_or(&name)
                .to_string();

            let path = value
                .get("path")
                .and_then(|v| v.as_str())
                .map(PathBuf::from)
                .unwrap_or_default();

            let kind = if let (Some(user), Some(repo)) = (
                value.get("user").and_then(|v| v.as_str()),
                value.get("repo").and_then(|v| v.as_str()),
            ) {
                TapKind::GitHub {
                    user: user.to_string(),
                    repo: repo.to_string(),
                }
            } else if let Some(url) = value.get("url").and_then(|v| v.as_str()) {
                TapKind::Git {
                    url: url.to_string(),
                }
            } else if path.is_file() {
                TapKind::LocalFile { path: path.clone() }
            } else {
                TapKind::LocalDir { path: path.clone() }
            };

            taps.insert(
                name,
                Tap {
                    full_name,
                    kind,
                    path,
                },
            );
        }

        Ok(taps)
    }

    pub async fn save(&self) -> Result<()> {
        let parent = self
            .state_path
            .parent()
            .ok_or_else(|| WaxError::CacheError("Cannot determine parent directory".into()))?;
        fs::create_dir_all(parent).await?;

        let json = serde_json::to_string_pretty(&self.taps)?;
        fs::write(&self.state_path, json).await?;
        Ok(())
    }

    #[instrument(skip(self))]
    pub async fn add_tap(&mut self, spec: &str) -> Result<()> {
        info!("Adding tap: {}", spec);

        let tap = Tap::from_spec(spec)?;

        if self.taps.contains_key(&tap.full_name) {
            return Err(WaxError::TapError(format!(
                "Tap {} is already added",
                tap.full_name
            )));
        }

        match &tap.kind {
            TapKind::GitHub { .. } | TapKind::Git { .. } => {
                if tap.path.exists() {
                    return Err(WaxError::TapError(format!(
                        "Tap directory {} already exists",
                        tap.path.display()
                    )));
                }
                let parent = tap.path.parent().ok_or_else(|| {
                    WaxError::TapError(format!(
                        "Tap path has no parent directory: {}",
                        tap.path.display()
                    ))
                })?;
                fs::create_dir_all(parent).await?;
                self.clone_tap(&tap).await?;
            }
            TapKind::LocalDir { path } => {
                if !path.exists() {
                    return Err(WaxError::TapError(format!(
                        "Local directory does not exist: {}",
                        path.display()
                    )));
                }
            }
            TapKind::LocalFile { path } => {
                if !path.exists() {
                    return Err(WaxError::TapError(format!(
                        "Local file does not exist: {}",
                        path.display()
                    )));
                }
            }
        }

        self.taps.insert(tap.full_name.clone(), tap);
        self.save().await?;

        Ok(())
    }

    pub async fn ensure_tap(&mut self, spec: &str) -> Result<()> {
        let tap = Tap::from_spec(spec)?;
        if self.taps.contains_key(&tap.full_name) {
            return Ok(());
        }
        self.add_tap(spec).await?;
        Ok(())
    }

    fn is_missing_repo_error(stderr: &str) -> bool {
        stderr.contains("could not read Username")
            || stderr.contains("Repository not found")
            || stderr.contains("terminal prompts disabled")
    }

    #[instrument(skip(self))]
    async fn clone_tap(&self, tap: &Tap) -> Result<()> {
        let url = tap.url().ok_or_else(|| {
            WaxError::TapError("Cannot clone tap without a valid URL".to_string())
        })?;
        debug!("Cloning tap from {}", url);
        Self::validate_clone_url(&url)?;

        let output = tokio::process::Command::new("git")
            .arg("clone")
            .arg("--depth=1")
            .arg("--single-branch")
            .arg("--")
            .arg(&url)
            .arg(&tap.path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .await?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if Self::is_missing_repo_error(&stderr) {
                return Err(WaxError::TapError(format!(
                    "Tap {} not found (no public repository at {})",
                    tap.full_name, url
                )));
            }
            return Err(WaxError::TapError(format!(
                "Failed to clone tap: {}",
                stderr
            )));
        }

        Ok(())
    }

    #[instrument(skip(self))]
    pub async fn remove_tap(&mut self, spec: &str) -> Result<()> {
        info!("Removing tap: {}", spec);

        let tap = self.get_tap(spec)?;
        let full_name = &tap.full_name;

        match &tap.kind {
            TapKind::GitHub { .. } | TapKind::Git { .. } => {
                if tap.path.exists() {
                    fs::remove_dir_all(&tap.path).await?;
                }
            }
            TapKind::LocalDir { .. } | TapKind::LocalFile { .. } => {}
        }

        self.taps.remove(full_name);
        self.save().await?;

        Ok(())
    }

    pub fn list_taps(&self) -> Vec<&Tap> {
        self.taps.values().collect()
    }

    /// Re-clone any GitHub/Git tap whose directory is missing or not a valid git repo.
    pub async fn repair_all(&mut self) -> Result<Vec<String>> {
        let tap_names: Vec<String> = self.taps.keys().cloned().collect();
        let mut repaired = Vec::new();

        for name in tap_names {
            let tap = self.taps[&name].clone();
            match &tap.kind {
                TapKind::GitHub { .. } | TapKind::Git { .. } => {
                    let needs_repair = if !tap.path.exists() {
                        true
                    } else {
                        let check = tokio::process::Command::new("git")
                            .args(["rev-parse", "--git-dir"])
                            .current_dir(&tap.path)
                            .output()
                            .await;
                        check.map(|o| !o.status.success()).unwrap_or(true)
                    };

                    if needs_repair {
                        if tap.path.exists() {
                            fs::remove_dir_all(&tap.path).await?;
                        }
                        if let Some(parent) = tap.path.parent() {
                            fs::create_dir_all(parent).await?;
                        }
                        self.clone_tap(&tap).await?;
                        repaired.push(name);
                    }
                }
                TapKind::LocalDir { .. } | TapKind::LocalFile { .. } => {}
            }
        }

        Ok(repaired)
    }

    pub async fn has_tap(&self, tap_name: &str) -> bool {
        self.taps.contains_key(tap_name)
    }

    pub fn get_tap(&self, spec: &str) -> Result<Tap> {
        if let Some(tap) = self.taps.get(spec) {
            return Ok(tap.clone());
        }
        let tap = Tap::from_spec(spec)?;
        self.taps
            .get(&tap.full_name)
            .cloned()
            .ok_or_else(|| WaxError::TapError(format!("Tap {} not found", tap.full_name)))
    }

    /// Allowed remote hosts for `git clone` tap sources.
    fn is_allowed_clone_host(host: &str) -> bool {
        matches!(
            host,
            "github.com" | "gitlab.com" | "codeberg.org" | "bitbucket.org"
        )
    }

    /// Reject tap clone URLs outside the trusted host allowlist.
    pub fn validate_clone_url(url: &str) -> Result<()> {
        if url.starts_with("file://") {
            return Ok(());
        }

        let host = if let Some(rest) = url.strip_prefix("git@") {
            rest.split(':').next().unwrap_or("").to_string()
        } else if let Ok(parsed) = reqwest::Url::parse(url) {
            if parsed.scheme() != "https" {
                return Err(WaxError::TapError(format!(
                    "Insecure tap URL scheme '{}'; use https:// or git@",
                    parsed.scheme()
                )));
            }
            parsed.host_str().unwrap_or("").to_string()
        } else {
            return Err(WaxError::TapError(format!("Invalid tap URL: {}", url)));
        };

        if Self::is_allowed_clone_host(&host) {
            Ok(())
        } else {
            Err(WaxError::TapError(format!(
                "Tap host '{}' is not in the allowlist (github.com, gitlab.com, codeberg.org, bitbucket.org)",
                host
            )))
        }
    }

    #[instrument(skip(self))]
    pub async fn update_tap(&mut self, spec: &str) -> Result<()> {
        info!("Updating tap: {}", spec);

        let tap = self.get_tap(spec)?;

        match &tap.kind {
            TapKind::GitHub { .. } | TapKind::Git { .. } => {
                if !tap.path.exists() {
                    return Err(WaxError::TapError(format!(
                        "Tap directory does not exist: {}",
                        tap.path.display()
                    )));
                }

                let fetch_output = tokio::process::Command::new("git")
                    .args(["fetch", "--depth=1"])
                    .current_dir(&tap.path)
                    .env("GIT_TERMINAL_PROMPT", "0")
                    .output()
                    .await?;

                if !fetch_output.status.success() {
                    let stderr = String::from_utf8_lossy(&fetch_output.stderr);
                    return Err(WaxError::TapError(format!(
                        "Failed to fetch tap updates: {}",
                        stderr
                    )));
                }

                let reset_output = tokio::process::Command::new("git")
                    .args(["reset", "--hard", "origin/HEAD"])
                    .current_dir(&tap.path)
                    .output()
                    .await?;

                if !reset_output.status.success() {
                    let stderr = String::from_utf8_lossy(&reset_output.stderr);
                    return Err(WaxError::TapError(format!(
                        "Failed to update tap: {}",
                        stderr
                    )));
                }
            }
            TapKind::LocalDir { .. } | TapKind::LocalFile { .. } => {
                info!("Local tap, no update needed (managed externally)");
            }
        }

        Ok(())
    }

    #[instrument(skip(self))]
    pub async fn load_formulae_from_tap(&self, tap: &Tap) -> Result<Vec<Formula>> {
        debug!("Loading formulae from tap: {}", tap.full_name);

        match &tap.kind {
            TapKind::LocalFile { path } => {
                if !path.exists() {
                    return Ok(Vec::new());
                }

                match Self::parse_formula_file(path, &tap.full_name).await {
                    Ok(formula) => Ok(vec![formula]),
                    Err(e) => {
                        debug!("{}", e);
                        Ok(Vec::new())
                    }
                }
            }
            _ => {
                let formula_dir = tap.formula_dir();
                if !formula_dir.exists() {
                    return Ok(Vec::new());
                }

                let mut formulae = Vec::new();
                for path in tap_rb_files(tap, &formula_dir).await? {
                    let content = match fs::read_to_string(&path).await {
                        Ok(c) => c,
                        Err(e) => {
                            debug!("{}", e);
                            continue;
                        }
                    };
                    if FormulaParser::is_homebrew_cask_rb(&content) {
                        continue;
                    }
                    match Self::parse_formula_file(&path, &tap.full_name).await {
                        Ok(formula) => formulae.push(formula),
                        Err(e) => debug!("{}", e),
                    }
                }

                Ok(formulae)
            }
        }
    }

    async fn parse_formula_file(path: &Path, tap_full_name: &str) -> Result<Formula> {
        let content = fs::read_to_string(path).await?;
        Self::parse_formula_content(path, tap_full_name, &content)
    }

    pub(crate) fn parse_formula_content(
        path: &Path,
        tap_full_name: &str,
        content: &str,
    ) -> Result<Formula> {
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();

        match FormulaParser::parse_ruby_formula(&name, content) {
            Ok(parsed) => Ok(Formula {
                name: parsed.name.clone(),
                full_name: format!("{}/{}", tap_full_name, parsed.name),
                desc: parsed.desc.clone(),
                homepage: parsed.homepage.clone().unwrap_or_default(),
                versions: crate::api::Versions {
                    stable: parsed.source.version.clone(),
                    bottle: false,
                },
                revision: 0,
                installed: None,
                dependencies: Some(parsed.runtime_dependencies.clone()),
                build_dependencies: Some(parsed.build_dependencies.clone()),
                bottle: None,
                deprecated: false,
                disabled: false,
                deprecation_reason: None,
                disable_reason: None,
                keg_only: None,
                keg_only_reason: None,
                post_install_defined: false,
                rb_path: Some(path.to_path_buf()),
            }),
            Err(e) => Err(crate::error::WaxError::ParseError(format!(
                "Failed to parse formula {}: {}",
                name, e
            ))),
        }
    }

    #[instrument(skip(self))]
    pub async fn load_casks_from_tap(&self, tap: &Tap) -> Result<Vec<Cask>> {
        debug!("Loading casks from tap: {}", tap.full_name);

        if matches!(tap.kind, TapKind::LocalFile { .. }) {
            return Ok(Vec::new());
        }

        let cask_dir = tap.cask_dir();
        if !cask_dir.exists() {
            return Ok(Vec::new());
        }

        let mut casks = Vec::new();
        for path in tap_rb_files(tap, &cask_dir).await? {
            let token = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            if token.is_empty() {
                continue;
            }
            let content = fs::read_to_string(&path).await?;
            if !FormulaParser::is_homebrew_cask_rb(&content) {
                continue;
            }
            match FormulaParser::parse_ruby_cask(&token, &tap.full_name, &content) {
                Ok(mut cask) => {
                    cask.rb_path = Some(path);
                    casks.push(cask);
                }
                Err(e) => debug!("{}", e),
            }
        }

        Ok(casks)
    }
}

pub(crate) async fn tap_rb_files(tap: &Tap, dir: &Path) -> Result<Vec<PathBuf>> {
    let shard = !matches!(tap.full_name.as_str(), "homebrew/core" | "homebrew/cask")
        && dir != tap.path.as_path();
    let mut files = Vec::new();
    let mut entries = match fs::read_dir(dir).await {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(files),
        Err(e) => return Err(e.into()),
    };
    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) == Some("rb") {
            files.push(path);
        } else if shard && entry.file_name().len() == 1 && entry.file_type().await?.is_dir() {
            let mut shard_entries = fs::read_dir(&path).await?;
            while let Some(child) = shard_entries.next_entry().await? {
                let child = child.path();
                if child.extension().and_then(|s| s.to_str()) == Some("rb") {
                    files.push(child);
                }
            }
        }
    }
    files.sort();
    Ok(files)
}

impl Default for TapManager {
    fn default() -> Self {
        Self::new().expect("Failed to initialize TapManager")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(repo: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    async fn snapshot_bytes(cache: &crate::cache::Cache) -> Vec<u8> {
        let mut entries = fs::read_dir(cache.cache_dir_path().join("taps/index-v1"))
            .await
            .unwrap();
        fs::read(entries.next_entry().await.unwrap().unwrap().path())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn git_update_preserves_unchanged_and_failed_fetch_snapshots() {
        let tmp = tempfile::tempdir().unwrap();
        let remote = tmp.path().join("remote");
        fs::create_dir_all(remote.join("Formula")).await.unwrap();
        git(&remote, &["init", "-b", "main"]);
        let source = r#"class Example < Formula
  url "https://example.invalid/example-1.0.tar.gz"
  version "1.0"
  sha256 "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
  def install
    bin.install "example"
  end
end
"#;
        fs::write(remote.join("Formula/example.rb"), source)
            .await
            .unwrap();
        git(&remote, &["add", "."]);
        git(
            &remote,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-m",
                "initial",
            ],
        );
        let checkout = tmp.path().join("checkout");
        git(
            tmp.path(),
            &[
                "clone",
                remote.to_str().unwrap(),
                checkout.to_str().unwrap(),
            ],
        );
        let tap = Tap {
            full_name: "custom/fixture.git-name".into(),
            kind: TapKind::Git {
                url: format!("file://{}", remote.display()),
            },
            path: checkout.clone(),
        };
        let mut manager = TapManager {
            taps: HashMap::from([(tap.full_name.clone(), tap.clone())]),
            state_path: tmp.path().join("taps.json"),
        };
        let cache = crate::cache::Cache::for_test(tmp.path().join("cache"));
        cache
            .update_tap_if_stale(&mut manager, &tap.full_name)
            .await
            .unwrap();
        let before = snapshot_bytes(&cache).await;
        cache
            .update_tap(&mut manager, &tap.full_name)
            .await
            .unwrap();
        assert_eq!(snapshot_bytes(&cache).await, before);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&before).unwrap()["indexed_commit"],
            git(&checkout, &["rev-parse", "HEAD"])
        );
        fs::write(
            remote.join("Formula/example.rb"),
            source.replace("1.0", "2.0"),
        )
        .await
        .unwrap();
        git(&remote, &["add", "."]);
        git(
            &remote,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-m",
                "changed",
            ],
        );
        let stamp = checkout.join(".git/wax-last-fetch");
        let fetch_head = checkout.join(".git/FETCH_HEAD");
        let fetched = fs::metadata(&stamp).await.unwrap().modified().unwrap();
        fs::remove_file(&fetch_head).await.unwrap();
        cache
            .update_tap_if_stale(&mut manager, &tap.full_name)
            .await
            .unwrap();
        assert!(!fetch_head.exists());
        assert_eq!(
            fs::metadata(&stamp).await.unwrap().modified().unwrap(),
            fetched
        );
        assert_eq!(snapshot_bytes(&cache).await, before);
        cache
            .update_tap(&mut manager, &tap.full_name)
            .await
            .unwrap();
        assert!(fetch_head.exists());
        let changed = snapshot_bytes(&cache).await;
        assert_ne!(changed, before);
        assert_eq!(
            manager.load_formulae_from_tap(&tap).await.unwrap()[0]
                .versions
                .stable,
            "2.0"
        );
        let hour = std::time::Duration::from_secs(3600);
        for stale in [fetched - hour, fetched + hour] {
            std::fs::File::options()
                .write(true)
                .open(&stamp)
                .unwrap()
                .set_modified(stale)
                .unwrap();
            fs::remove_file(&fetch_head).await.unwrap();
            cache
                .update_tap_if_stale(&mut manager, &tap.full_name)
                .await
                .unwrap();
            assert!(fetch_head.exists());
        }
        let moved = tmp.path().join("moved");
        fs::rename(&checkout, &moved).await.unwrap();
        assert!(cache
            .update_tap_if_stale(&mut manager, &tap.full_name)
            .await
            .is_err());
        fs::rename(&moved, &checkout).await.unwrap();
        git(
            &checkout,
            &[
                "remote",
                "set-url",
                "origin",
                tmp.path().join("missing").to_str().unwrap(),
            ],
        );
        let head = git(&checkout, &["rev-parse", "HEAD"]);
        assert!(cache
            .update_tap(&mut manager, &tap.full_name)
            .await
            .is_err());
        assert!(cache
            .update_tap_if_stale(&mut manager, &tap.full_name)
            .await
            .is_err());
        assert_eq!(snapshot_bytes(&cache).await, changed);
        assert_eq!(git(&checkout, &["rev-parse", "HEAD"]), head);
    }

    #[test]
    fn missing_repo_errors_are_detected() {
        assert!(TapManager::is_missing_repo_error(
            "fatal: could not read Username for 'https://github.com': terminal prompts disabled"
        ));
        assert!(TapManager::is_missing_repo_error(
            "remote: Repository not found.\nfatal: repository not found"
        ));
        assert!(!TapManager::is_missing_repo_error(
            "fatal: unable to access: Could not resolve host"
        ));
    }

    // ── Tap::from_spec ────────────────────────────────────────────────────────

    #[test]
    fn from_spec_github_user_repo() {
        let tap = Tap::from_spec("homebrew/core").unwrap();
        assert_eq!(tap.full_name, "homebrew/core");
        assert!(matches!(tap.kind, TapKind::GitHub { ref user, ref repo }
            if user == "homebrew" && repo == "core"));
    }

    #[test]
    fn from_spec_github_url() {
        let tap = Tap::from_spec("https://github.com/homebrew/homebrew-core.git").unwrap();
        assert!(matches!(tap.kind, TapKind::Git { .. }));
    }

    #[test]
    fn from_spec_git_at_url() {
        let tap = Tap::from_spec("git@github.com:homebrew/homebrew-core.git").unwrap();
        assert!(matches!(tap.kind, TapKind::Git { .. }));
    }

    #[test]
    fn from_spec_invalid_returns_error() {
        let result = Tap::from_spec("not/a/valid/tap/spec");
        assert!(result.is_err(), "expected error for invalid spec");
    }

    #[test]
    fn from_spec_bare_word_returns_error() {
        let result = Tap::from_spec("justaword");
        assert!(result.is_err());
    }

    // ── Tap::url ──────────────────────────────────────────────────────────────

    #[test]
    fn github_tap_url_format() {
        let tap = Tap::from_spec("myuser/mytap").unwrap();
        let url = tap.url().unwrap();
        assert_eq!(url, "https://github.com/myuser/homebrew-mytap.git");
    }

    #[test]
    fn git_tap_url_passthrough() {
        let url = "https://example.com/my-tap.git";
        let tap = Tap::from_spec(url).unwrap();
        assert_eq!(tap.url().unwrap(), url);
    }

    // ── TapManager ────────────────────────────────────────────────────────────

    #[test]
    fn new_tap_manager_starts_empty() {
        let mgr = TapManager::new().unwrap();
        assert!(mgr.list_taps().is_empty());
    }
}
