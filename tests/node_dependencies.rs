//! Offline installs using genuine package managers and a private HOME.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use flate2::{write::GzEncoder, Compression};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const TOOL: &str = "wax-migration-fixture";
const NEIGHBOR: &str = "wax-migration-neighbor";

fn artifact(home: &Path, name: &str, version: &str, dep: Option<(&str, &Path)>) -> PathBuf {
    let path = home.join(format!("{name}-{version}.tgz"));
    let gzip = GzEncoder::new(fs::File::create(&path).unwrap(), Compression::default());
    let mut tar = tar::Builder::new(gzip);
    let mut manifest = json!({"name":name, "version":version});
    let mut expression = format!("'{name}@{version}'");
    if let Some((package, file)) = dep {
        manifest["dependencies"] = json!({(package): format!("file:{}", file.display())});
        expression.push_str(&format!(" + ' ' + require('{package}')"));
    }
    let js = if matches!(name, TOOL | NEIGHBOR) {
        manifest["bin"] = json!({(name):"index.js"});
        format!("#!/usr/bin/env node\nconsole.log({expression});\n")
    } else {
        format!("module.exports = {expression};\n")
    };
    for (filename, data, mode) in [
        ("package/package.json", manifest.to_string(), 0o644),
        ("package/index.js", js, 0o755),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(mode);
        header.set_cksum();
        tar.append_data(&mut header, filename, data.as_bytes())
            .unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap();
    path
}

fn run(cmd: &mut Command) -> String {
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{cmd:?}\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn exercise(manager: &str, shared: bool) {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let root = home.join("manager");
    fs::create_dir(&root).unwrap();
    let command = |program: &Path| {
        let mut cmd = Command::new(program);
        cmd.current_dir(&home)
            .env_clear()
            .env("HOME", &home)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("DO_NOT_TRACK", "1")
            .env("WAX_CACHE_DIR", home.join("wax-cache"))
            .env("NPM_CONFIG_USERCONFIG", home.join("npmrc"))
            .env("NPM_CONFIG_GLOBALCONFIG", home.join("global-npmrc"))
            .env("NPM_CONFIG_CACHE", home.join("npm-cache"))
            .env("NPM_CONFIG_UPDATE_NOTIFIER", "false")
            .env("BUN_INSTALL", &root)
            .env("BUN_INSTALL_GLOBAL_DIR", root.join("install/global"))
            .env("BUN_INSTALL_BIN", root.join("bin"))
            .env("BUN_INSTALL_CACHE_DIR", home.join("bun-cache"));
        cmd
    };
    let wax = || command(Path::new(env!("CARGO_BIN_EXE_wax")));
    let leaf = artifact(&home, "bar", "4.5.6", None);
    let library = artifact(&home, "foo", "1.2.3", Some(("bar", &leaf)));
    let tool = |v| artifact(&home, TOOL, v, Some(("foo", &library)));
    let mut install = command(Path::new(manager));
    if manager == "npm" {
        install
            .args([
                "install",
                "--global",
                "--ignore-scripts",
                "--offline",
                "--no-audit",
                "--no-fund",
                "--prefix",
            ])
            .arg(&root);
    } else {
        install.args(["add", "--global", "--ignore-scripts"]);
    }
    install.arg(tool("1.2.3"));
    if shared {
        install.arg(artifact(&home, NEIGHBOR, "2.3.4", Some(("bar", &leaf))));
    }
    run(&mut install);
    let libraries = if manager == "npm" {
        root.join("lib/node_modules")
            .join(TOOL)
            .join("node_modules")
    } else {
        root.join("install/global/node_modules")
    };
    assert!(libraries.join("foo/index.js").is_file());
    assert!(libraries.join("bar/index.js").is_file());
    let source = root.join("bin").join(TOOL);
    let owned = home.join(".local/wax/bin").join(TOOL);
    let original = format!("{TOOL}@1.2.3 foo@1.2.3 bar@4.5.6");
    assert_eq!(run(&mut command(&source)), original);
    let mut migrate = wax();
    migrate
        .args(["tools", "migrate"])
        .arg(&source)
        .args(["--from", manager, "--root"])
        .arg(&root);
    if shared {
        let out = migrate.output().unwrap();
        assert!(!out.status.success());
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(error.contains("shared Node dependency bar"), "{error}");
        assert_eq!(run(&mut command(&source)), original);
        assert_eq!(
            run(&mut command(&root.join("bin").join(NEIGHBOR))),
            format!("{NEIGHBOR}@2.3.4 bar@4.5.6")
        );
        assert!(!owned.exists());
        return;
    }
    run(&mut migrate);
    assert!(fs::symlink_metadata(&source).is_err());
    if manager == "npm" {
        assert!(!libraries.exists());
    }
    // Bun can leave hoisted packages on disk after native removal. Prove that
    // neither generation resolves any code through the old manager root.
    let retired = home.join("retired-manager");
    fs::rename(&root, &retired).unwrap();
    assert_eq!(run(&mut command(&owned)), original);
    let id = format!("{manager}/{TOOL}");
    run(wax()
        .args(["tools", "upgrade", &id, "--version", "2.3.4", "--artifact"])
        .arg(tool("2.3.4")));
    assert_eq!(
        run(&mut command(&owned)),
        format!("{TOOL}@2.3.4 foo@1.2.3 bar@4.5.6")
    );
    run(wax().args(["uninstall", &id]));
    assert!(fs::symlink_metadata(&owned).is_err());
    fs::rename(retired, &root).unwrap();
    run(wax().args(["tools", "restore", &id]));
    assert_eq!(run(&mut command(&source)), original);
}

#[test]
#[ignore = "requires installed npm and Node"]
fn npm_nested_dependencies() {
    exercise("npm", false);
}

#[test]
#[ignore = "requires installed Bun and Node"]
fn bun_hoisted_dependencies() {
    exercise("bun", false);
}

#[test]
#[ignore = "requires installed Bun and Node"]
fn bun_shared_transitive_dependency_preserves_both_tools() {
    exercise("bun", true);
}
