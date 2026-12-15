//! pnpm 11 owns a global group and its hash link, but not the shared store.
use super::*;
use crate::digest::sha256_digest_hex;
use serde_json::json;
use std::collections::BTreeSet;

fn exact_dir<'a>(dir: &Path, expected: impl IntoIterator<Item = &'a str>) -> Result<()> {
    safe_root(dir)?;
    let mut names: BTreeSet<_> = expected.into_iter().collect();
    for item in fs::read_dir(dir)? {
        if !item?.file_name().to_str().is_some_and(|s| names.remove(s)) {
            return Err(invalid(format!("Unrelated content in {}", dir.display())));
        }
    }
    if !names.is_empty() {
        return Err(invalid(format!(
            "Incomplete pnpm directory {}",
            dir.display()
        )));
    }
    Ok(())
}

// pnpm writes paths relative to three distinct bases: the group, node_modules,
// and each shim's parent. Require the actual spelling, not just the realpath.
fn relative_to(base: &Path, target: &Path) -> Result<PathBuf> {
    let common = base
        .ancestors()
        .find(|p| target.starts_with(p))
        .ok_or_else(|| invalid("No common pnpm path ancestor"))?;
    let mut path = PathBuf::new();
    for _ in base.ancestors().take_while(|p| *p != common) {
        path.push("..");
    }
    path.push(
        target
            .strip_prefix(common)
            .map_err(|_| invalid("Invalid pnpm path"))?,
    );
    Ok(path)
}

fn check_link(link: &Path, target: &Path) -> Result<()> {
    validate_entrypoint(link)?;
    let parent = link
        .parent()
        .ok_or_else(|| invalid("Missing pnpm link parent"))?;
    if fs::read_link(link)?.as_os_str() != relative_to(parent, target)?.as_os_str() {
        return Err(invalid("Unexpected pnpm link target"));
    }
    Ok(())
}

fn executable_file(path: &Path) -> Result<()> {
    safe_file(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if fs::metadata(path)?.mode() & 0o111 == 0 {
            return Err(invalid("Missing pnpm executable mode"));
        }
    }
    Ok(())
}

fn shim(path: &Path, target: &Path, node_path: Option<&str>) -> Result<()> {
    executable_file(path)?;
    let text = fs::read_to_string(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| invalid("Missing pnpm shim parent"))?;
    let relative = relative_to(parent, target)?;
    let rel = relative.display();
    let env = node_path
        .map(|value| {
            format!(
                r#"if [ -z "$NODE_PATH" ]; then
  export NODE_PATH="{value}"
else
  export NODE_PATH="{value}:$NODE_PATH"
fi
"#
            )
        })
        .unwrap_or_default();
    let suffix = format!(
        r#"{env}if [ -n "$exe" ] && [ -x "$basedir/node.exe" ]; then
  exec "$basedir/node.exe"  "$basedir_win/{rel}" "$@"
elif [ -x "$basedir/node" ]; then
  exec "$basedir/node"  "$basedir/{rel}" "$@"
elif command -v node >/dev/null 2>&1; then
  exec node  "$basedir/{rel}" "$@"
elif [ -n "$exe" ] && command -v node.exe >/dev/null 2>&1; then
  exec node.exe  "$basedir_win/{rel}" "$@"
else
  exec node  "$basedir/{rel}" "$@"
fi
# cmd-shim-target={}
"#,
        target.display()
    );
    // Pin the invariant pnpm 11 cmd-shim prologue (through `esac\n\n`).
    // Checking only the trailing target comment accepts edited shell code.
    if !text.strip_suffix(&suffix).is_some_and(|prefix| {
        sha256_digest_hex(prefix)
            == "fd9b53d6b52c384d25311b42431e5d10ce822c0f37bfdc3d436562493e2eec4b"
    }) {
        return Err(invalid(format!("Changed pnpm shim {}", path.display())));
    }
    Ok(())
}

