use crate::cache::Cache;
#[cfg(not(target_os = "windows"))]
use crate::cask::CaskState;
use crate::error::Result;
#[cfg(not(target_os = "windows"))]
use crate::install::InstallState;
use console::style;
use tracing::instrument;

#[cfg(target_os = "windows")]
use crate::package_spec::Ecosystem;
#[cfg(target_os = "windows")]
use crate::remote_search::{
    collect_remote_hits, dedupe_remote_by_speed, print_remote_hits, windows_search_plan,
};

#[instrument(skip(cache))]
pub async fn search(cache: &Cache, query: &str) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        search_windows(cache, query).await
    }
    #[cfg(not(target_os = "windows"))]
    {
        search_unix(cache, query).await
    }
}

#[cfg(target_os = "windows")]
async fn search_windows(cache: &Cache, query: &str) -> Result<()> {
    let (eco_filter, q) = crate::package_spec::parse_search_query(query);
    crate::error::reject_brew_ecosystem(eco_filter)?;
    let q = q.trim();
    if q.is_empty() {
        println!("empty search query");
        return Ok(());
    }

    let plan = windows_search_plan(eco_filter);
    let remote_hits = if plan.include_scoop || plan.include_choco || plan.include_winget {
        let hits = collect_remote_hits(
            cache,
            q,
            plan.include_scoop,
            plan.include_choco,
            plan.include_winget,
        )
        .await?;
        dedupe_remote_by_speed(hits)
    } else {
        Vec::new()
    };

    if remote_hits.is_empty() {
        println!("no results for '{query}'");
        return Ok(());
    }

    if let Some(eco) = eco_filter {
        println!(
            "{}",
            style(format!(
                "Filtered to {} only (drop the prefix to search Scoop, winget, and Chocolatey)",
                eco.label()
            ))
            .dim()
        );
    }

    let remote_section = match eco_filter {
        Some(Ecosystem::Scoop) => "Scoop Main",
        Some(Ecosystem::Winget) => "winget-pkgs",
        Some(Ecosystem::Chocolatey) => "Chocolatey",
        _ => "Windows catalogues (scoop, winget, choco)",
    };
    print_remote_hits(&remote_hits, remote_section);

    Ok(())
}

#[cfg(not(target_os = "windows"))]
struct UnixSearchResults<'a> {
    formula_matches: Vec<(&'a crate::api::Formula, i32)>,
    tap_matches: Vec<(&'a crate::api::Formula, i32)>,
    cask_matches: Vec<(&'a crate::api::Cask, i32)>,
}

#[cfg(not(target_os = "windows"))]
fn keep_top<'a, T>(
    matches: &mut Vec<(&'a T, i32)>,
    item: &'a T,
    score: i32,
    limit: usize,
    name: impl Fn(&T) -> &str,
) {
    // Insert after equal keys to preserve catalogue order, even at the cutoff.
    let index = matches.partition_point(|&(other, rank)| {
        rank > score || (rank == score && name(other) <= name(item))
    });
    if index < limit {
        if matches.len() == limit {
            matches.pop();
        }
        matches.insert(index, (item, score));
    }
}

#[cfg(not(target_os = "windows"))]
fn find_unix_matches<'a>(
    formulae: &'a [crate::api::Formula],
    casks: &'a [crate::api::Cask],
    query: &str,
) -> UnixSearchResults<'a> {
    let mut matcher = crate::catalog_match::CatalogMatcher::new(query);
    let mut formula_matches = Vec::with_capacity(20);
    let mut tap_matches = Vec::with_capacity(10);
    let mut cask_matches = Vec::with_capacity(20);
    for f in formulae {
        let is_tap = f.full_name.contains('/') && !f.full_name.starts_with("homebrew/");
        let names = std::iter::once(f.name.as_str()).chain(is_tap.then_some(f.full_name.as_str()));
        if let Some(score) = matcher.score(names, f.desc.as_deref()) {
            if is_tap {
                keep_top(&mut tap_matches, f, score, 10, |f| &f.full_name);
            } else {
                keep_top(&mut formula_matches, f, score, 20, |f| &f.name);
            }
        }
    }
    for c in casks {
        let names = std::iter::once(c.token.as_str()).chain(c.name.iter().map(String::as_str));
        if let Some(score) = matcher.score(names, c.desc.as_deref()) {
            keep_top(&mut cask_matches, c, score, 20, |c| &c.token);
        }
    }

    UnixSearchResults {
        formula_matches,
        tap_matches,
        cask_matches,
    }
}

