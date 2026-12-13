//! Integration tests for the `wax` CLI binary.
//!
//! These tests compile and run the real binary so they exercise the full
//! command dispatch path.  Network-dependent tests are gated behind the
//! `INTEGRATION` env var so they don't run in CI without connectivity.

use std::path::Path;
use std::process::Command;

fn wax() -> Command {
    // Use the debug binary built by `cargo test --test cli`.
    let bin = env!("CARGO_BIN_EXE_wax");
    Command::new(bin)
}

fn wax_with_home(home: &Path) -> Command {
    let mut cmd = wax();
    cmd.env("HOME", home);
    #[cfg(windows)]
    cmd.env("USERPROFILE", home);
    cmd
}

#[cfg(target_os = "macos")]
#[test]
fn cask_uninstall_requires_the_recorded_path_and_bundle_identity() {
    use std::fs;
    let home = tempfile::tempdir().unwrap();
    let canonical_home = home.path().canonicalize().unwrap();
    let root = canonical_home.as_path();
    let cache = root.join(".wax/cache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("casks.json"), "[]").unwrap();
    let state = root.join(".wax/installed_casks.json");
    let token = "wax-fixture-paper-desktop";
    let recorded = root.join("Custom/Paper.app");
    let neighbor = root.join("Applications/Paper.app");
    let bundle = |p: &Path, id: &str| {
        fs::create_dir_all(p.join("Contents")).unwrap();
        fs::write(p.join("Contents/Info.plist"), format!("<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>{id}</string></dict></plist>")).unwrap();
    };
    let receipt = serde_json::json!({(token): {"name":token,"version":"1","install_date":0,"artifact_type":"dmg","app_name":"Paper.app","apps":[{"path":recorded,"identifier":"test.paper"}]}});
    let reset = || fs::write(&state, receipt.to_string()).unwrap();
    let remove = || {
        wax_with_home(root)
            .env("WAX_CACHE_DIR", &cache)
            .env("WAX_APPDIR", neighbor.parent().unwrap())
            .args(["uninstall", "--cask", token])
            .output()
            .unwrap()
    };
    reset();
    bundle(&neighbor, "test.paper");
    bundle(&recorded, "other.paper");
    let result = remove();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("identity changed"));
    assert!(recorded.is_dir() && neighbor.is_dir());
    let renamed = root.join("Custom/Renamed.app");
    bundle(&recorded, "test.paper");
    fs::rename(&recorded, &renamed).unwrap();
    assert!(remove().status.success());
    assert!(renamed.is_dir() && neighbor.is_dir());
    reset();
    bundle(&recorded, "test.paper");
    let mut ambiguous = receipt.clone();
    ambiguous["wax-fixture-paper-beta"] = receipt[token].clone();
    fs::write(&state, ambiguous.to_string()).unwrap();
    let result = remove();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("Multiple casks claim"));
    assert!(recorded.is_dir());
    let mut legacy = receipt.clone();
    legacy[token].as_object_mut().unwrap().remove("apps");
    legacy[token]["installed_paths"] = serde_json::json!([recorded]);
    fs::write(&state, legacy.to_string()).unwrap();
    assert!(!remove().status.success());
    assert!(recorded.is_dir());
    reset();
    assert!(remove().status.success());
    assert!(!recorded.exists());
    assert!(renamed.is_dir() && neighbor.is_dir());
}

#[cfg(target_os = "macos")]
mod cask_receipt_regressions {
    use super::*;
    use serde_json::{json, Value};
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::process::Output;

    const TOKEN: &str = "wax-fixture-receipts";

    struct Fixture {
        _home: tempfile::TempDir,
        root: PathBuf,
        app: PathBuf,
        state: PathBuf,
        receipts: Value,
    }

