use crate::bottle::{detect_platform, homebrew_prefix, run_command_with_timeout, SafeCommand};
use crate::error::{Result, WaxError};
use crate::sudo;
use crate::ui::dirs;
use crate::version::sort_versions;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
#[cfg(unix)]
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use tokio::fs;
use tracing::{debug, instrument};

#[cfg(unix)]
fn normalize_path(path: &Path) -> PathBuf {
    let mut comps: Vec<OsString> = Vec::new();
    let mut has_root = false;
    for c in path.components() {
        match c {
            std::path::Component::Prefix(_) => {
                comps.clear();
                comps.push(c.as_os_str().to_os_string());
                has_root = false;
            }
            std::path::Component::RootDir => {
                comps.clear();
                comps.push(c.as_os_str().to_os_string());
                has_root = true;
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if let Some(last) = comps.last() {
                    if last.as_os_str() == OsStr::new("..") {
                        comps.push(OsString::from(".."));
                    } else if has_root && comps.len() == 1 {
                    } else {
                        comps.pop();
                    }
                } else {
                    comps.push(OsString::from(".."));
                }
            }
            std::path::Component::Normal(p) => comps.push(p.to_os_string()),
        }
    }
    if comps.is_empty() {
        PathBuf::from(".")
    } else {
        comps.into_iter().collect()
    }
}

#[cfg(unix)]
fn relative_path(from: &Path, to: &Path) -> PathBuf {
    let from = normalize_path(from);
    let to = normalize_path(to);
    if from == to {
        return PathBuf::from(".");
    }
    let from_comps: Vec<_> = from
        .components()
        .map(|c| c.as_os_str().to_os_string())
        .collect();
    let to_comps: Vec<_> = to
        .components()
        .map(|c| c.as_os_str().to_os_string())
        .collect();
    let mut i = 0;
    while i < from_comps.len() && i < to_comps.len() && from_comps[i] == to_comps[i] {
        i += 1;
    }
    let mut result = PathBuf::new();
    for _ in i..from_comps.len() {
        result.push("..");
    }
    for comp in &to_comps[i..] {
        result.push(comp);
    }
    if result.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        result
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InstallMode {
    User,
    Global,
}

impl InstallMode {
    pub fn detect() -> Self {
        let prefix = homebrew_prefix();

        let cellar = prefix.join("Cellar");
        if (cellar.exists() || prefix.exists()) && is_writable(&prefix) {
            return InstallMode::Global;
        }

        InstallMode::User
    }

    pub fn from_flags(user: bool, global: bool) -> Result<Option<Self>> {
        match (user, global) {
            (true, true) => Err(WaxError::InstallError(
                "Cannot specify both --user and --global".to_string(),
            )),
            (true, false) => Ok(Some(InstallMode::User)),
            (false, true) => Ok(Some(InstallMode::Global)),
            (false, false) => Ok(None),
        }
    }

    pub fn validate(&self) -> Result<()> {
        if *self == InstallMode::Global {
            let prefix = homebrew_prefix();
            if !is_writable(&prefix) {
                return Err(WaxError::InstallError(format!(
                    "Cannot write to {}. This usually means:\n  \
                     - You don't have permission (try: sudo wax install or wax install --user)\n  \
                     - The directory doesn't exist (Homebrew may not be installed)\n\n  \
                     For per-user installation: wax install --user",
                    prefix.display()
                )));
            }
        }
        Ok(())
    }

    pub fn prefix(&self) -> Result<PathBuf> {
        match self {
            InstallMode::User => Ok(dirs::home_dir()?.join(".local").join("wax")),
            InstallMode::Global => Ok(homebrew_prefix()),
        }
    }

    pub fn cellar_path(&self) -> Result<PathBuf> {
        Ok(self.prefix()?.join("Cellar"))
    }
}

pub fn is_writable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use nix::unistd::{getgid, getuid};
        use std::os::unix::fs::MetadataExt;
        if let Ok(metadata) = std::fs::metadata(path) {
            let mode = metadata.mode();
            let uid = getuid();

            if uid.is_root() {
                return true;
            }

            let uid_raw = uid.as_raw();

            // Owner write
            if metadata.uid() == uid_raw {
                return mode & 0o200 != 0;
            }

            // Check primary and supplementary groups
            if mode & 0o020 != 0 {
                let file_gid = metadata.gid();
                let primary_gid = getgid().as_raw();
                if file_gid == primary_gid {
                    return true;
                }
                // Check supplementary groups using libc (nix getgroups is not available on macOS).
                // SAFETY: getgroups with a zero-length buffer and null pointer is a valid probe.
                let ngroups = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
                if ngroups > 0 {
                    let mut groups = vec![0u32; ngroups as usize];
                    // SAFETY: groups vector is correctly sized and its pointer is valid for writes.
                    let n = unsafe { libc::getgroups(ngroups, groups.as_mut_ptr()) };
                    if n > 0 && groups[..n as usize].contains(&file_gid) {
                        return true;
                    }
                }
            }

            // Other write
            return mode & 0o002 != 0;
        }
    }

    // Fallback: actually try to create a file (also used on non-unix)
    let test_file = path.join(".wax_write_test");
    let result = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&test_file);

    if result.is_ok() {
        let _ = std::fs::remove_file(&test_file);
        true
    } else {
        false
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledPackage {
    pub name: String,
    pub version: String,
    pub platform: String,
    pub install_date: i64,
    #[serde(default = "default_install_mode")]
    pub install_mode: InstallMode,
    #[serde(default)]
    pub from_source: bool,
    #[serde(default)]
    pub bottle_rebuild: u32,
    #[serde(default)]
    pub bottle_sha256: Option<String>,
    #[serde(default)]
    pub pinned: bool,
}

fn default_install_mode() -> InstallMode {
    InstallMode::Global
}

static STATE_MUTEX: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();

pub fn state_lock() -> &'static tokio::sync::Mutex<()> {
    STATE_MUTEX.get_or_init(|| tokio::sync::Mutex::new(()))
}

