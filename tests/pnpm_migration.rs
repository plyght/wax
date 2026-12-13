//! Offline lifecycle checks with real pnpm 11 groups and a separate shared store.
#![cfg(any(target_os = "macos", target_os = "linux"))]

use flate2::{write::GzEncoder, Compression};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const TOOL: &str = "wax-migration-fixture";
const NEIGHBOR: &str = "wax-migration-neighbor";

struct Home {
    _temp: tempfile::TempDir,
    root: PathBuf,
}

fn success(output: Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

impl Home {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("pnpm/bin")).unwrap();
        let home = Self { _temp: temp, root };
        for (name, version) in [(TOOL, "1.2.3"), (NEIGHBOR, "4.5.6")] {
            success(
                home.command("pnpm")
                    .args([
                        "add",
                        "--global",
                        "--offline",
                        "--ignore-scripts",
                        "--store-dir",
                    ])
                    .arg(home.root.join("store"))
                    .arg(home.artifact(name, version))
                    .output()
                    .unwrap(),
            );
        }
        home
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut cmd = Command::new(program);
        let path = std::env::var_os("PATH").unwrap();
        cmd.env_clear()
            .current_dir(&self.root)
            .env("HOME", &self.root)
            .env("PNPM_HOME", self.root.join("pnpm"))
            .env("WAX_CACHE_DIR", self.root.join("wax-cache"))
            .env(
                "PATH",
                std::env::join_paths(
                    std::env::split_paths(&path).chain([self.root.join("pnpm/bin")]),
                )
                .unwrap(),
            );
        cmd
    }

    fn artifact(&self, name: &str, version: &str) -> PathBuf {
        let path = self.root.join(format!("{name}-{version}.tgz"));
        let gzip = GzEncoder::new(fs::File::create(&path).unwrap(), Compression::default());
        let mut tar = tar::Builder::new(gzip);
        let package = format!(
            r#"{{"name":"{name}","version":"{version}","engines":{{"node":">=10"}},"bin":{{"{name}":"./cli.js","{name}-alias":"cli.js"}}}}"#
        );
        let script = "#!/usr/bin/env node\nconsole.log(require('./package.json').version);\n";
        for (name, contents, mode) in [
            ("package/package.json", package.as_bytes(), 0o644),
            ("package/cli.js", script.as_bytes(), 0o755),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(contents.len() as u64);
            header.set_mode(mode);
            header.set_cksum();
            tar.append_data(&mut header, name, contents).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
        path
    }

    fn bin(&self, name: &str) -> PathBuf {
        self.root.join("pnpm/bin").join(name)
    }

    fn group_link(&self, name: &str) -> PathBuf {
        fs::read_dir(self.root.join("pnpm/global/v11"))
            .unwrap()
            .map(|d| d.unwrap().path())
            .find(|p| p.is_symlink() && p.join("node_modules").join(name).exists())
            .unwrap()
    }

    fn migrate(&self) -> Output {
        self.command(env!("CARGO_BIN_EXE_wax"))
            .args(["tools", "migrate"])
            .arg(self.bin(TOOL))
            .args(["--from", "pnpm", "--root"])
            .arg(self.root.join("pnpm"))
            .output()
            .unwrap()
    }

    fn version(&self, bin: &Path, expected: &str) {
        assert_eq!(
            success(self.command(bin).output().unwrap()).trim(),
            expected
        );
    }
}