#[cfg(not(target_os = "windows"))]
fn print_unix_results(
    results: &UnixSearchResults,
    installed_packages: &std::collections::HashMap<String, crate::install::InstalledPackage>,
    installed_casks: &std::collections::HashMap<String, crate::cask::InstalledCask>,
    query: &str,
) {
    let total =
        results.formula_matches.len() + results.tap_matches.len() + results.cask_matches.len();

    if total == 0 {
        println!("no results for '{}'", query);
        return;
    }

    println!();
    for &(formula, _) in &results.formula_matches {
        print_formula(
            formula,
            installed_packages.contains_key(&formula.name),
            &formula.name,
        );
    }

    for &(formula, _) in &results.tap_matches {
        print_formula(
            formula,
            installed_packages.contains_key(&formula.name),
            &formula.full_name,
        );
    }

    for &(cask, _) in &results.cask_matches {
        print_cask(cask, installed_casks.contains_key(&cask.token));
    }

    let mut parts = Vec::new();
    if !results.formula_matches.is_empty() {
        parts.push(format!(
            "{} {}",
            results.formula_matches.len(),
            if results.formula_matches.len() == 1 {
                "formula"
            } else {
                "formulae"
            }
        ));
    }
    if !results.tap_matches.is_empty() {
        parts.push(format!("{} from taps", results.tap_matches.len()));
    }
    if !results.cask_matches.is_empty() {
        parts.push(format!(
            "{} {}",
            results.cask_matches.len(),
            if results.cask_matches.len() == 1 {
                "cask"
            } else {
                "casks"
            }
        ));
    }
    println!("\n{}", style(parts.join(", ")).dim());
}