    impl Fixture {
        fn new() -> Self {
            let home = tempfile::tempdir().unwrap();
            let root = home.path().canonicalize().unwrap();
            fs::create_dir_all(root.join(".wax/cache")).unwrap();
            fs::write(root.join(".wax/cache/casks.json"), "[]").unwrap();
            let app = root.join("Custom/Recorded.app");
            Self::bundle(&app);
            Self {
                state: root.join(".wax/installed_casks.json"),
                receipts: json!({(TOKEN): {
                    "name": TOKEN, "version": "1", "install_date": 0,
                    "artifact_type": "dmg", "app_name": "Recorded.app",
                    "binary_paths": null, "installed_paths": [],
                    "apps": [{"path": app, "identifier": "test.recorded"}]
                }}),
                _home: home,
                root,
                app,
            }
        }

        fn bundle(path: &Path) {
            fs::create_dir_all(path.join("Contents")).unwrap();
            fs::write(path.join("Contents/Info.plist"), "<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>test.recorded</string></dict></plist>").unwrap();
            fs::write(path.join("Contents/payload"), b"keep this payload").unwrap();
        }

        fn remove(&self, args: &[&str]) -> Output {
            fs::write(&self.state, self.receipts.to_string()).unwrap();
            wax_with_home(&self.root)
                .current_dir(&self.root)
                .env("WAX_CACHE_DIR", self.root.join(".wax/cache"))
                .args(["uninstall", "--cask", TOKEN])
                .args(args)
                .output()
                .unwrap()
        }

        fn assert_receipt_retained(&self) {
            let after: Value = serde_json::from_slice(&fs::read(&self.state).unwrap()).unwrap();
            assert_eq!(after[TOKEN], self.receipts[TOKEN]);
        }
    }

    #[test]
    fn unsafe_app_receipts_preserve_bundles_and_ownership() {
        for case in [
            "symlink",
            "ancestor-symlink",
            "missing-id",
            "relative",
            "extension",
        ] {
            let mut f = Fixture::new();
            let path = match case {
                "symlink" => {
                    let link = f.root.join("Alias.app");
                    symlink(&f.app, &link).unwrap();
                    link
                }
                "ancestor-symlink" => {
                    let link = f.root.join("Alias");
                    symlink(f.app.parent().unwrap(), &link).unwrap();
                    link.join("Recorded.app")
                }
                "missing-id" => {
                    fs::write(
                        f.app.join("Contents/Info.plist"),
                        "<plist version=\"1.0\"><dict/></plist>",
                    )
                    .unwrap();
                    f.app.clone()
                }
                "relative" => PathBuf::from("Custom/Recorded.app"),
                "extension" => {
                    let path = f.root.join("Custom/Recorded.bundle");
                    Fixture::bundle(&path);
                    path
                }
                _ => unreachable!(),
            };
            f.receipts[TOKEN]["apps"][0]["path"] = json!(path);
            let result = f.remove(&[]);
            assert!(!result.status.success(), "accepted {case}");
            assert!(
                String::from_utf8_lossy(&result.stderr).contains("identity changed"),
                "{case}: {:?}",
                result
            );
            assert_eq!(
                fs::read(f.app.join("Contents/payload")).unwrap(),
                b"keep this payload",
                "{case}"
            );
            assert!(f.root.join(&path).exists(), "removed {case}");
            f.assert_receipt_retained();
        }
    }