#[test]
#[ignore = "requires pnpm 11 and Node on PATH"]
fn transfers_one_group_updates_and_restores_without_touching_shared_store() {
    let h = Home::new();
    let id = format!("pnpm/{TOOL}");
    let alias = format!("{TOOL}-alias");
    let hash = h.group_link(TOOL);
    let group = hash.canonicalize().unwrap();
    let js = group
        .join("node_modules")
        .join(TOOL)
        .join("cli.js")
        .canonicalize()
        .unwrap();
    assert!(js.starts_with(h.root.join("store")));
    let unchanged = [
        js,
        h.bin(NEIGHBOR),
        h.group_link(NEIGHBOR).join("pnpm-lock.yaml"),
    ]
    .map(|path| {
        let meta = fs::metadata(&path).unwrap();
        (path.clone(), meta.ino(), fs::read(path).unwrap())
    });
    let original = fs::read(h.bin(TOOL)).unwrap();
    let owned = h.root.join(".local/wax/bin").join(TOOL);
    h.version(&h.bin(TOOL), "1.2.3");
    success(h.migrate());
    for path in [&group, &hash, &h.bin(TOOL), &h.bin(&alias)] {
        assert!(fs::symlink_metadata(path).is_err(), "{}", path.display());
    }
    h.version(&owned, "1.2.3");
    h.version(&owned.with_file_name(&alias), "1.2.3");
    h.version(&h.bin(NEIGHBOR), "4.5.6");
    let wax = || h.command(env!("CARGO_BIN_EXE_wax"));
    success(
        wax()
            .args(["tools", "upgrade", &id, "--version", "2.3.4", "--artifact"])
            .arg(h.artifact(TOOL, "2.3.4"))
            .output()
            .unwrap(),
    );
    h.version(&owned, "2.3.4");
    h.version(&owned.with_file_name(&alias), "2.3.4");
    let store = h.root.join("store");
    let offline = h.root.join("offline-store");
    fs::rename(&store, &offline).unwrap();
    assert!(!wax()
        .args(["tools", "restore", &id])
        .output()
        .unwrap()
        .status
        .success());
    assert!(!group.exists());
    h.version(&owned, "2.3.4");
    fs::rename(offline, store).unwrap();
    success(wax().args(["uninstall", &id]).output().unwrap());
    assert!(fs::symlink_metadata(&owned).is_err());
    assert!(fs::symlink_metadata(owned.with_file_name(&alias)).is_err());
    assert!(!group.exists());
    success(wax().args(["tools", "restore", &id]).output().unwrap());
    assert_eq!(hash.canonicalize().unwrap(), group);
    assert_eq!(fs::read(h.bin(TOOL)).unwrap(), original);
    h.version(&h.bin(TOOL), "1.2.3");
    h.version(&h.bin(&alias), "1.2.3");
    for (path, inode, bytes) in unchanged {
        assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
}

#[test]
#[ignore = "requires pnpm 11 and Node on PATH"]
fn rejects_changed_claims_without_releasing_the_group() {
    let h = Home::new();
    let hash = h.group_link(TOOL);
    let group = hash.canonicalize().unwrap();
    let alias = h.bin(&format!("{TOOL}-alias"));
    let shim = fs::read_to_string(&alias).unwrap();
    // Leave the target comment intact; change just one execution branch.
    let altered = shim.replacen("cli.js", "package.json", 1);
    assert_ne!(shim, altered);
    fs::write(&alias, &altered).unwrap();
    let output = h.migrate();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("Changed pnpm shim"),
        "{output:?}"
    );
    assert_eq!(fs::read_to_string(&alias).unwrap(), altered);
    fs::write(&alias, shim).unwrap();
    let locks = [
        group.join("pnpm-lock.yaml"),
        group.join("node_modules/.pnpm/lock.yaml"),
    ];
    let original = fs::read_to_string(&locks[0]).unwrap();
    let changed = original.replace(">=10", ">=22");
    assert_ne!(original, changed);
    for path in &locks {
        fs::write(path, &changed).unwrap();
    }
    assert!(!h.migrate().status.success());
    for path in &locks {
        fs::write(path, &original).unwrap();
    }
    for file in ["pnpm-lock.yaml", "node_modules/.package-map.json"] {
        let path = group.join(file);
        let original = fs::read(&path).unwrap();
        fs::write(&path, "{}").unwrap();
        assert!(!h.migrate().status.success());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{}");
        fs::write(path, original).unwrap();
    }
    let duplicate = hash.with_file_name(TOOL);
    std::os::unix::fs::symlink(group.file_name().unwrap(), &duplicate).unwrap();
    assert!(!h.migrate().status.success());
    fs::remove_file(duplicate).unwrap();
    let extra = h.bin(TOOL).with_file_name("fixture-tool");
    fs::copy(h.bin(TOOL), &extra).unwrap();
    assert!(!h.migrate().status.success());
    fs::remove_file(extra).unwrap();
    fs::write(group.join(NEIGHBOR), NEIGHBOR).unwrap();
    assert!(!h.migrate().status.success());
    assert_eq!(fs::read_to_string(group.join(NEIGHBOR)).unwrap(), NEIGHBOR);
    assert_eq!(hash.canonicalize().unwrap(), group);
    h.version(&h.bin(TOOL), "1.2.3");
    h.version(&h.bin(NEIGHBOR), "4.5.6");
}