#[derive(Debug, Clone)]
pub struct InstallState {
    state_path: PathBuf,
}

impl InstallState {
    pub fn new() -> Result<Self> {
        let state_path = dirs::wax_dir()?.join("installed.json");
        Ok(Self { state_path })
    }

    pub async fn load(&self) -> Result<HashMap<String, InstalledPackage>> {
        match fs::read_to_string(&self.state_path).await {
            Ok(json) => Ok(serde_json::from_str(&json)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn save(&self, packages: &HashMap<String, InstalledPackage>) -> Result<()> {
        let parent = self
            .state_path
            .parent()
            .ok_or_else(|| WaxError::CacheError("Cannot determine parent directory".into()))?;
        fs::create_dir_all(parent).await?;

        let json = serde_json::to_string_pretty(packages)?;
        let tmp_path = self.state_path.with_extension("json.tmp");
        fs::write(&tmp_path, json).await?;
        fs::rename(&tmp_path, &self.state_path).await?;
        Ok(())
    }

    pub async fn add(&self, package: InstalledPackage) -> Result<()> {
        let _guard = state_lock().lock().await;
        let mut packages = self.load().await?;
        packages.insert(package.name.clone(), package);
        self.save(&packages).await?;
        Ok(())
    }

    pub async fn remove(&self, name: &str) -> Result<()> {
        let _guard = state_lock().lock().await;
        let mut packages = self.load().await?;
        packages.remove(name);
        self.save(&packages).await?;
        Ok(())
    }

    pub async fn set_pinned(&self, name: &str, pinned: bool) -> Result<()> {
        let _guard = state_lock().lock().await;
        let mut packages = self.load().await?;
        if let Some(pkg) = packages.get_mut(name) {
            pkg.pinned = pinned;
            self.save(&packages).await?;
        }
        Ok(())
    }

    pub async fn load_formulae_from_cache(&self) -> Result<Vec<crate::api::Formula>> {
        let cache = crate::cache::Cache::new()?;
        cache.load_all_formulae().await
    }

    fn detect_install_mode(&self, cellar: &Path) -> InstallMode {
        if cellar.starts_with("/opt/homebrew") || cellar.starts_with("/usr/local") {
            InstallMode::Global
        } else {
            InstallMode::User
        }
    }

    pub async fn sync_from_cellar(&self) -> Result<()> {
        let packages = self.cellar_snapshot().await?;
        self.save(&packages).await
    }

    pub async fn cellar_snapshot(&self) -> Result<HashMap<String, InstalledPackage>> {
        let mut packages = self.load().await?;
        let mut found_packages = std::collections::HashSet::new();

        let os = std::env::consts::OS;
        let arch = std::env::consts::ARCH;

        let mut candidates = if let Some(prefix_str) =
            run_command_with_timeout(SafeCommand::Brew, &["--prefix"], 2)
        {
            vec![PathBuf::from(prefix_str.trim())]
        } else {
            match os {
                "macos" => match arch {
                    "aarch64" => vec![PathBuf::from("/opt/homebrew")],
                    _ => vec![PathBuf::from("/usr/local")],
                },
                "linux" => vec![PathBuf::from("/home/linuxbrew/.linuxbrew")],
                _ => vec![PathBuf::from("/usr/local")],
            }
        };

        // De-duplicate candidates
        let mut seen_paths = std::collections::HashSet::new();
        candidates.retain(|p| seen_paths.insert(p.clone()));

        for path in candidates {
            let cellar = path.join("Cellar");
            if cellar.exists() {
                self.scan_cellar_and_update(&cellar, &mut packages, &mut found_packages)
                    .await?;
            }
        }

        if let Ok(home) = dirs::home_dir() {
            let wax_user_cellar = home.join(".local/wax/Cellar");
            if wax_user_cellar.exists() {
                self.scan_cellar_and_update(&wax_user_cellar, &mut packages, &mut found_packages)
                    .await?;
            }
        }

        packages.retain(|name, _| found_packages.contains(name));
        Ok(packages)
    }

    async fn scan_cellar_and_update(
        &self,
        cellar: &Path,
        packages: &mut HashMap<String, InstalledPackage>,
        found_packages: &mut std::collections::HashSet<String>,
    ) -> Result<()> {
        let mut entries = tokio::fs::read_dir(cellar).await?;

        while let Some(entry) = entries.next_entry().await? {
            if entry.file_type().await?.is_dir() {
                let package_name = entry.file_name().to_string_lossy().to_string();

                let mut versions = Vec::new();
                let mut version_entries = tokio::fs::read_dir(entry.path()).await?;
                while let Some(version_entry) = version_entries.next_entry().await? {
                    if version_entry.file_type().await?.is_dir() {
                        versions.push(version_entry.file_name().to_string_lossy().to_string());
                    }
                }

                if !versions.is_empty() {
                    sort_versions(&mut versions);
                    let Some(version) = versions.last().cloned() else {
                        continue;
                    };

                    found_packages.insert(package_name.clone());
                    if let Some(existing) = packages.get_mut(&package_name) {
                        existing.version = version;
                        existing.install_mode = self.detect_install_mode(cellar);
                    } else {
                        packages.insert(
                            package_name.clone(),
                            InstalledPackage {
                                name: package_name,
                                version,
                                platform: detect_platform(),
                                install_date: 0,
                                install_mode: self.detect_install_mode(cellar),
                                from_source: false,
                                bottle_rebuild: 0,
                                bottle_sha256: None,
                                pinned: false,
                            },
                        );
                    }
                }
            }
        }

        Ok(())
    }
}

#[instrument(skip(cellar_path))]
pub async fn create_symlinks(
    formula_name: &str,
    version: &str,
    cellar_path: &Path,
    dry_run: bool,
    install_mode: InstallMode,
) -> Result<Vec<PathBuf>> {
    debug!(
        "Creating symlinks for {} {} (dry_run={}, mode={:?})",
        formula_name, version, dry_run, install_mode
    );

    let formula_path = cellar_path.join(formula_name).join(version);
    if !formula_path.exists() {
        return Err(WaxError::InstallError(format!(
            "Formula path does not exist: {}",
            formula_path.display()
        )));
    }
    let formula_path = dunce::canonicalize(&formula_path).unwrap_or(formula_path);

    let prefix = install_mode.prefix()?;

    #[cfg(unix)]
    check_executable_conflicts(&formula_path, &prefix).await?;

    let mut created_links = Vec::new();

    let link_dirs = vec![
        ("bin", prefix.join("bin")),
        ("lib", prefix.join("lib")),
        ("include", prefix.join("include")),
        ("share", prefix.join("share")),
        ("etc", prefix.join("etc")),
        ("sbin", prefix.join("sbin")),
    ];

    for (subdir, target_dir) in link_dirs {
        let source_dir = formula_path.join(subdir);

        if !source_dir.exists() {
            continue;
        }

        if !dry_run {
            fs::create_dir_all(&target_dir)
                .await
                .or_else(|_| sudo::sudo_mkdir(&target_dir))?;
        }

        link_directory_recursive(
            &source_dir,
            &target_dir,
            &formula_path,
            dry_run,
            &mut created_links,
        )
        .await?;
    }

    if let Some(opt_link) = link_opt(formula_name, &formula_path, &prefix, dry_run).await? {
        created_links.push(opt_link);
    }

    debug!("Created {} symlinks", created_links.len());
    Ok(created_links)
}

#[cfg(unix)]
async fn check_executable_conflicts(formula: &Path, prefix: &Path) -> Result<()> {
    let rack = formula
        .parent()
        .ok_or_else(|| WaxError::InstallError("Formula has no package directory".into()))?;
    let mut pending = vec![
        (formula.join("bin"), prefix.join("bin")),
        (formula.join("sbin"), prefix.join("sbin")),
    ];
    while let Some((source, destination)) = pending.pop() {
        let mut entries = match fs::read_dir(&source).await {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        while let Some(entry) = entries.next_entry().await? {
            let target = destination.join(entry.file_name());
            let directory = entry.file_type().await?.is_dir();
            match fs::symlink_metadata(&target).await {
                Ok(meta) if directory && meta.is_dir() => {
                    pending.push((entry.path(), target));
                }
                Ok(meta) if meta.is_symlink() => {
                    let raw = fs::read_link(&target).await?;
                    let resolved = fs::canonicalize(&target)
                        .await
                        .unwrap_or_else(|_| normalize_path(&destination.join(raw)));
                    if !resolved.starts_with(rack) {
                        return Err(WaxError::InstallError(format!(
                            "Executable conflict at {}; inspect it with wax provenance inspect before explicitly selecting an entrypoint",
                            target.display()
                        )));
                    }
                }
                Ok(_) => return Err(WaxError::InstallError(format!(
                    "Refusing to overwrite executable {}; preserve its original manager and use wax provenance replace on a separate user shim",
                    target.display()
                ))),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if directory { pending.push((entry.path(), target)); }
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(())
}

pub async fn create_opt_link(
    formula_name: &str,
    version: &str,
    cellar_path: &Path,
    install_mode: InstallMode,
) -> Result<Option<PathBuf>> {
    let formula_path = cellar_path.join(formula_name).join(version);
    let formula_path = dunce::canonicalize(&formula_path).unwrap_or(formula_path);
    link_opt(formula_name, &formula_path, &install_mode.prefix()?, false).await
}

#[cfg_attr(not(unix), allow(unused_variables))]
async fn link_opt(
    formula_name: &str,
    formula_path: &Path,
    prefix: &Path,
    dry_run: bool,
) -> Result<Option<PathBuf>> {
    if dry_run {
        return Ok(None);
    }
    let opt_dir = prefix.join("opt");
    fs::create_dir_all(&opt_dir)
        .await
        .or_else(|_| sudo::sudo_mkdir(&opt_dir))?;
    let opt_link = opt_dir.join(formula_name);
    if opt_link.symlink_metadata().is_ok() {
        if opt_link.is_dir() && !opt_link.is_symlink() {
            fs::remove_dir_all(&opt_link)
                .await
                .or_else(|_| sudo::sudo_remove(&opt_link).map(|_| ()))?;
        } else {
            fs::remove_file(&opt_link)
                .await
                .or_else(|_| sudo::sudo_remove(&opt_link).map(|_| ()))?;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link_target = relative_path(&opt_dir, formula_path);
        symlink(&link_target, &opt_link)
            .or_else(|_| sudo::sudo_symlink(&link_target, &opt_link).map(|_| ()))?;
    }
    Ok(Some(opt_link))
}

fn link_directory_recursive<'a>(
    source_dir: &'a Path,
    target_dir: &'a Path,
    formula_base: &'a Path,
    dry_run: bool,
    created_links: &'a mut Vec<PathBuf>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        let mut entries = fs::read_dir(source_dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let file_name = entry.file_name();
            let source_path = entry.path();
            let target_path = target_dir.join(&file_name);
            let source_meta = fs::symlink_metadata(&source_path).await?;

            // Safety check: ensure source is actually inside the formula path
            if !source_path.starts_with(formula_base) {
                debug!(
                    "Skipping symlink for path outside formula: {:?}",
                    source_path
                );
                continue;
            }

            if source_meta.is_dir() {
                if let Ok(target_meta) = fs::symlink_metadata(&target_path).await {
                    if target_meta.is_dir() && !target_meta.is_symlink() {
                        link_directory_recursive(
                            &source_path,
                            &target_path,
                            formula_base,
                            dry_run,
                            created_links,
                        )
                        .await?;
                        continue;
                    }
                    if !dry_run {
                        debug!("Removing existing symlink/file at {:?}", target_path);
                        fs::remove_file(&target_path)
                            .await
                            .or_else(|_| sudo::sudo_remove(&target_path).map(|_| ()))?;
                    }
                }
                if !dry_run {
                    fs::create_dir(&target_path)
                        .await
                        .or_else(|_| sudo::sudo_mkdir(&target_path))?;
                }
                link_directory_recursive(
                    &source_path,
                    &target_path,
                    formula_base,
                    dry_run,
                    created_links,
                )
                .await?;
            } else {
                if fs::symlink_metadata(&target_path).await.is_ok() {
                    if !dry_run {
                        debug!("Removing existing symlink/file at {:?}", target_path);
                        fs::remove_file(&target_path)
                            .await
                            .or_else(|_| sudo::sudo_remove(&target_path).map(|_| ()))?;
                    } else {
                        debug!("Symlink target already exists: {:?}", target_path);
                        continue;
                    }
                }

                if !dry_run {
                    #[cfg(unix)]
                    {
                        let link_target =
                            relative_path(target_path.parent().unwrap(), &source_path);
                        use std::os::unix::fs::symlink;
                        symlink(&link_target, &target_path).or_else(|_| {
                            sudo::sudo_symlink(&link_target, &target_path).map(|_| ())
                        })?;
                    }
                    #[cfg(not(unix))]
                    {
                        return Err(WaxError::PlatformNotSupported(
                            "Symlinks not supported on this platform".to_string(),
                        ));
                    }
                }
                created_links.push(target_path);
            }
        }
        Ok(())
    })
}

#[instrument(skip(cellar_path))]
pub async fn remove_symlinks(
    formula_name: &str,
    version: &str,
    cellar_path: &Path,
    dry_run: bool,
    install_mode: InstallMode,
) -> Result<Vec<PathBuf>> {
    debug!(
        "Removing symlinks for {} {} (dry_run={}, mode={:?})",
        formula_name, version, dry_run, install_mode
    );

    let formula_path = cellar_path.join(formula_name).join(version);
    let formula_path = dunce::canonicalize(&formula_path).unwrap_or(formula_path);
    let prefix = install_mode.prefix()?;

    let mut removed_links = Vec::new();

    let link_dirs = vec![
        ("bin", prefix.join("bin")),
        ("lib", prefix.join("lib")),
        ("include", prefix.join("include")),
        ("share", prefix.join("share")),
        ("etc", prefix.join("etc")),
        ("sbin", prefix.join("sbin")),
    ];

    for (subdir, target_dir) in link_dirs {
        let source_dir = formula_path.join(subdir);

        unlink_directory_recursive(
            &source_dir,
            &target_dir,
            &target_dir,
            &formula_path,
            &prefix,
            dry_run,
            &mut removed_links,
        )
        .await?;
    }

    #[cfg(unix)]
    {
        let opt_link = prefix.join("opt").join(formula_name);
        if let Ok(metadata) = fs::symlink_metadata(&opt_link).await {
            if metadata.is_symlink() {
                if let Ok(link_target) = fs::read_link(&opt_link).await {
                    let resolved = if link_target.is_absolute() {
                        normalize_path(&link_target)
                    } else {
                        normalize_path(&opt_link.parent().unwrap().join(&link_target))
                    };
                    if resolved.starts_with(&formula_path) {
                        if !dry_run {
                            fs::remove_file(&opt_link)
                                .await
                                .or_else(|_| sudo::sudo_remove(&opt_link).map(|_| ()))?;
                        }
                        removed_links.push(opt_link);
                    }
                }
            }
        }
    }

    debug!("Removed {} symlinks", removed_links.len());
    Ok(removed_links)
}

#[cfg(unix)]
async fn is_dir_empty(path: &Path) -> bool {
    let mut entries = match fs::read_dir(path).await {
        Ok(e) => e,
        Err(_) => return false,
    };
    matches!(entries.next_entry().await, Ok(None))
}

fn unlink_directory_recursive<'a>(
    source_dir: &'a Path,
    target_dir: &'a Path,
    top_target_dir: &'a Path,
    formula_path: &'a Path,
    prefix: &'a Path,
    dry_run: bool,
    removed_links: &'a mut Vec<PathBuf>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        #[cfg(not(unix))]
        {
            let _ = (
                source_dir,
                target_dir,
                top_target_dir,
                formula_path,
                prefix,
                dry_run,
                removed_links,
            );
        }

        #[cfg(not(unix))]
        return Ok(());

        #[cfg(unix)]
        {
            let mut entries = match fs::read_dir(source_dir).await {
                Ok(e) => e,
                Err(_) => return Ok(()),
            };

            while let Some(entry) = entries.next_entry().await? {
                let file_name = entry.file_name();
                let source_path = entry.path();
                let target_path = target_dir.join(&file_name);
                let source_meta = fs::symlink_metadata(&source_path).await?;

                let target_meta = match fs::symlink_metadata(&target_path).await {
                    Ok(m) => m,
                    Err(_) => continue,
                };

                if target_meta.is_symlink() {
                    if let Ok(link_target) = fs::read_link(&target_path).await {
                        let resolved = if link_target.is_absolute() {
                            normalize_path(&link_target)
                        } else {
                            normalize_path(&target_path.parent().unwrap().join(&link_target))
                        };
                        if resolved.starts_with(formula_path) {
                            if !dry_run {
                                fs::remove_file(&target_path)
                                    .await
                                    .or_else(|_| sudo::sudo_remove(&target_path).map(|_| ()))?;
                            }
                            removed_links.push(target_path);
                        }
                    }
                } else if target_meta.is_dir() && source_meta.is_dir() {
                    unlink_directory_recursive(
                        &source_path,
                        &target_path,
                        top_target_dir,
                        formula_path,
                        prefix,
                        dry_run,
                        removed_links,
                    )
                    .await?;
                }
            }

            if !dry_run
                && target_dir != top_target_dir
                && target_dir.starts_with(prefix)
                && is_dir_empty(target_dir).await
            {
                fs::remove_dir(target_dir)
                    .await
                    .or_else(|_| sudo::sudo_remove(target_dir).map(|_| ()))?;
            }

            Ok(())
        }
    })
}

#[cfg(test)]
pub(crate) static HOME_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) struct TestHome {
    _dir: tempfile::TempDir,
    path: PathBuf,
    previous: Option<std::ffi::OsString>,
    _guard: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl TestHome {
    pub(crate) fn new() -> Self {
        let guard = HOME_MUTEX.lock().unwrap();
        let previous = std::env::var_os("HOME");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap();
        std::env::set_var("HOME", &path);
        Self {
            _dir: dir,
            path,
            previous,
            _guard: guard,
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
impl Drop for TestHome {
    fn drop(&mut self) {
        match &self.previous {
            Some(home) => std::env::set_var("HOME", home),
            None => std::env::remove_var("HOME"),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::{create_symlinks, remove_symlinks, InstallMode, TestHome};
    use std::path::{Path, PathBuf};
    use tokio::fs;

    async fn setup_prefix() -> (TestHome, PathBuf, PathBuf) {
        let dir = TestHome::new();
        let prefix = dir.path().join(".local").join("wax");
        let cellar = prefix.join("Cellar");
        (dir, prefix, cellar)
    }

    async fn write_formula_files(cellar: &Path, name: &str, version: &str, files: &[&str]) {
        let formula = cellar.join(name).join(version);
        for f in files {
            let p = formula.join(f);
            fs::create_dir_all(p.parent().unwrap()).await.unwrap();
            fs::write(&p, b"x").await.unwrap();
        }
    }

    #[tokio::test(flavor = "current_thread")]
    #[allow(clippy::await_holding_lock)]
    async fn multiple_formulae_share_man_and_bin() {
        let (_dir, prefix, cellar) = setup_prefix().await;
        write_formula_files(&cellar, "a", "1.0", &["bin/a", "share/man/man1/a.1"]).await;
        write_formula_files(&cellar, "b", "1.0", &["bin/b", "share/man/man1/b.1"]).await;
        create_symlinks("a", "1.0", &cellar, false, InstallMode::User)
            .await
            .unwrap();
        create_symlinks("b", "1.0", &cellar, false, InstallMode::User)
            .await
            .unwrap();

        assert!(prefix.join("bin/a").is_symlink());
        assert!(prefix.join("bin/b").is_symlink());
        assert!(prefix.join("share/man/man1/a.1").is_symlink());
        assert!(prefix.join("share/man/man1/b.1").is_symlink());
    }

    #[tokio::test(flavor = "current_thread")]
    #[allow(clippy::await_holding_lock)]
    async fn symlinks_are_relative() {
        let (_dir, prefix, cellar) = setup_prefix().await;
        write_formula_files(&cellar, "foo", "1.0", &["bin/foo", "share/man/man1/foo.1"]).await;
        let created = create_symlinks("foo", "1.0", &cellar, false, InstallMode::User)
            .await
            .unwrap();

        for link in &created {
            let target = fs::read_link(link).await.unwrap();
            assert!(
                !target.is_absolute(),
                "symlink {} should be relative",
                link.display()
            );
        }

        let opt_link = prefix.join("opt").join("foo");
        assert!(opt_link.is_symlink());
        let opt_target = fs::read_link(&opt_link).await.unwrap();
        assert!(!opt_target.is_absolute());
    }

    #[tokio::test(flavor = "current_thread")]
    #[allow(clippy::await_holding_lock)]
    async fn uninstall_prunes_empty_parent_dirs() {
        let (_dir, prefix, cellar) = setup_prefix().await;
        write_formula_files(&cellar, "a", "1.0", &["bin/a", "share/man/man1/a.1"]).await;
        write_formula_files(&cellar, "b", "1.0", &["bin/b", "share/man/man1/b.1"]).await;
        create_symlinks("a", "1.0", &cellar, false, InstallMode::User)
            .await
            .unwrap();
        create_symlinks("b", "1.0", &cellar, false, InstallMode::User)
            .await
            .unwrap();

        remove_symlinks("a", "1.0", &cellar, false, InstallMode::User)
            .await
            .unwrap();

        assert!(!prefix.join("bin/a").exists());
        assert!(prefix.join("bin/b").is_symlink());
        assert!(!prefix.join("share/man/man1/a.1").exists());
        assert!(prefix.join("share/man/man1/b.1").is_symlink());
        assert!(prefix.join("share/man/man1").is_dir());

        remove_symlinks("b", "1.0", &cellar, false, InstallMode::User)
            .await
            .unwrap();

        assert!(!prefix.join("bin/b").exists());
        assert!(!prefix.join("share/man/man1/b.1").exists());
        assert!(!prefix.join("share/man/man1").exists());
        assert!(!prefix.join("share/man").exists());
        assert!(prefix.join("share").is_dir());
        assert!(prefix.join("bin").is_dir());
    }
}