    #[test]
    fn all_app_receipts_are_checked_before_any_deletion() {
        let mut f = Fixture::new();
        let second = f.root.join("Custom/Second.app");
        Fixture::bundle(&second);
        f.receipts[TOKEN]["apps"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "path": second, "identifier": "test.expected-other-id"
            }));
        let auxiliary = f.root.join("auxiliary-file");
        fs::write(&auxiliary, b"do not delete before validation").unwrap();
        f.receipts[TOKEN]["installed_paths"] = json!([auxiliary]);
        let result = f.remove(&[]);
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("identity changed"));
        assert!(f.app.is_dir() && second.is_dir() && auxiliary.is_file());
        f.assert_receipt_retained();

        f.receipts[TOKEN]["apps"][1]["identifier"] = json!("test.recorded");
        let result = f.remove(&[]);
        assert!(result.status.success(), "{:?}", result);
        assert!(!f.app.exists() && !second.exists() && !auxiliary.exists());
    }

    #[test]
    fn case_aliased_claims_cannot_delete_another_casks_bundle() {
        for legacy in [false, true] {
            let mut f = Fixture::new();
            let alias = f.app.with_file_name("recorded.app");
            if !alias.exists() {
                eprintln!("case-alias scenario requires a case-insensitive volume");
                return;
            }
            let mut other = f.receipts[TOKEN].clone();
            other["name"] = json!("wax-fixture-other-owner");
            if legacy {
                other["apps"] = json!([]);
                other["installed_paths"] = json!([alias]);
            } else {
                other["apps"][0]["path"] = json!(alias);
            }
            f.receipts["wax-fixture-other-owner"] = other;
            let result = f.remove(&[]);
            assert!(
                !result.status.success(),
                "deleted shared bundle (legacy={legacy})"
            );
            assert!(String::from_utf8_lossy(&result.stderr).contains("Multiple casks claim"));
            assert_eq!(
                fs::read(f.app.join("Contents/payload")).unwrap(),
                b"keep this payload"
            );
            f.assert_receipt_retained();

            let separate = f.root.join("Other/Recorded.app");
            Fixture::bundle(&separate);
            if legacy {
                f.receipts["wax-fixture-other-owner"]["installed_paths"] = json!([separate]);
            } else {
                f.receipts["wax-fixture-other-owner"]["apps"][0]["path"] = json!(separate);
            }
            let result = f.remove(&[]);
            assert!(result.status.success(), "{:?}", result);
            assert!(!f.app.exists());
            assert_eq!(
                fs::read(separate.join("Contents/payload")).unwrap(),
                b"keep this payload"
            );
        }
    }

    #[test]
    fn dry_run_preserves_apps_auxiliary_files_and_receipt_contents() {
        let mut f = Fixture::new();
        let auxiliary = f.root.join("auxiliary-file");
        fs::write(&auxiliary, b"keep this file").unwrap();
        f.receipts[TOKEN]["installed_paths"] = json!([auxiliary]);
        let result = f.remove(&["--dry-run"]);
        assert!(result.status.success(), "{:?}", result);
        assert_eq!(
            fs::read(f.app.join("Contents/payload")).unwrap(),
            b"keep this payload"
        );
        assert_eq!(fs::read(auxiliary).unwrap(), b"keep this file");
        f.assert_receipt_retained();
    }

    #[test]
    fn legacy_binary_only_receipts_still_uninstall_without_touching_apps() {
        let mut f = Fixture::new();
        let binary = f.root.join("legacy-tool");
        fs::write(&binary, b"fixture binary").unwrap();
        let receipt = f.receipts[TOKEN].as_object_mut().unwrap();
        receipt.remove("apps");
        receipt.insert("app_name".into(), Value::Null);
        receipt.insert("artifact_type".into(), json!("binary"));
        receipt.insert("binary_paths".into(), json!([binary]));
        let result = f.remove(&[]);
        assert!(result.status.success(), "{:?}", result);
        assert!(!binary.exists());
        assert_eq!(
            fs::read(f.app.join("Contents/payload")).unwrap(),
            b"keep this payload"
        );
        let after: Value = serde_json::from_slice(&fs::read(&f.state).unwrap()).unwrap();
        assert!(after.get(TOKEN).is_none());
    }
}

