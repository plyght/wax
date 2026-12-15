use super::{invalid, name, read_manifest, text_lock, validate_package_fields, version, Result};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

// Missing directories permit fallback. A link, file or unreadable nearer package does not.
fn directory(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() && fs::canonicalize(path)? == path => Ok(true),
        Ok(_) => Err(invalid(format!(
            "Unsafe dependency directory: {}",
            path.display()
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn locate(from: &Path, modules: &Path, package: &str) -> Result<PathBuf> {
    name(package)?;
    for parent in from.ancestors().take_while(|p| p.starts_with(modules)) {
        if parent.ends_with("node_modules") {
            continue;
        }
        if parent
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('@'))
        {
            if directory(&parent.join("node_modules"))? {
                return Err(invalid("Unexpected node_modules inside a Node scope"));
            }
            continue;
        }
        let candidate = parent.join("node_modules").join(package);
        if directory(&candidate)? {
            return Ok(candidate);
        }
    }
    let global = modules.join(package);
    if directory(&global)? {
        Ok(global)
    } else {
        Err(invalid(format!("Missing Node dependency {package}")))
    }
}

fn nested(package: &Path) -> Result<Vec<PathBuf>> {
    let modules = package.join("node_modules");
    let mut entries = Vec::new();
    if directory(&modules)? {
        for entry in fs::read_dir(modules)? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with('@') {
                if !entry.file_type()?.is_dir() {
                    return Err(invalid("Unsafe nested Node scope"));
                }
                for child in fs::read_dir(entry.path())? {
                    entries.push(child?.path());
                }
            } else {
                entries.push(entry.path());
            }
        }
    }
    Ok(entries)
}

// A module under e.g. lib/node_modules can shadow the verified dependency at runtime.
fn reject_shadow_modules(package: &Path) -> Result<()> {
    let mut dirs = vec![package.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if entry
                .file_name()
                .as_encoded_bytes()
                .eq_ignore_ascii_case(b"node_modules")
            {
                if dir != package || entry.file_name() != "node_modules" {
                    return Err(invalid("Unexpected Node dependency search directory"));
                }
            } else if entry.file_type()?.is_dir() {
                dirs.push(entry.path());
            }
        }
    }
    Ok(())
}

// Only complete stable versions and their caret/tilde ranges are unambiguous here.
fn matches_version(spec: &str, release: &str) -> Result<bool> {
    let base = spec.strip_prefix(['^', '~']).unwrap_or(spec);
    version(base)?;
    if base == release {
        return Ok(true);
    }
    if base == spec || base.contains(['-', '+']) || release.contains(['-', '+']) {
        return Ok(false);
    }
    let parts = |v: &str| -> Result<Vec<u64>> {
        v.split('.')
            .map(|n| {
                n.parse()
                    .map_err(|_| invalid("Invalid Node version component"))
            })
            .collect()
    };
    let min = parts(base)?;
    let actual = parts(release)?;
    let fixed = if spec.starts_with('~') {
        2
    } else {
        min.iter().position(|n| *n != 0).map_or(3, |i| i + 1)
    };
    Ok(actual >= min && actual[..fixed] == min[..fixed])
}

fn check_spec(spec: &str, installed: &Value, row: Option<&Value>) -> Result<()> {
    let package = installed["name"]
        .as_str()
        .ok_or_else(|| invalid("Missing dependency name"))?;
    let release = installed["version"]
        .as_str()
        .ok_or_else(|| invalid("Missing dependency version"))?;
    version(release)?;
    let identity = if let Some(local) = spec.strip_prefix("file:") {
        let path = Path::new(local);
        if !path.is_absolute() || path.extension().is_none_or(|e| e != "tgz") {
            return Err(invalid("Expected absolute local Node dependency tarball"));
        }
        super::safe_file(path)?;
        let mut archive = tar::Archive::new(super::GzDecoder::new(fs::File::open(path)?));
        let mut found = false;
        for entry in archive.entries()? {
            let entry = entry?;
            if entry.path()? == Path::new("package/package.json") {
                if found || !entry.header().entry_type().is_file() || entry.size() > 1024 * 1024 {
                    return Err(invalid("Invalid dependency tarball manifest"));
                }
                let bytes = std::io::read_to_string(entry)?;
                if super::parse_json(bytes.as_bytes())? != *installed {
                    return Err(invalid("Installed dependency differs from local artifact"));
                }
                found = true;
            }
        }
        if !found {
            return Err(invalid("Missing dependency tarball manifest"));
        }
        if let Some(row) = row {
            let integrity = super::sha512_integrity(path)?;
            if row
                .as_array()
                .and_then(|r| r.last())
                .and_then(Value::as_str)
                != Some(&integrity)
            {
                return Err(invalid("Bun dependency integrity mismatch"));
            }
        }
        format!("{package}@{local}")
    } else {
        if !matches_version(spec, release)? {
            return Err(invalid(format!(
                "Dependency {package}@{release} does not match {spec}"
            )));
        }
        format!("{package}@{release}")
    };
    if row.is_some_and(|r| r[0] != identity) {
        return Err(invalid("Bun lock dependency identity mismatch"));
    }
    Ok(())
}

fn check_shared(manifest: &Value, owned: &BTreeSet<PathBuf>, modules: &Path) -> Result<()> {
    for key in [
        "dependencies",
        "optionalDependencies",
        "peerDependencies",
        "devDependencies",
    ] {
        if let Some(deps) = manifest.get(key) {
            for package in deps
                .as_object()
                .ok_or_else(|| invalid("Malformed dependency map"))?
                .keys()
            {
                if owned.contains(&modules.join(package)) {
                    return Err(invalid(format!(
                        "Refusing to remove shared Node dependency {package}"
                    )));
                }
            }
        }
    }
    Ok(())
}

fn lock_key(package: &Path, modules: &Path) -> Result<String> {
    let relative = package
        .strip_prefix(modules)
        .ok()
        .and_then(Path::to_str)
        .ok_or_else(|| invalid("Invalid Bun dependency path"))?;
    Ok(relative.replace("/node_modules/", "/"))
}

/// Only independently removable, hoisted directories are additional payloads. Nested
/// packages travel inside their parent; each still needs a verified incoming edge.
pub(super) fn resolve(package_dir: &Path, modules: &Path) -> Result<Vec<PathBuf>> {
    let global = modules
        .parent()
        .ok_or_else(|| invalid("Missing Node modules parent"))?;
    let lock = if global.ends_with("install/global") {
        Some(text_lock(&global.join("bun.lock"))?)
    } else {
        None
    };
    let mut pending = vec![package_dir.to_path_buf()];
    let mut seen = BTreeSet::new();
    let mut owned = std::collections::BTreeMap::new();
    let mut hoisted = BTreeSet::new();
    let mut children = Vec::new();
    while let Some(dir) = pending.pop() {
        if !seen.insert(dir.clone()) {
            continue;
        }
        let value = read_manifest(&dir.join("package.json"))?;
        validate_package_fields(&value)?;
        reject_shadow_modules(&dir)?;
        children.extend(nested(&dir)?);
        if lock.is_some() {
            owned.insert(lock_key(&dir, modules)?, value["dependencies"].clone());
        }
        let Some(deps) = value.get("dependencies") else {
            continue;
        };
        for (package, spec) in deps
            .as_object()
            .ok_or_else(|| invalid("Malformed Node dependencies"))?
        {
            let dep = locate(&dir, modules, package)?;
            if dep == package_dir {
                return Err(invalid("Dependency refers back to the relocated Node tool"));
            }
            let installed = read_manifest(&dep.join("package.json"))?;
            if installed["name"] != *package || installed.get("bin").is_some() {
                return Err(invalid(format!(
                    "Unexpected dependency name or executable for {package}"
                )));
            }
            if dep == modules.join(package) {
                // npm installs each global as a separate root. A sibling is never ours.
                if lock.is_none() {
                    return Err(invalid("Cannot claim another global as a dependency"));
                }
                hoisted.insert(dep.clone());
            }
            let row = if let Some(lock) = &lock {
                Some(&lock["packages"][lock_key(&dep, modules)?])
            } else {
                None
            };
            check_spec(
                spec.as_str()
                    .ok_or_else(|| invalid("Invalid Node dependency specification"))?,
                &installed,
                row,
            )?;
            pending.push(dep);
        }
    }
    if children.iter().any(|p| !seen.contains(p)) {
        return Err(invalid("Unexpected nested Node dependency"));
    }
    if let Some(lock) = lock {
        check_shared(
            &read_manifest(&global.join("package.json"))?,
            &hoisted,
            modules,
        )?;
        check_shared(&lock["workspaces"][""], &hoisted, modules)?;
        let mut removed = hoisted.clone();
        removed.insert(package_dir.to_path_buf());
        for (key, row) in lock["packages"]
            .as_object()
            .ok_or_else(|| invalid("Malformed Bun lock packages"))?
        {
            let metadata = row
                .as_array()
                .and_then(|r| r.iter().find(|v| v.is_object()))
                .ok_or_else(|| invalid("Malformed Bun package metadata"))?;
            if let Some(deps) = owned.remove(key) {
                if metadata["dependencies"] != deps {
                    return Err(invalid(
                        "Bun lock dependency map disagrees with installed package",
                    ));
                }
            } else {
                check_shared(metadata, &removed, modules)?;
            }
        }
        if !owned.is_empty() {
            return Err(invalid("Missing Bun package lock entry"));
        }
        // A stale lock cannot authorize removing another installed package's library.
        let mut others = nested(global)?;
        while let Some(path) = others.pop() {
            if removed.contains(&path) || path.ends_with(".bin") {
                continue;
            }
            check_shared(
                &read_manifest(&path.join("package.json"))?,
                &removed,
                modules,
            )?;
            others.extend(nested(&path)?);
        }
    }
    Ok(hoisted.into_iter().collect())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nearest_scoped_package_must_be_declared_and_safe() {
        let home = crate::install::TestHome::new();
        let modules = home.path().join("lib/node_modules");
        let tool = modules.join("fixture-tool");
        let dep = tool.join("node_modules/@scope/tool");
        let leaf = dep.join("node_modules/bar");
        fs::create_dir_all(&leaf).unwrap();
        let write = |dir: &Path, value: Value| {
            fs::write(dir.join("package.json"), value.to_string()).unwrap()
        };
        write(
            &tool,
            json!({"name":"fixture-tool","version":"1.2.3","dependencies":{"@scope/tool":"^1.2.3"}}),
        );
        write(
            &dep,
            json!({"name":"@scope/tool","version":"1.2.3","dependencies":{"bar":"~2.3.4"}}),
        );
        let valid = json!({"name":"bar","version":"2.3.4"});
        write(&leaf, valid.clone());
        assert!(resolve(&tool, &modules).unwrap().is_empty());
        for (key, value) in [
            ("scripts", json!({"postinstall":"echo needs-build"})),
            ("name", json!("foo")),
            ("version", json!("1.2.3")),
            ("dependencies", json!({"../foo":"1.2.3"})),
        ] {
            let mut bad = valid.clone();
            bad[key] = value;
            write(&leaf, bad);
            assert!(resolve(&tool, &modules).is_err(), "{key}");
        }
        write(&leaf, valid);
        let extra = tool.join("node_modules/foo");
        fs::create_dir(&extra).unwrap();
        assert!(resolve(&tool, &modules).is_err());
        fs::remove_dir(extra).unwrap();
        let outside = home.path().join("bar");
        fs::rename(&leaf, &outside).unwrap();
        std::os::unix::fs::symlink(outside, leaf).unwrap();
        assert!(resolve(&tool, &modules).is_err());
    }
}
