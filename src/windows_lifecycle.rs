//! Exercise the same post-download installers as Windows, without contacting a catalog.
use super::{install_downloaded, pick_installer, winget_arch_token, WingetInstallerDoc};
use crate::{chocolatey, digest, error::WaxError, scoop, windows_state};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

fn archive(dir: &Path, name: &str, entries: &[(&str, &[u8])]) -> PathBuf {
    let path = dir.join(name);
    let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
    for &(file, bytes) in entries {
        zip.start_file::<_, ()>(file, Default::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap();
    path
}

#[test]
fn portable_packages() {
    // Never mutate HOME in the shared libtest process.
    if let Some(dir) = std::env::var_os("WAX_LIFECYCLE_CHILD") {
        let dir = PathBuf::from(dir);
        assert_eq!(
            windows_state::wax_windows_root().unwrap(),
            dir.join("home/.local/wax")
        );
        fs::create_dir(dir.join("home")).unwrap();
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(exercise(&dir));
        println!("lifecycle complete");
        return;
    }

    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("fixture.rs"),
        r#"fn main() { println!("wax fixture"); }"#,
    )
    .unwrap();
    let mut compiler = {
        // Other unit tests temporarily replace PATH under this lock.
        let _guard = crate::install::HOME_MUTEX.lock().unwrap();
        Command::new("rustc")
            .current_dir(dir)
            .args(["fixture.rs", "-o", "fixture.exe"])
            .spawn()
            .unwrap()
    };
    assert!(compiler.wait().unwrap().success());
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "winget_install::windows_lifecycle::portable_packages",
            "--nocapture",
        ])
        .current_dir(dir)
        .env("WAX_LIFECYCLE_CHILD", dir)
        .env("HOME", dir.join("home"))
        .env("USERPROFILE", dir.join("home"))
        .env("WAX_CACHE_DIR", dir.join("cache"))
        .env("CI", "true")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("lifecycle complete"),
        "{output:?}"
    );
    #[cfg(windows)]
    for row in [
        "scoop/ripgrep 15.1.0 (windows)",
        "winget/JesseDuffield.lazygit 1.0.0 (windows)",
        "choco/git latest (windows)",
    ] {
        assert!(
            console::strip_ansi_codes(&stdout)
                .lines()
                .any(|line| line == row),
            "{stdout}"
        );
    }
}

async fn exercise(dir: &Path) {
    let exe = fs::read(dir.join("fixture.exe")).unwrap();
    let root = windows_state::wax_windows_root().unwrap();
    let sentinel = root.join("bin/unrelated.txt");
    fs::create_dir_all(root.join("bin")).unwrap();
    fs::write(&sentinel, b"keep").unwrap();

    install_scoop(dir, &exe);
    install_winget(dir, &exe).await;
    install_chocolatey(dir, &exe);
    verify_and_remove(&root, &exe).await;
    assert_eq!(fs::read(sentinel).unwrap(), b"keep");
}

fn install_scoop(dir: &Path, exe: &[u8]) {
    let mut scoop =
        scoop::resolve_manifest_json(include_str!("../tests/fixtures/scoop_ripgrep.json")).unwrap();
    let entry = format!("{}/rg.exe", scoop.extract_dir.as_ref().unwrap());
    let zip = archive(dir, "ripgrep.zip", &[(&entry, exe)]);
    scoop.sha256 = digest::sha256_file(&zip).unwrap();
    scoop::install_downloaded("ripgrep", &scoop, &zip, dir).unwrap();
    fs::write(&zip, b"damaged").unwrap();
    assert!(matches!(
        scoop::install_downloaded("ripgrep", &scoop, &zip, dir),
        Err(WaxError::ChecksumMismatch { .. })
    ));
}