#[cfg(not(target_os = "windows"))]
async fn search_unix(cache: &Cache, raw_query: &str) -> Result<()> {
    let (eco_filter, parsed) = crate::package_spec::parse_search_query(raw_query);
    let query = parsed.trim();
    if query.is_empty() {
        println!("empty search query");
        return Ok(());
    }
    if let Some(eco) = eco_filter {
        if eco != crate::package_spec::Ecosystem::Brew {
            println!(
                "{}",
                style(format!(
                    "{}/ packages are only available on Windows; searching Homebrew instead is not possible for this prefix",
                    eco.label()
                ))
                .dim()
            );
            return Ok(());
        }
    }

    cache.ensure_fresh().await?;

    let catalog = crate::ui::Stage::new("search.catalog");
    let mut formulae = cache.query_formulae().await?;
    let mut casks = cache.load_casks().await?;
    cache.append_taps(&mut formulae, Some(&mut casks)).await?;
    drop(catalog);

    let installed = crate::ui::Stage::new("search.installed");
    let state = InstallState::new()?;
    let installed_packages = state.load().await?;
    let cask_state = CaskState::new()?;
    let installed_casks = cask_state.load().await?;
    drop(installed);

    let matching = crate::ui::Stage::new("search.match");
    let results = find_unix_matches(&formulae, &casks, query);
    drop(matching);
    let output = crate::ui::Stage::new("search.output");
    print_unix_results(&results, &installed_packages, &installed_casks, query);
    drop(output);
    let _cleanup = crate::ui::Stage::new("search.cleanup");
    drop(results);
    drop((formulae, casks));

    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn print_formula(formula: &crate::api::Formula, is_installed: bool, display_name: &str) {
    let desc = formula.desc.as_deref().unwrap_or("");
    let installed_suffix = if is_installed { " · installed" } else { "" };
    let status_label = if formula.disabled {
        format!(" {}", style("[disabled]").red())
    } else if formula.deprecated {
        format!(" {}", style("[deprecated]").yellow())
    } else {
        String::new()
    };
    println!(
        "{} · {}{}{}",
        style(display_name).magenta(),
        style(&formula.versions.stable).dim(),
        style(installed_suffix).dim(),
        status_label
    );
    if !desc.is_empty() {
        println!("  {}", desc);
    }
}

#[cfg(not(target_os = "windows"))]
fn print_cask(cask: &crate::api::Cask, is_installed: bool) {
    let desc = cask.desc.as_deref().unwrap_or("");
    let installed_suffix = if is_installed { " · installed" } else { "" };
    let status_label = if cask.disabled {
        format!(" {}", style("[disabled]").red())
    } else if cask.deprecated {
        format!(" {}", style("[deprecated]").yellow())
    } else {
        String::new()
    };
    println!(
        "{} {} · {}{}{}",
        style(&cask.token).magenta(),
        style("(cask)").yellow(),
        style(&cask.version).dim(),
        style(installed_suffix).dim(),
        status_label
    );
    if !desc.is_empty() {
        println!("  {}", desc);
    }
}

#[cfg(all(test, not(target_os = "windows")))]
mod tests {
    use super::*;
    use crate::api::{Cask, Formula};

    fn formula(name: &str, full_name: &str, desc: Option<&str>) -> Formula {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "full_name": full_name,
            "desc": desc,
            "homepage": "https://example.invalid",
            "versions": {"stable": "1.0.0", "bottle": true},
            "installed": null,
            "dependencies": null,
            "build_dependencies": null,
            "bottle": null,
            "keg_only": null,
            "keg_only_reason": null,
            "deprecation_reason": null,
            "disable_reason": null,
        }))
        .expect("formula fixture")
    }

    fn cask(token: &str, names: &[&str], desc: Option<&str>) -> Cask {
        Cask {
            token: token.to_string(),
            full_token: format!("homebrew/cask/{token}"),
            name: names.iter().map(|n| n.to_string()).collect(),
            desc: desc.map(|d| d.to_string()),
            homepage: "https://example.invalid".to_string(),
            version: "1.0.0".to_string(),
            deprecated: false,
            disabled: false,
            rb_path: None,
        }
    }

    #[test]
    fn late_exact_hit_displaces_last_tie_without_reordering_duplicates() {
        let mut casks: Vec<_> = (0..21).map(|_| cask("anaconda", &[], None)).collect();
        casks.push(cask("zzz-conda-tool", &["Anaconda", "Conda"], None));
        let results = find_unix_matches(&[], &casks, " CONDA ");
        assert_eq!(results.cask_matches.len(), 20);
        assert_eq!(results.cask_matches[0].0.token, "zzz-conda-tool");
        assert!(std::ptr::eq(results.cask_matches[19].0, &casks[18]));
    }

    #[test]
    fn cask_display_name_can_outrank_the_token() {
        // "anaconda" merely contains "conda" (850) while the display name "conda"
        // is an exact hit (1000); the exact hit must win the ordering.
        let casks = vec![
            cask("anaconda", &["Anaconda"], None),
            cask("zzz-conda-tool", &["conda"], None),
        ];
        let results = find_unix_matches(&[], &casks, "conda");
        assert_eq!(results.cask_matches.len(), 2);
        assert_eq!(results.cask_matches[0].0.token, "zzz-conda-tool");
    }

    #[test]
    fn exact_formula_name_sorts_above_substring_match() {
        let formulae = vec![
            formula("aaa-ripgrep-all", "aaa-ripgrep-all", None),
            formula("ripgrep", "ripgrep", None),
        ];
        let results = find_unix_matches(&formulae, &[], "ripgrep");
        assert_eq!(results.formula_matches[0].0.name, "ripgrep");
    }

    #[test]
    fn tap_formulae_are_separated_from_core_formulae() {
        let formulae = vec![
            formula("ripgrep", "ripgrep", None),
            formula("ripgrep", "plyght/tap/ripgrep", None),
        ];
        let results = find_unix_matches(&formulae, &[], "ripgrep");
        assert_eq!(results.formula_matches.len(), 1);
        assert_eq!(results.formula_matches[0].0.full_name, "ripgrep");
        assert_eq!(results.tap_matches.len(), 1);
        assert_eq!(results.tap_matches[0].0.full_name, "plyght/tap/ripgrep");
    }

    #[test]
    fn tap_formula_matches_on_full_name_only() {
        let formulae = vec![formula("wax", "plyght/tap/wax", None)];
        let results = find_unix_matches(&formulae, &[], "plyght/tap");
        assert_eq!(results.tap_matches.len(), 1);
    }

    #[test]
    fn empty_query_matches_nothing_at_all() {
        let formulae = vec![formula("ripgrep", "ripgrep", Some("search tool"))];
        let casks = vec![cask("firefox", &["Firefox"], Some("browser"))];
        let results = find_unix_matches(&formulae, &casks, "");
        assert!(results.formula_matches.is_empty());
        assert!(results.cask_matches.is_empty());
        assert!(results.tap_matches.is_empty());
    }

    #[test]
    fn description_only_matches_are_ranked_below_name_matches() {
        let formulae = vec![
            formula("unrelated", "unrelated", Some("a ripgrep clone")),
            formula("ripgrep", "ripgrep", None),
        ];
        let results = find_unix_matches(&formulae, &[], "ripgrep");
        assert_eq!(results.formula_matches.len(), 2);
        assert_eq!(results.formula_matches[0].0.name, "ripgrep");
    }

    #[test]
    fn formula_results_are_capped_at_twenty() {
        let formulae: Vec<_> = (0..30)
            .map(|i| {
                let name = format!("ripgrep-{i:02}");
                formula(&name, &name, None)
            })
            .collect();
        let results = find_unix_matches(&formulae, &[], "ripgrep");
        assert_eq!(results.formula_matches.len(), 20);
    }
}
