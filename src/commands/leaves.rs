use crate::adopt;
use crate::cache::Cache;
use crate::error::Result;
use crate::formula_index::FormulaIndex;
use console::style;
use std::collections::HashSet;

pub async fn leaves(cache: &Cache) -> Result<()> {
    let installed = adopt::sync_formulae().await?;

    if installed.is_empty() {
        println!("no packages installed");
        return Ok(());
    }

    let installed_names: HashSet<String> = installed.keys().cloned().collect();

    // Collect all packages that are depended on by other installed packages
    let formulae = cache.load_all_formulae().await?;
    let formula_index = FormulaIndex::new(&formulae);
    let mut depended_on: HashSet<&str> = HashSet::new();

    for name in &installed_names {
        if let Some(formula) = formula_index.find_name(name) {
            if let Some(deps) = &formula.dependencies {
                for dep in deps {
                    depended_on.insert(dep.as_str());
                }
            }
        }
    }

    let mut leaves: Vec<&str> = installed_names
        .iter()
        .filter(|name| !depended_on.contains(name.as_str()))
        .map(|s| s.as_str())
        .collect();

    leaves.sort_unstable();

    if leaves.is_empty() {
        println!("no leaf packages (all packages are dependencies of others)");
    } else {
        for name in leaves {
            if let Some(pkg) = installed.get(name) {
                println!(
                    "{}  {}",
                    style(name).magenta(),
                    style(format!("@{}", pkg.version)).dim()
                );
            }
        }
    }

    Ok(())
}