async fn install_winget(dir: &Path, exe: &[u8]) {
    let winget = archive(dir, "lazygit.zip", &[("bin/tool.exe", exe)]);
    let yaml = format!(
        r#"
InstallerType: zip
NestedInstallerType: portable
NestedInstallerFiles:
- RelativeFilePath: bin/tool.exe
  PortableCommandAlias: lazygit
Installers:
- Architecture: {}
  InstallerUrl: '{}'
  InstallerSha256: '{}'
"#,
        winget_arch_token(),
        winget.display().to_string().replace('\'', "''"),
        digest::sha256_file(&winget).unwrap()
    );
    let doc: WingetInstallerDoc = serde_yaml::from_str(&yaml).unwrap();
    let inst = pick_installer(&doc).unwrap();
    let id = "JesseDuffield.lazygit";
    let tmp = TempDir::new_in(dir).unwrap();
    install_downloaded(id, "1.0.0", &doc, inst, &winget, &tmp)
        .await
        .unwrap();
    fs::write(&winget, b"damaged").unwrap();
    assert!(matches!(
        install_downloaded(id, "1.0.0", &doc, inst, &winget, &tmp).await,
        Err(WaxError::ChecksumMismatch { .. })
    ));
}

fn install_chocolatey(dir: &Path, exe: &[u8]) {
    let nuspec = b"<package><metadata><id>git</id><version>1.0.0</version><authors>Wax</authors><description>Portable fixture</description></metadata></package>";
    let install_choco = |file: &str, bytes: &[u8]| {
        let tmp = TempDir::new_in(dir).unwrap();
        let path = archive(
            tmp.path(),
            "git.nupkg",
            &[("git.nuspec", nuspec), (file, bytes)],
        );
        chocolatey::install_downloaded("git", path.display().to_string(), &path, tmp.path())
    };
    let collision = install_choco("tools/rg.exe", b"not ripgrep").unwrap_err();
    assert!(collision
        .to_string()
        .contains("already owned by scoop/ripgrep"));
    assert!(windows_state::find_manifest("choco/git").unwrap().is_none());
    assert!(!windows_state::wax_windows_root()
        .unwrap()
        .join("choco-apps/git")
        .exists());
    install_choco("tools/bin/git.exe", exe).unwrap();
    let err = install_choco("tools/chocolateyinstall.ps1", b"# script only").unwrap_err();
    assert!(err.to_string().contains("only ships chocolateyinstall.ps1"));
}

async fn verify_and_remove(root: &Path, exe: &[u8]) {
    #[cfg(windows)]
    let cache = crate::Cache::new().unwrap();
    #[cfg(windows)]
    crate::commands::list::list(&cache, None, None)
        .await
        .unwrap();
    assert_eq!(windows_state::list_manifests().unwrap().len(), 3);
    for (name, bin, file) in [
        ("scoop/ripgrep", "rg.exe", "rg.exe"),
        (
            "winget/JesseDuffield.lazygit",
            "lazygit.exe",
            "bin/tool.exe",
        ),
        ("choco/git", "git.exe", "bin/git.exe"),
    ] {
        let manifest = windows_state::find_manifest(name).unwrap().unwrap();
        assert_eq!(
            manifest.install_kind,
            windows_state::WindowsInstallKind::Portable
        );
        assert!(manifest.native_uninstall.is_none());
        let link = root.join("bin").join(bin);
        let staged = manifest.staging_dir.join(file);
        assert!(staged.starts_with(root));
        assert_eq!(manifest.bin_links, std::slice::from_ref(&link));
        assert!(manifest.files.contains(&staged));
        assert!(manifest.files.contains(&link));
        for dry_run in [true, false] {
            #[cfg(windows)]
            crate::commands::uninstall::uninstall(
                &cache,
                &[name.to_owned()],
                dry_run,
                false,
                true,
                false,
            )
            .await
            .unwrap();
            #[cfg(not(windows))]
            windows_state::remove_manifest(&manifest, dry_run).unwrap();
            assert_eq!(
                windows_state::find_manifest(name).unwrap().is_some(),
                dry_run
            );
            if dry_run {
                assert_eq!(fs::read(&staged).unwrap(), exe);
                assert_eq!(fs::read(&link).unwrap(), exe);
                #[cfg(windows)]
                {
                    let run = Command::new(&link).output().unwrap();
                    assert!(run.status.success());
                    assert_eq!(String::from_utf8(run.stdout).unwrap().trim(), "wax fixture");
                }
            } else {
                assert!(!manifest.staging_dir.exists());
                assert!(!link.exists());
            }
        }
    }
    assert!(windows_state::list_manifests().unwrap().is_empty());
}