#[cfg(windows)]
fn write_windows_manifest(home: &Path, ecosystem: &str, id: &str, version: &str) {
    let root = home.join(".local").join("wax");
    let staging = root
        .join(format!("{ecosystem}-apps"))
        .join(id)
        .join(version);
    std::fs::create_dir_all(&staging).unwrap();
    let manifest_dir = root.join("windows").join("manifests");
    std::fs::create_dir_all(&manifest_dir).unwrap();

    let ecosystem_enum = match ecosystem {
        "scoop" => "Scoop",
        "winget" => "Winget",
        "choco" => "Chocolatey",
        _ => panic!("unknown ecosystem {ecosystem}"),
    };
    let staging_json = staging.to_string_lossy().replace('\\', "/");
    let manifest = format!(
        r#"{{
  "ecosystem": "{ecosystem_enum}",
  "id": "{id}",
  "version": "{version}",
  "source": "https://example.invalid/{id}.zip",
  "staging_dir": "{staging_json}",
  "bin_links": [],
  "files": [],
  "install_kind": "Portable",
  "installed_at": 0
}}"#
    );
    let safe_id: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect();
    std::fs::write(
        manifest_dir.join(format!("{ecosystem}-{safe_id}.json")),
        manifest,
    )
    .unwrap();
}

// ── basic smoke tests ────────────────────────────────────────────────────────

#[test]
fn version_flag_exits_zero() {
    let out = wax().arg("--version").output().expect("failed to run wax");
    assert!(out.status.success(), "exit code: {:?}", out.status.code());
}

#[test]
fn version_output_contains_version_string() {
    let out = wax().arg("--version").output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let combined = format!("{}{}", stdout, stderr);
    assert!(
        combined.contains("wax"),
        "expected 'wax' in output, got: {combined}"
    );
}

#[test]
fn help_flag_exits_zero() {
    let out = wax().arg("--help").output().unwrap();
    assert!(out.status.success());
}

#[test]
fn help_output_contains_subcommands() {
    let out = wax().arg("--help").output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    for cmd in &[
        "install",
        "search",
        "update",
        "self-update",
        "list",
        "info",
        "upgrade",
        "uninstall",
    ] {
        assert!(
            stdout.contains(cmd),
            "help output missing subcommand '{cmd}': {stdout}"
        );
    }
}

#[test]
fn subcommand_help_exits_zero() {
    for sub in &[
        "install",
        "search",
        "self-update",
        "info",
        "list",
        "upgrade",
        "uninstall",
        "tap",
        "vulns",
    ] {
        let out = wax().args([sub, "--help"]).output().unwrap();
        assert!(
            out.status.success(),
            "wax {sub} --help failed: {:?}",
            out.status.code()
        );
    }
}

#[test]
fn vulns_help_mentions_severity_and_json() {
    let out = wax().args(["vulns", "--help"]).output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("--severity"), "{stdout}");
    assert!(stdout.contains("--json"), "{stdout}");
    assert!(stdout.contains("critical"), "{stdout}");
}

#[test]
fn vulns_rejects_unknown_severity() {
    let out = wax()
        .args(["vulns", "--severity", "severe"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn upgrade_and_outdated_help_mention_vulnerable() {
    for sub in ["upgrade", "outdated"] {
        let out = wax().args([sub, "--help"]).output().unwrap();
        assert!(out.status.success());
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("--vulnerable"), "{sub}: {stdout}");
        assert!(stdout.contains("--severity"), "{sub}: {stdout}");
    }
}

#[test]
fn severity_requires_vulnerable_and_vulnerable_rejects_self() {
    for args in [
        &["upgrade", "--severity", "high"][..],
        &["outdated", "--severity", "high"][..],
        &["upgrade", "--vulnerable", "--self"][..],
        &["upgrade", "--vulnerable", "--system"][..],
    ] {
        let out = wax().args(args).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "wax {args:?} should be a usage error"
        );
    }
}

#[test]
fn doctor_help_mentions_full_flag() {
    let out = wax().args(["doctor", "--help"]).output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("--full"), "{stdout}");
}

#[test]
fn install_help_mentions_no_script_flag() {
    let out = wax().args(["install", "--help"]).output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("--no-script"), "{stdout}");
}

#[test]
fn update_help_mentions_self_nightly_shorts() {
    let out = wax().args(["update", "--help"]).output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("-s"), "{stdout}");
    assert!(stdout.contains("-n"), "{stdout}");
}

