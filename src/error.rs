use thiserror::Error;

#[derive(Error, Debug)]
pub enum WaxError {
    #[error("HTTP error: {0}")]
    HttpError(#[from] reqwest::Error),

    #[error("JSON error: {0}")]
    JsonError(#[from] serde_json::Error),

    #[error("IO error: {0}")]
    IoError(#[from] std::io::Error),

    #[error("Formula not found: {0}")]
    FormulaNotFound(String),

    #[error("Cask not found: {0}")]
    CaskNotFound(String),

    #[error("Cache error: {0}")]
    CacheError(String),

    #[error("Checksum mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },

    #[error("Bottle not available for platform: {0}")]
    BottleNotAvailable(String),

    #[error("Dependency cycle detected: {0}")]
    DependencyCycle(String),

    #[error("Installation failed: {0}")]
    InstallError(String),

    #[error("Package not installed: {0}")]
    NotInstalled(String),

    #[error("Lockfile error: {0}")]
    LockfileError(String),

    #[error("Invalid input: {0}")]
    InvalidInput(String),

    #[allow(dead_code)]
    #[error("Operation not supported on this platform: {0}")]
    PlatformNotSupported(String),

    #[error("Parse error: {0}")]
    ParseError(String),

    #[error("Build error: {0}")]
    BuildError(String),

    #[error("Tap error: {0}")]
    TapError(String),

    #[error("Self-update error: {0}")]
    SelfUpdateError(String),

    #[cfg(target_os = "linux")]
    #[error("Service error: {0}")]
    ServiceError(String),

    #[error("Version not found: {0}")]
    VersionNotFound(String),

    #[error("TOML error: {0}")]
    TomlError(#[from] toml::de::Error),

    #[error("{0} open security advisories")]
    VulnerabilitiesFound(usize),

    #[error("operation interrupted")]
    Interrupted,
}

pub type Result<T> = std::result::Result<T, WaxError>;

/// Validate that a package/formula name doesn't contain path traversal or injection characters.
/// Allows alphanumeric, hyphens, underscores, periods, plus signs, and `@` (for versioned names).
/// Also allows forward slashes for tap-qualified names (e.g., `user/repo/formula`), but only in
/// well-formed, relative-style paths (no leading/trailing '/', empty segments, or '.' segments).
pub fn validate_package_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(WaxError::InvalidInput(
            "Package name cannot be empty".to_string(),
        ));
    }
    if name.starts_with('/') || name.ends_with('/') {
        return Err(WaxError::InvalidInput(format!(
            "Package name must not start or end with '/': {}",
            name
        )));
    }
    for segment in name.split('/') {
        if segment.is_empty() {
            return Err(WaxError::InvalidInput(format!(
                "Package name contains empty path segment: {}",
                name
            )));
        }
        if segment == "." || segment == ".." {
            return Err(WaxError::InvalidInput(format!(
                "Package name contains invalid path segment '{}': {}",
                segment, name
            )));
        }
    }
    if name.contains("..") {
        return Err(WaxError::InvalidInput(format!(
            "Package name contains path traversal: {}",
            name
        )));
    }
    if !name
        .chars()
        .all(|c| c.is_alphanumeric() || "-_.+@/".contains(c))
    {
        return Err(WaxError::InvalidInput(format!(
            "Package name contains invalid characters: {}",
            name
        )));
    }
    Ok(())
}

/// Reject version strings that could escape the install root via path join.
/// Versions are parsed from third-party tap formulae/casks and Scoop manifests,
/// so they are attacker-controlled strings.
pub fn validate_version(version: &str) -> Result<()> {
    if version.is_empty()
        || version == "."
        || version == ".."
        || version.contains(['/', '\\', '\0'])
        || version.starts_with('-')
        || version.chars().any(|c| c.is_control())
    {
        return Err(WaxError::InvalidInput(format!(
            "invalid version string: {:?}",
            version
        )));
    }
    Ok(())
}

/// Reject HEAD URLs that could inject git options or commands.
/// The URL is regex-extracted from a tap formula, so it is attacker-controlled.
pub fn validate_head_url(url: &str) -> Result<()> {
    let valid_scheme = url.starts_with("https://")
        || url.starts_with("http://")
        || url.starts_with("git://")
        || url.starts_with("ssh://")
        || url.starts_with("git@");
    if !valid_scheme
        || url.starts_with('-')
        || url.contains(['\0', '\n', '\r', ' '])
        || url.chars().any(|c| c.is_control())
    {
        return Err(WaxError::InvalidInput(format!(
            "invalid HEAD URL: {:?}",
            url
        )));
    }
    Ok(())
}

#[cfg(any(target_os = "windows", test))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub const BREW_UNAVAILABLE_MSG: &str =
    "Homebrew formulae and casks are not supported on Windows; use scoop/, winget/, or choco/ prefixes";

#[cfg(any(target_os = "windows", test))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn homebrew_unavailable() -> WaxError {
    WaxError::PlatformNotSupported(BREW_UNAVAILABLE_MSG.into())
}

#[cfg(target_os = "windows")]
pub fn reject_homebrew_cli(command: &str) -> Result<()> {
    Err(WaxError::PlatformNotSupported(format!(
        "'wax {command}' is not available on Windows. {BREW_UNAVAILABLE_MSG}"
    )))
}

#[cfg(any(target_os = "windows", test))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn reject_brew_ecosystem(force: Option<crate::package_spec::Ecosystem>) -> Result<()> {
    if force == Some(crate::package_spec::Ecosystem::Brew) {
        return Err(homebrew_unavailable());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_version() {
        assert!(validate_version("1.2.3").is_ok());
        assert!(validate_version("latest").is_ok());
        assert!(validate_version("2.4.4,1055").is_ok());
        assert!(validate_version("").is_err());
        assert!(validate_version("..").is_err());
        assert!(validate_version("../..").is_err());
        assert!(validate_version("a/b").is_err());
        assert!(validate_version("a\\b").is_err());
        assert!(validate_version("-x").is_err());
        assert!(validate_version("a\0b").is_err());
    }

    #[test]
    fn test_validate_head_url() {
        assert!(validate_head_url("https://github.com/u/r.git").is_ok());
        assert!(validate_head_url("git@github.com:u/r.git").is_ok());
        assert!(validate_head_url("ssh://git@github.com/u/r.git").is_ok());
        assert!(validate_head_url("-upload-pack=sh -c 'id'").is_err());
        assert!(validate_head_url("../../local/path").is_err());
        assert!(validate_head_url("https://x y").is_err());
    }

    #[test]
    fn test_validate_package_name_valid() {
        assert!(validate_package_name("foo").is_ok());
        assert!(validate_package_name("foo-bar").is_ok());
        assert!(validate_package_name("foo_bar").is_ok());
        assert!(validate_package_name("foo.bar").is_ok());
        assert!(validate_package_name("foo+bar").is_ok());
        assert!(validate_package_name("foo@1.0").is_ok());
        assert!(validate_package_name("user/repo/formula").is_ok());
    }

    #[test]
    fn test_validate_package_name_empty() {
        let err = validate_package_name("").unwrap_err();
        match err {
            WaxError::InvalidInput(msg) => assert_eq!(msg, "Package name cannot be empty"),
            _ => panic!("Expected InvalidInput"),
        }
    }

    #[test]
    fn test_validate_package_name_invalid_slashes() {
        let err = validate_package_name("/foo").unwrap_err();
        match err {
            WaxError::InvalidInput(msg) => {
                assert_eq!(msg, "Package name must not start or end with '/': /foo")
            }
            _ => panic!("Expected InvalidInput"),
        }

        let err = validate_package_name("foo/").unwrap_err();
        match err {
            WaxError::InvalidInput(msg) => {
                assert_eq!(msg, "Package name must not start or end with '/': foo/")
            }
            _ => panic!("Expected InvalidInput"),
        }
    }

    #[test]
    fn test_validate_package_name_empty_segment() {
        let err = validate_package_name("foo//bar").unwrap_err();
        match err {
            WaxError::InvalidInput(msg) => {
                assert_eq!(msg, "Package name contains empty path segment: foo//bar")
            }
            _ => panic!("Expected InvalidInput"),
        }
    }

    #[test]
    fn test_validate_package_name_invalid_segment() {
        let err = validate_package_name("foo/./bar").unwrap_err();
        match err {
            WaxError::InvalidInput(msg) => assert_eq!(
                msg,
                "Package name contains invalid path segment '.': foo/./bar"
            ),
            _ => panic!("Expected InvalidInput"),
        }

        let err = validate_package_name("foo/../bar").unwrap_err();
        match err {
            WaxError::InvalidInput(msg) => assert_eq!(
                msg,
                "Package name contains invalid path segment '..': foo/../bar"
            ),
            _ => panic!("Expected InvalidInput"),
        }
    }

    #[test]
    fn test_validate_package_name_path_traversal() {
        let err = validate_package_name("foo..bar").unwrap_err();
        match err {
            WaxError::InvalidInput(msg) => {
                assert_eq!(msg, "Package name contains path traversal: foo..bar")
            }
            _ => panic!("Expected InvalidInput"),
        }
    }

    #[test]
    fn test_validate_package_name_invalid_chars() {
        let err = validate_package_name("foo:bar").unwrap_err();
        assert!(matches!(err, WaxError::InvalidInput(_)));

        let err = validate_package_name("foo\\bar").unwrap_err();
        assert!(matches!(err, WaxError::InvalidInput(_)));

        let err = validate_package_name("foo bar").unwrap_err();
        assert!(matches!(err, WaxError::InvalidInput(_)));
    }
}