// A local lock authenticates the archive, not the files currently in the store.
// Compare every file before importing; pnpm adds only the checked .bin shims.
fn check_payload(file: &Path, source: &Path) -> Result<()> {
    let mut pending = vec![source.to_owned()];
    let mut files = BTreeSet::new();
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if path == source.join("node_modules") {
                continue;
            }
            if entry.file_type()?.is_dir() {
                pending.push(path);
            } else if entry.file_type()?.is_file() {
                files.insert(path);
            } else {
                return Err(invalid("Unexpected pnpm payload link"));
            }
        }
    }
    let mut archive = tar::Archive::new(GzDecoder::new(File::open(file)?));
    let mut expected = [0; 8192];
    let mut actual = [0; 8192];
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.header().entry_type().is_dir() {
            continue;
        }
        let path = source.join(
            entry
                .path()?
                .strip_prefix("package")
                .map_err(|_| invalid("Invalid pnpm archive path"))?,
        );
        if !files.remove(&path) || fs::metadata(&path)?.len() != entry.size() {
            return Err(invalid("Missing or changed pnpm payload file"));
        }
        let mut installed = File::open(path)?;
        loop {
            let n = entry.read(&mut expected)?;
            if n == 0 {
                break;
            }
            installed.read_exact(&mut actual[..n])?;
            if actual[..n] != expected[..n] {
                return Err(invalid("Changed pnpm payload bytes"));
            }
        }
    }
    if !files.is_empty() {
        return Err(invalid("Unrelated files in pnpm payload"));
    }
    Ok(())
}

fn check_lock(
    group: &Path,
    package: &str,
    release: &str,
    spec: &str,
    source: &Path,
    engines: &Value,
) -> Result<String> {
    let lock = group.join("pnpm-lock.yaml");
    let inner = group.join("node_modules/.pnpm/lock.yaml");
    safe_file(&lock)?;
    safe_file(&inner)?;
    let text = fs::read_to_string(lock)?;
    if fs::read_to_string(inner)? != text {
        return Err(invalid("pnpm installed and requested locks disagree"));
    }
    let (resolved, resolution) = if let Some(local) = spec.strip_prefix("file:") {
        let file = Path::new(local);
        if !file.is_absolute() || file.canonicalize()? != file {
            return Err(invalid("Expected canonical pnpm artifact"));
        }
        tar_manifest(file)?;
        check_payload(file, source)?;
        let resolved = format!("file:{}", relative_to(group, file)?.display());
        let integrity = sha512_integrity(file)?;
        let resolution =
            format!("{{integrity: {integrity}, tarball: {resolved}}}\n    version: {release}");
        (resolved, resolution)
    } else {
        if spec.strip_prefix(['~', '^']).unwrap_or(spec) != release {
            return Err(invalid("pnpm dependency specifier disagrees with version"));
        }
        let integrity = text
            .lines()
            .find_map(|line| {
                line.strip_prefix("    resolution: {integrity: sha512-")?
                    .strip_suffix('}')
            })
            .ok_or_else(|| invalid("Missing pnpm registry integrity"))?;
        if integrity.len() != 88
            || !integrity.ends_with("==")
            || !integrity
                .bytes()
                .take(86)
                .all(|b| b.is_ascii_alphanumeric() || b"+/".contains(&b))
        {
            return Err(invalid("Malformed pnpm registry integrity"));
        }
        (
            release.to_owned(),
            format!("{{integrity: sha512-{integrity}}}"),
        )
    };
    let id = format!("{package}@{resolved}");
    let quote = if package.starts_with('@') { "'" } else { "" };
    let engine_line = match engines {
        Value::Null => String::new(),
        Value::Object(map) if map.len() == 1 => {
            let node = engines["node"]
                .as_str()
                .filter(|s| {
                    !s.is_empty()
                        && s.bytes()
                            .all(|b| b.is_ascii_digit() || b" .xX*<>=~^|-".contains(&b))
                })
                .ok_or_else(|| invalid("Unsupported pnpm Node engine range"))?;
            let quoted = format!("    engines: {{node: '{node}'}}\n");
            if text.contains(&quoted) {
                quoted
            } else {
                format!("    engines: {{node: {node}}}\n")
            }
        }
        _ => return Err(invalid("Unsupported pnpm engines")),
    };
    // Match the whole dependency-free v9 lock. Do not silently accept extra
    // importers, dependency rows, builds, duplicate keys or YAML indirection.
    let expected = format!(
        "lockfileVersion: '9.0'

settings:
  autoInstallPeers: true
  excludeLinksFromLockfile: false

importers:

  .:
    dependencies:
      {quote}{package}{quote}:
        specifier: {spec}
        version: {resolved}

packages:

  {quote}{id}{quote}:
    resolution: {resolution}
{engine_line}    hasBin: true

snapshots:

  {quote}{id}{quote}: {{}}
"
    );
    if text != expected {
        return Err(invalid("Unsupported or inconsistent pnpm group lock"));
    }
    Ok(id)
}