#[test]
fn upgrade_help_mentions_self_nightly_shorts() {
    let out = wax().args(["upgrade", "--help"]).output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("-s"), "{stdout}");
    assert!(stdout.contains("-n"), "{stdout}");
    assert!(stdout.contains("--clean"), "{stdout}");
}

#[test]
fn self_update_help_mentions_stable_and_nightly_flags() {
    let out = wax().args(["self-update", "--help"]).output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("--nightly"), "{stdout}");
    assert!(stdout.contains("--force"), "{stdout}");
    assert!(stdout.contains("--clean"), "{stdout}");
}

fn has_timing_line(stdout: &str) -> bool {
    stdout.lines().any(|line| {
        let trimmed = line.trim();
        trimmed.starts_with('[') && trimmed.ends_with("ms]")
    })
}

#[test]
fn time_to_action_flag_prints_elapsed_footer() {
    let tmp = tempfile::tempdir().unwrap();
    let out = wax_with_home(tmp.path())
        .env("CI", "1")
        .env("WAX_CACHE_DIR", tmp.path().join("cache"))
        .args(["--time-to-action", "list"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "wax --time-to-action list failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(has_timing_line(&stdout), "{stdout}");
}

#[test]
fn time_to_action_aliases_print_elapsed_footer() {
    for alias in ["--tta", "--time"] {
        let tmp = tempfile::tempdir().unwrap();
        let out = wax_with_home(tmp.path())
            .env("CI", "1")
            .env("WAX_CACHE_DIR", tmp.path().join("cache"))
            .args([alias, "list"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "wax {alias} list failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(has_timing_line(&stdout), "{stdout}");
    }
}

#[test]
fn list_without_time_flag_omits_elapsed_footer() {
    let tmp = tempfile::tempdir().unwrap();
    let out = wax_with_home(tmp.path())
        .env("CI", "1")
        .env("WAX_CACHE_DIR", tmp.path().join("cache"))
        .args(["list"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "wax list failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!has_timing_line(&stdout), "{stdout}");
}

#[test]
fn upgrade_batches_cask_force_reinstalls() {
    let source = std::fs::read_to_string("src/commands/upgrade.rs").unwrap();
    assert!(
        source.contains("&cask_names") && source.contains("force_reinstall: true"),
        "upgrade should pass all outdated casks into one force reinstall pipeline"
    );
}

#[test]
fn upgrade_runs_formulae_and_casks_in_parallel() {
    let source = std::fs::read_to_string("src/commands/upgrade.rs").unwrap();
    assert!(
        source.contains("tokio::join!(formula_stats, cask_fut)"),
        "upgrade should run formula and cask progress in parallel using tokio::join!"
    );
}

#[test]
fn cask_pipeline_concurrency_is_fifteen() {
    let source = std::fs::read_to_string("src/commands/install.rs").unwrap();
    assert!(
        source.contains("const CASK_PIPELINE_CONCURRENCY: usize = 15;"),
        "cask pipeline should keep up to 15 casks active"
    );
}

#[test]
fn upgrade_does_not_preplan_dependent_reinstalls() {
    let source = std::fs::read_to_string("src/commands/upgrade.rs").unwrap();
    assert!(
        !source.contains("dependents_to_reinstall"),
        "upgrade should not automatically reinstall reverse dependencies"
    );
}

#[test]
fn single_formula_upgrade_does_not_reinstall_dependents() {
    let source = std::fs::read_to_string("src/commands/upgrade.rs").unwrap();
    assert!(
        !source.contains("reinstall_dependents"),
        "single formula upgrade should leave healthy dependents untouched"
    );
}

// ── list / tap list work offline ─────────────────────────────────────────────

#[test]
fn list_exits_zero() {
    // `wax list` works without a populated cache (just shows an empty list).
    let tmp = tempfile::tempdir().unwrap();
    let out = wax_with_home(tmp.path())
        .env("CI", "1")
        .env("WAX_CACHE_DIR", tmp.path().join("cache"))
        .arg("list")
        .output()
        .unwrap();
    // Either success or a clean "no packages" message; not a crash.
    assert!(
        out.status.success(),
        "wax list failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn list_with_query_exits_zero() {
    let tmp = tempfile::tempdir().unwrap();
    let out = wax_with_home(tmp.path())
        .env("CI", "1")
        .env("WAX_CACHE_DIR", tmp.path().join("cache"))
        .args(["list", "rust"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "wax list rust failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Hermetic Cellar layout via `WAX_TEST_CELLAR` (see `commands/list.rs`).
#[cfg(not(windows))]
#[test]
fn list_plain_shows_test_cellar_formulae() {
    let tmp = tempfile::tempdir().unwrap();
    let cellar = tmp.path().join("Cellar");
    std::fs::create_dir_all(cellar.join("wax-a-listtest/1.0.0")).unwrap();
    std::fs::create_dir_all(cellar.join("wax-b-listtest/2.0.0")).unwrap();
    let cache = tmp.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();

    let out = wax_with_home(tmp.path())
        .env("CI", "1")
        .env("WAX_CACHE_DIR", &cache)
        .env("WAX_TEST_CELLAR", &cellar)
        .arg("list")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("wax-a-listtest"),
        "expected formula a in output: {stdout}"
    );
    assert!(
        stdout.contains("wax-b-listtest"),
        "expected formula b in output: {stdout}"
    );
}

#[cfg(not(windows))]
#[test]
fn list_plain_filter_excludes_non_matching() {
    let tmp = tempfile::tempdir().unwrap();
    let cellar = tmp.path().join("Cellar");
    std::fs::create_dir_all(cellar.join("wax-a-listtest/1.0.0")).unwrap();
    std::fs::create_dir_all(cellar.join("wax-b-listtest/2.0.0")).unwrap();
    let cache = tmp.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();

    let out = wax_with_home(tmp.path())
        .env("CI", "1")
        .env("WAX_CACHE_DIR", &cache)
        .env("WAX_TEST_CELLAR", &cellar)
        .args(["list", "wax-b"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("wax-b-listtest"),
        "expected filtered formula: {stdout}"
    );
    assert!(
        !stdout.contains("wax-a-listtest"),
        "did not expect excluded formula: {stdout}"
    );
}

#[cfg(not(windows))]
#[test]
fn list_plain_no_match_reports_query() {
    let tmp = tempfile::tempdir().unwrap();
    let cellar = tmp.path().join("Cellar");
    std::fs::create_dir_all(cellar.join("only-wax-pkg/1.0")).unwrap();
    let cache = tmp.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();

    let needle = "zzz-nope-match";
    let out = wax_with_home(tmp.path())
        .env("CI", "1")
        .env("WAX_CACHE_DIR", &cache)
        .env("WAX_TEST_CELLAR", &cellar)
        .args(["list", needle])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("no installed packages match"), "{stdout}");
    assert!(stdout.contains(needle), "{stdout}");
}

#[cfg(windows)]
#[test]
fn list_plain_shows_windows_manifests() {
    let tmp = tempfile::tempdir().unwrap();
    write_windows_manifest(tmp.path(), "winget", "wax-a-listtest", "1.0.0");
    write_windows_manifest(tmp.path(), "scoop", "wax-b-listtest", "2.0.0");
    let cache = tmp.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();

    let out = wax_with_home(tmp.path())
        .env("CI", "1")
        .env("WAX_CACHE_DIR", &cache)
        .arg("list")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("winget/wax-a-listtest"),
        "expected winget manifest in output: {stdout}"
    );
    assert!(
        stdout.contains("scoop/wax-b-listtest"),
        "expected scoop manifest in output: {stdout}"
    );
}

#[cfg(windows)]
#[test]
fn list_plain_filter_excludes_non_matching_windows() {
    let tmp = tempfile::tempdir().unwrap();
    write_windows_manifest(tmp.path(), "winget", "wax-a-listtest", "1.0.0");
    write_windows_manifest(tmp.path(), "scoop", "wax-b-listtest", "2.0.0");
    let cache = tmp.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();

    let out = wax_with_home(tmp.path())
        .env("CI", "1")
        .env("WAX_CACHE_DIR", &cache)
        .args(["list", "wax-b"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("scoop/wax-b-listtest"),
        "expected filtered manifest: {stdout}"
    );
    assert!(
        !stdout.contains("wax-a-listtest"),
        "did not expect excluded manifest: {stdout}"
    );
}

#[cfg(windows)]
#[test]
fn list_plain_no_match_reports_query_windows() {
    let tmp = tempfile::tempdir().unwrap();
    write_windows_manifest(tmp.path(), "winget", "only-wax-pkg", "1.0");
    let cache = tmp.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();

    let needle = "zzz-nope-match";
    let out = wax_with_home(tmp.path())
        .env("CI", "1")
        .env("WAX_CACHE_DIR", &cache)
        .args(["list", needle])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("no installed packages match"), "{stdout}");
    assert!(stdout.contains(needle), "{stdout}");
}

#[cfg(target_os = "macos")]
#[test]
fn cask_command_fails_when_no_requested_cask_resolves() {
    let tmp = tempfile::tempdir().unwrap();
    let cache = tmp.path().join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("formulae.json"), "[]").unwrap();
    std::fs::write(cache.join("casks.json"), "[]").unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    std::fs::write(
        cache.join("metadata.json"),
        format!(
            r#"{{"last_updated":{now},"formula_count":0,"cask_count":0,"formulae_etag":null,"formulae_last_modified":null,"casks_etag":null,"casks_last_modified":null}}"#
        ),
    )
    .unwrap();

    let out = wax_with_home(tmp.path())
        .env("WAX_CACHE_DIR", &cache)
        .env("CI", "1")
        .args(["cask", "--dry-run", "missing-cask"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "unexpected success: {stderr}");
    assert!(stderr.contains("cask not found"), "{stderr}");
}

#[cfg(target_os = "macos")]
#[test]
fn cask_command_indexes_a_newly_tapped_legacy_untrusted_cask() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let cache = tmp.path().join("cache");
    let tap = tmp.path().join("tinycast-tap");
    std::fs::create_dir_all(tap.join("Casks")).unwrap();
    std::fs::write(
        tap.join("Casks/tinycast.rb"),
        r#"cask "tinycast" do
  version "1.0.0"
  sha256 :no_check
  url "https://example.invalid/tinycast.zip"
  name "Tinycast"
  desc "Test cask"
  homepage "https://example.invalid/"
  app "Tinycast.app"
end
"#,
    )
    .unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("formulae.json"), "[]").unwrap();
    std::fs::write(cache.join("casks.json"), "[]").unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    std::fs::write(
        cache.join("metadata.json"),
        format!(
            r#"{{"last_updated":{now},"formula_count":0,"cask_count":0,"formulae_etag":null,"formulae_last_modified":null,"casks_etag":null,"casks_last_modified":null}}"#
        ),
    )
    .unwrap();
    std::fs::create_dir_all(home.join(".wax")).unwrap();
    std::fs::write(
        home.join(".wax/taps.json"),
        serde_json::json!({
            "abue-ammar/tinycast": {
                "full_name": "abue-ammar/tinycast",
                "path": tap,
                "trusted": false
            }
        })
        .to_string(),
    )
    .unwrap();

    let out = wax_with_home(&home)
        .env("WAX_CACHE_DIR", &cache)
        .env("CI", "1")
        .args(["cask", "--dry-run", "abue-ammar/tinycast/tinycast"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "stdout: {stdout}\nstderr: {stderr}");
    assert!(
        !stderr.contains("cask not found"),
        "unexpected cask lookup failure: {stderr}"
    );
}

#[cfg(not(windows))]
#[test]
fn tap_list_exits_zero() {
    let tmp = tempfile::tempdir().unwrap();
    let out = wax_with_home(tmp.path())
        .env("WAX_CACHE_DIR", tmp.path().join("cache"))
        .arg("tap")
        .arg("list")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "wax tap list failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(windows)]
#[test]
fn tap_list_rejected_on_windows() {
    let tmp = tempfile::tempdir().unwrap();
    let out = wax_with_home(tmp.path())
        .env("WAX_CACHE_DIR", tmp.path().join("cache"))
        .args(["tap", "list"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("not available on Windows"), "{stderr}");
}

// ── invalid input should not panic ───────────────────────────────────────────

#[test]
fn install_no_args_does_not_panic() {
    let out = wax().arg("install").output().unwrap();
    // Should not panic or abort.
    let stderr = String::from_utf8_lossy(&out.stderr);
    // Must not produce a Rust panic message.
    assert!(
        !stderr.contains("thread 'main' panicked"),
        "wax panicked: {stderr}"
    );
}

#[test]
fn search_no_args_does_not_panic() {
    let out = wax().arg("search").output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("thread 'main' panicked"), "{stderr}");
}

#[test]
#[cfg(not(windows))]
fn search_windows_prefix_reports_platform_without_touching_the_network() {
    for prefix in ["scoop", "winget", "choco", "chocolatey"] {
        let home = tempfile::tempdir().unwrap();
        let out = wax_with_home(home.path())
            .arg("search")
            .arg(format!("{prefix}/ripgrep"))
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "search {prefix}/ failed: {stdout}");
        assert!(
            stdout.contains("only available on Windows"),
            "search {prefix}/ said: {stdout}"
        );
    }
}

#[test]
#[cfg(not(windows))]
fn search_empty_query_short_circuits() {
    let home = tempfile::tempdir().unwrap();
    let out = wax_with_home(home.path())
        .arg("search")
        .arg("   ")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "empty search failed: {stdout}");
    assert!(stdout.contains("empty search query"), "said: {stdout}");
}

#[test]
fn unknown_subcommand_exits_nonzero() {
    let out = wax()
        .arg("definitely-not-a-real-subcommand")
        .output()
        .unwrap();
    assert!(!out.status.success());
}

#[cfg(not(windows))]
#[test]
fn reinstall_missing_package_exits_nonzero_without_installing() {
    let tmp = tempfile::tempdir().unwrap();
    let out = wax_with_home(tmp.path())
        .env("CI", "1")
        .args(["reinstall", "definitely-no-such-package"])
        .output()
        .unwrap();

    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("definitely-no-such-package is not installed"),
        "{stderr}"
    );
}

#[cfg(windows)]
#[test]
fn reinstall_rejected_on_windows() {
    let tmp = tempfile::tempdir().unwrap();
    let out = wax_with_home(tmp.path())
        .env("CI", "1")
        .args(["reinstall", "definitely-no-such-package"])
        .output()
        .unwrap();

    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("not available on Windows"), "{stderr}");
}

// ── network integration tests (skipped unless INTEGRATION=1) ─────────────────

fn integration_enabled() -> bool {
    std::env::var("INTEGRATION").unwrap_or_default() == "1"
}

#[test]
fn search_tree_finds_results() {
    if !integration_enabled() {
        return;
    }
    let out = wax().args(["search", "tree"]).output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("tree"), "expected 'tree' in search results");
}

#[test]
fn info_tree_shows_details() {
    if !integration_enabled() {
        return;
    }
    let out = wax().args(["info", "tree"]).output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("tree"));
}

#[test]
fn update_fetches_index() {
    if !integration_enabled() {
        return;
    }
    let cache_dir = tempfile::tempdir().unwrap();
    let out = wax()
        .env("WAX_CACHE_DIR", cache_dir.path())
        .arg("update")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "wax update failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Cache should now exist.
    assert!(cache_dir.path().join("formulae.json").exists());
    assert!(cache_dir.path().join("casks.json").exists());
}
