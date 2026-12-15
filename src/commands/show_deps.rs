use crate::adopt;
use crate::cache::Cache;
use crate::error::{Result, WaxError};
use console::style;
use std::collections::{HashMap, HashSet};

fn core_covers_query<'a>(
    index: &HashMap<&str, &'a crate::api::Formula>,
    name: &'a str,
    tree: bool,
) -> bool {
    let mut pending = vec![name];
    let mut seen = HashSet::new();
    while let Some(key) = pending.pop() {
        let Some(item) = index.get(key) else {
            return false;
        };
        if tree && seen.insert(key) {
            pending.extend(item.dependencies.iter().flatten().map(String::as_str));
        }
    }
    true
}

pub async fn deps(cache: &Cache, formula: &str, tree: bool, installed: bool) -> Result<()> {
    let catalog = crate::ui::Stage::new("deps.catalog");
    let mut formulae = cache.query_formulae().await?;
    drop(catalog);
    let build = crate::ui::Stage::new("deps.map");
    let mut formula_index: HashMap<_, _> =
        formulae.iter().map(|f| (f.full_name.as_str(), f)).collect();
    drop(build);
    if !core_covers_query(&formula_index, formula, tree) {
        drop(formula_index);
        cache.append_taps(&mut formulae, None).await?;
        formula_index = formulae
            .iter()
            .map(|f| (f.name.as_str(), f))
            .chain(formulae.iter().map(|f| (f.full_name.as_str(), f)))
            .collect();
    }
    let _lookup = crate::ui::Stage::new("deps.lookup_and_output");

    let target = formula_index
        .get(formula)
        .ok_or_else(|| WaxError::FormulaNotFound(formula.to_string()))?;

    let installed_names: HashSet<String> = if installed {
        adopt::sync_formulae().await?.into_keys().collect()
    } else {
        HashSet::new()
    };

    let deps = target.dependencies.as_deref().unwrap_or_default();
    let filtered: Vec<&str> = if installed {
        deps.iter()
            .filter(|d| installed_names.contains(*d))
            .map(|d| d.as_str())
            .collect()
    } else {
        deps.iter().map(|d| d.as_str()).collect()
    };

    if filtered.is_empty() {
        println!("{} has no dependencies", style(formula).magenta());
        return Ok(());
    }

    if tree {
        println!("{}", style(formula).magenta().bold());
        print_dep_tree(&filtered, &formula_index, &mut HashSet::new(), "", true);
    } else {
        for dep in &filtered {
            println!("{}", style(dep).cyan());
        }
    }

    Ok(())
}

fn print_dep_tree(
    deps: &[&str],
    formula_index: &HashMap<&str, &crate::api::Formula>,
    seen: &mut HashSet<String>,
    prefix: &str,
    last_group: bool,
) {
    let _ = last_group;
    for (i, dep) in deps.iter().enumerate() {
        let is_last = i == deps.len() - 1;
        let connector = if is_last { "└─ " } else { "├─ " };
        let already_seen = seen.contains(*dep);

        print!("{}{}", prefix, connector);

        if already_seen {
            println!("{} {}", style(dep).cyan(), style("(already shown)").dim());
            continue;
        }

        println!("{}", style(dep).cyan());
        seen.insert(dep.to_string());

        if let Some(formula) = formula_index.get(*dep) {
            let child_deps: Vec<&str> = formula
                .dependencies
                .as_deref()
                .unwrap_or_default()
                .iter()
                .map(|d| d.as_str())
                .collect();

            if !child_deps.is_empty() {
                let extension = if is_last { "   " } else { "│  " };
                let new_prefix = format!("{}{}", prefix, extension);
                print_dep_tree(&child_deps, formula_index, seen, &new_prefix, is_last);
            }
        }
    }
}