fn hash_link(group: &Path, package: &str, layout: &Value) -> Result<PathBuf> {
    let registries = layout["registries"]
        .as_object()
        .filter(|r| r.contains_key("default") && r.values().all(Value::is_string))
        .ok_or_else(|| invalid("Missing pnpm registries"))?;
    let mut pairs: Vec<_> = registries.iter().collect();
    pairs.sort_by_key(|(key, _)| *key);
    let hash = sha256_digest_hex(serde_json::to_vec(&([package], pairs))?);
    let link = group.with_file_name(hash);
    check_link(&link, group)?;
    Ok(link)
}

fn check_neighbors(root: &Path, package: &Package, source: &Path) -> Result<()> {
    let group = &package.payloads[0];
    for item in fs::read_dir(root.join("global/v11"))? {
        let path = item?.path();
        if package.payloads.contains(&path) {
            continue;
        }
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_symlink() && path.canonicalize()?.starts_with(group) {
            return Err(invalid("Duplicate pnpm group link"));
        }
        if meta.is_dir() {
            let other = read_manifest(&path.join("package.json"))?;
            if other["dependencies"].get(&package.name).is_some()
                || package
                    .bins
                    .keys()
                    .any(|bin| path.join("node_modules/.bin").join(bin).exists())
            {
                return Err(invalid("Ambiguous pnpm package or bin ownership"));
            }
        }
    }
    for item in fs::read_dir(root.join("bin"))? {
        let path = item?.path();
        if package.bins.values().any(|p| *p == path) {
            continue;
        }
        let canonical = path.canonicalize()?;
        if canonical.starts_with(source) || canonical.starts_with(group) {
            return Err(invalid("Unclaimed link into pnpm package"));
        }
        if fs::symlink_metadata(&path)?.is_file() {
            let mut bytes = Vec::new();
            File::open(path)?.take(65536).read_to_end(&mut bytes)?;
            let text = String::from_utf8_lossy(&bytes);
            if text.contains(&format!(
                "global/v11/{}/",
                group.file_name().unwrap_or_default().to_string_lossy()
            )) || text.contains(&*source.to_string_lossy())
            {
                return Err(invalid("Unclaimed pnpm shim"));
            }
        }
    }
    Ok(())
}

struct Installation {
    package: Package,
    source: PathBuf,
    targets: BTreeMap<String, PathBuf>,
}

fn inspect(root: &Path, entry: &Path) -> Result<Installation> {
    safe_root(root)?;
    let global = root.join("global/v11");
    if entry.parent() != Some(root.join("bin").as_path()) {
        return Err(invalid("Expected a pnpm ROOT/bin shim"));
    }
    executable_file(entry)?;
    let text = fs::read_to_string(entry)?;
    let group = text
        .lines()
        .last()
        .and_then(|s| s.strip_prefix("# cmd-shim-target="))
        .and_then(|s| Path::new(s).strip_prefix(&global).ok())
        .and_then(|p| p.components().next())
        .and_then(|c| c.as_os_str().to_str())
        .ok_or_else(|| invalid("No pnpm v11 group in shim"))?;
    if !regex::Regex::new("^[0-9a-f]+-[0-9a-f]+-[0-9a-f]{16}$")
        .map_err(|e| invalid(e.to_string()))?
        .is_match(group)
    {
        return Err(invalid("Unexpected pnpm group name"));
    }
    let group = global.join(group);
    exact_dir(&group, ["package.json", "pnpm-lock.yaml", "node_modules"])?;
    let receipt = read_manifest(&group.join("package.json"))?;
    let (alias, spec) = receipt["dependencies"]
        .as_object()
        .and_then(|deps| deps.iter().next())
        .and_then(|(key, val)| Some((key.as_str(), val.as_str()?)))
        .ok_or_else(|| invalid("Missing pnpm global dependency"))?;
    name(alias)?;
    if receipt != json!({"dependencies":{(alias):spec}}) {
        return Err(invalid("Only single-package pnpm groups are supported"));
    }
    let modules = group.join("node_modules");
    let (scope, leaf) = alias.split_once('/').unwrap_or(("@", alias));
    let scoped = scope != "@";
    exact_dir(
        &modules,
        [
            ".bin",
            ".modules.yaml",
            ".package-map.json",
            ".pnpm",
            if scoped { scope } else { leaf },
        ],
    )?;
    if scoped {
        exact_dir(&modules.join(scope), [leaf])?;
    }
    exact_dir(&modules.join(".pnpm"), ["lock.yaml"])?;
    let layout = read_manifest(&modules.join(".modules.yaml"))?;
    if layout["layoutVersion"] != 5
        || layout["nodeLinker"] != "isolated"
        || !layout["packageManager"]
            .as_str()
            .is_some_and(|s| s.starts_with("pnpm@11."))
        || layout["pendingBuilds"] != json!([])
    {
        return Err(invalid("Unsupported pnpm layout or pending builds"));
    }
    let hash = hash_link(&group, alias, &layout)?;
    let store = Path::new(
        layout["storeDir"]
            .as_str()
            .ok_or_else(|| invalid("Missing pnpm store"))?,
    );
    safe_root(store)?;
    let links = store.join("links");
    if !store.ends_with("v11")
        || store.starts_with(&global)
        || layout["virtualStoreDir"] != json!(relative_to(&modules, &links)?)
    {
        return Err(invalid("Unexpected pnpm store layout"));
    }
    let pointer = modules.join(alias);
    validate_entrypoint(&pointer)?;
    let source = pointer.canonicalize()?;
    safe_root(&source)?;
    check_link(&pointer, &source)?;
    let installed = read_manifest(&source.join("package.json"))?;
    let (name, version, mappings) = manifest(&installed)?;
    if name != alias
        || installed
            .get("dependencies")
            .is_some_and(|v| v != &json!({}))
    {
        return Err(invalid(
            "Expected dependency-free pnpm package matching the group",
        ));
    }
    let prefix = links.join(scope).join(leaf).join(&version);
    let digest = source
        .strip_prefix(&prefix)
        .ok()
        .and_then(|p| p.components().next())
        .and_then(|c| c.as_os_str().to_str())
        .ok_or_else(|| invalid("Package outside pnpm store"))?;
    let store_modules = prefix.join(digest).join("node_modules");
    if digest.len() != 64
        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        || source != store_modules.join(alias)
    {
        return Err(invalid("Invalid pnpm store package path"));
    }
    tree(&source, &source)?;
    let id = check_lock(
        &group,
        alias,
        &version,
        spec,
        &source,
        &installed["engines"],
    )?;
    let map = read_manifest(&modules.join(".package-map.json"))?;
    if map
        != json!({"packages": {
            ".": {"url":"..", "dependencies":{(alias):id}},
            (&id): {"url":relative_to(&modules, &source)?, "dependencies":{(alias):id}}
        }})
    {
        return Err(invalid("pnpm package map disagrees with group"));
    }
    let local = source.join("node_modules");
    exact_dir(&local, [".bin"])?;
    for base in [&modules, &local] {
        exact_dir(&base.join(".bin"), mappings.keys().map(String::as_str))?;
    }
    let node_path = format!(
        "{}:{}:{}/.pnpm/node_modules",
        local.display(),
        store_modules.display(),
        modules.display()
    );
    let mut bins = BTreeMap::new();
    let mut targets = BTreeMap::new();
    for (bin, target) in mappings {
        let target: PathBuf = target
            .components()
            .filter(|c| *c != Component::CurDir)
            .collect();
        let real = source.join(&target);
        executable_file(&real)?;
        const NODE: &[u8] = b"#!/usr/bin/env node\n";
        let mut head = [0; NODE.len()];
        File::open(&real)?.read_exact(&mut head)?;
        if head != NODE
            || target.starts_with("node_modules")
            || !target
                .to_string_lossy()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
        {
            return Err(invalid("Expected a plain pnpm Node script"));
        }
        let outer = root.join("bin").join(&bin);
        shim(&outer, &pointer.join(&target), None)?;
        for base in [&modules, &local] {
            shim(&base.join(".bin").join(&bin), &real, Some(&node_path))?;
        }
        targets.insert(bin.clone(), target);
        bins.insert(bin, outer);
    }
    if !bins.values().any(|p| p == entry) {
        return Err(invalid("Selected shim is not a pnpm bin"));
    }
    let package = Package {
        manager: Manager::Pnpm,
        name,
        version,
        root: root.to_owned(),
        bins,
        payloads: vec![group, hash],
        metadata: Vec::new(),
        backend: backend(Manager::Pnpm)?,
    };
    check_neighbors(root, &package, &source)?;
    Ok(Installation {
        package,
        source,
        targets,
    })
}

pub(super) fn discover(root: &Path, entry: &Path) -> Result<Package> {
    Ok(inspect(root, entry)?.package)
}

fn checked(package: &Package) -> Result<Installation> {
    let entry = package
        .bins
        .values()
        .next()
        .ok_or_else(|| invalid("No pnpm shim"))?;
    let installation = inspect(&package.root, entry)?;
    let current = &installation.package;
    if current.name != package.name
        || current.version != package.version
        || current.bins != package.bins
        || current.payloads != package.payloads
        || current.backend != package.backend
        || !package.metadata.is_empty()
    {
        return Err(invalid("pnpm package changed since discovery"));
    }
    Ok(installation)
}

pub(in crate::tool_sources) fn executable(package: &Package, name: &str) -> Result<PathBuf> {
    let installation = checked(package)?;
    let target = installation
        .targets
        .get(name)
        .ok_or_else(|| invalid("Unknown pnpm bin"))?;
    Ok(installation.source.join(target))
}

pub(super) fn import(package: &Package, destination: &Path) -> Result<()> {
    empty_destination(destination)?;
    let installation = checked(package)?;
    if destination.starts_with(&package.root) || destination.starts_with(&installation.source) {
        return Err(invalid("Overlapping pnpm import destination"));
    }
    let copied = destination.join("package");
    copy_tree(&installation.source, &copied)?;
    // The only allowed node_modules content is pnpm's own generated shims.
    fs::remove_dir_all(copied.join("node_modules"))?;
    let bins = destination.join("bin");
    fs::create_dir(&bins)?;
    for (bin, target) in installation.targets {
        link(&Path::new("../package").join(target), &bins.join(bin))?;
    }
    Ok(())
}
