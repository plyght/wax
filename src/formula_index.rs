//! Equality indexes over a formula or cask slice.
//!
//! Each key keeps every match as indexes into the slice, in input order.
//! `find` returns the last one, which is the formula a `HashMap` insert of the
//! same slice used to keep. Callers that can accept any of several formulae
//! walk from the end, so the first candidate is that same formula.
use crate::api::{Cask, Formula};
use std::collections::HashMap;

pub struct FormulaIndex<'a> {
    formulae: &'a [Formula],
    name_index: HashMap<&'a str, Vec<usize>>,
    full_name_index: HashMap<&'a str, Vec<usize>>,
}

pub struct CaskIndex<'a> {
    casks: &'a [Cask],
    token_index: HashMap<&'a str, Vec<usize>>,
    full_token_index: HashMap<&'a str, Vec<usize>>,
}

impl<'a> FormulaIndex<'a> {
    pub fn new(formulae: &'a [Formula]) -> Self {
        let mut name_index: HashMap<&str, Vec<usize>> = HashMap::with_capacity(formulae.len());
        let mut full_name_index: HashMap<&str, Vec<usize>> = HashMap::with_capacity(formulae.len());
        for (i, formula) in formulae.iter().enumerate() {
            name_index.entry(formula.name.as_str()).or_default().push(i);
            full_name_index
                .entry(formula.full_name.as_str())
                .or_default()
                .push(i);
        }
        Self {
            formulae,
            name_index,
            full_name_index,
        }
    }

    pub fn find_name(&self, name: &str) -> Option<&'a Formula> {
        self.last(&self.name_index, name)
    }

    pub fn find_full_name(&self, name: &str) -> Option<&'a Formula> {
        self.last(&self.full_name_index, name)
    }

    /// Short name, else full name. Same winner as inserting `(full_name, name)`
    /// pairs into one map: a later short name replaces an earlier full name.
    pub fn find(&self, name: &str) -> Option<&'a Formula> {
        self.find_name(name).or_else(|| self.find_full_name(name))
    }

    /// Name matches, then full-name matches, both from the end of the catalog
    /// and without repeating a formula stored under both keys. The first item
    /// is the last catalog match, which is the one a last-wins `HashMap` kept.
    pub fn candidates(&self, name: &str) -> impl Iterator<Item = &'a Formula> + '_ {
        let names = self.name_index.get(name).map(Vec::as_slice).unwrap_or(&[]);
        let full = if names.is_empty() {
            self.full_name_index
                .get(name)
                .map(Vec::as_slice)
                .unwrap_or(&[])
        } else {
            &[]
        };
        names
            .iter()
            .rev()
            .chain(full.iter().rev())
            .filter_map(|&i| self.formulae.get(i))
    }

    pub fn contains_name(&self, name: &str) -> bool {
        self.name_index.contains_key(name)
    }

    pub fn contains_full_name(&self, name: &str) -> bool {
        self.full_name_index.contains_key(name)
    }

    fn last(&self, index: &HashMap<&'a str, Vec<usize>>, name: &str) -> Option<&'a Formula> {
        index
            .get(name)
            .and_then(|indexes| indexes.last())
            .and_then(|&i| self.formulae.get(i))
    }
}

impl<'a> CaskIndex<'a> {
    pub fn new(casks: &'a [Cask]) -> Self {
        let mut token_index: HashMap<&str, Vec<usize>> = HashMap::with_capacity(casks.len());
        let mut full_token_index: HashMap<&str, Vec<usize>> = HashMap::with_capacity(casks.len());
        for (i, cask) in casks.iter().enumerate() {
            token_index.entry(cask.token.as_str()).or_default().push(i);
            full_token_index
                .entry(cask.full_token.as_str())
                .or_default()
                .push(i);
        }
        Self {
            casks,
            token_index,
            full_token_index,
        }
    }

    pub fn contains(&self, name: &str) -> bool {
        self.token_index.contains_key(name) || self.full_token_index.contains_key(name)
    }

    pub fn contains_full_token(&self, name: &str) -> bool {
        self.full_token_index.contains_key(name)
    }

    /// Token, else full token. A later token replaces an earlier full token.
    pub fn find(&self, name: &str) -> Option<&'a Cask> {
        self.last(&self.token_index, name)
            .or_else(|| self.last(&self.full_token_index, name))
    }

    pub fn has_ruby(&self, name: &str) -> bool {
        self.find(name).is_some_and(|cask| cask.rb_path.is_some())
    }

    fn last(&self, index: &HashMap<&'a str, Vec<usize>>, name: &str) -> Option<&'a Cask> {
        index
            .get(name)
            .and_then(|indexes| indexes.last())
            .and_then(|&i| self.casks.get(i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn formula(name: &str, full_name: &str) -> Formula {
        formula_ver(name, full_name, "1.0")
    }

    fn formula_ver(name: &str, full_name: &str, version: &str) -> Formula {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "full_name": full_name,
            "homepage": "",
            "versions": {"stable": version, "bottle": false},
        }))
        .unwrap()
    }

    #[test]
    fn keeps_every_name_in_catalog_order() {
        let formulae = vec![
            formula("duplicate", "first/tap/duplicate"),
            formula("other", "other"),
            formula("duplicate", "second/tap/duplicate"),
        ];
        let index = FormulaIndex::new(&formulae);
        let versions: Vec<&str> = index
            .candidates("duplicate")
            .map(|formula| formula.full_name.as_str())
            .collect();
        assert_eq!(versions, ["second/tap/duplicate", "first/tap/duplicate"]);
        assert_eq!(
            index.find_name("duplicate").unwrap().full_name,
            "second/tap/duplicate"
        );
        assert_eq!(
            index.find("duplicate").unwrap().full_name,
            "second/tap/duplicate"
        );
        assert_eq!(
            index.find_full_name("second/tap/duplicate").unwrap().name,
            "duplicate"
        );
        assert!(index.find_name("missing").is_none());
        assert!(FormulaIndex::new(&[]).find_name("").is_none());
        assert!(!index.contains_name("missing"));
    }

    #[test]
    fn full_name_does_not_repeat_a_formula_already_named() {
        let formulae = vec![formula("pkg", "pkg")];
        let index = FormulaIndex::new(&formulae);
        assert_eq!(index.candidates("pkg").count(), 1);
    }

    fn cask(token: &str, full_token: &str) -> Cask {
        cask_ver(token, full_token, "1.0")
    }

    fn cask_ver(token: &str, full_token: &str, version: &str) -> Cask {
        serde_json::from_value(serde_json::json!({
            "token": token,
            "full_token": full_token,
            "name": [],
            "homepage": "",
            "version": version,
        }))
        .unwrap()
    }

    #[test]
    fn cask_find_keeps_the_last_token_and_does_not_require_a_scan() {
        let casks = vec![
            cask("app", "homebrew/cask/app"),
            cask("other", "other"),
            cask("app", "someone/tap/app"),
        ];
        let index = CaskIndex::new(&casks);
        assert_eq!(index.find("app").unwrap().full_token, "someone/tap/app");
        assert!(index.contains("homebrew/cask/app"));
        assert!(index.contains_full_token("someone/tap/app"));
        assert!(!index.contains("missing"));
        assert!(!index.has_ruby("app"));
        assert!(CaskIndex::new(&[]).find("app").is_none());
    }

    #[test]
    fn find_prefers_a_later_short_name_over_an_earlier_full_name() {
        let formulae = vec![formula("other", "pkg"), formula("pkg", "tap/pkg/pkg")];
        let index = FormulaIndex::new(&formulae);
        assert_eq!(index.find("pkg").unwrap().full_name, "tap/pkg/pkg");
    }

    #[test]
    fn matches_a_last_wins_hashmap_including_a_later_different_formula() {
        let formulae = vec![
            formula_ver("shared", "core/shared", "1.0"),
            formula_ver("shared", "tap-a/one/shared", "2.0"),
            formula_ver("other", "pkg", "3.0"),
            formula_ver("pkg", "tap/pkg/pkg", "4.0"),
            formula_ver("solo", "only/full/solo", "5.0"),
        ];
        let mut by_name = HashMap::new();
        let mut by_full = HashMap::new();
        for formula in &formulae {
            by_name.insert(formula.name.as_str(), formula.versions.stable.as_str());
            by_full.insert(formula.full_name.as_str(), formula.versions.stable.as_str());
        }
        let index = FormulaIndex::new(&formulae);
        for key in [
            "shared",
            "pkg",
            "other",
            "solo",
            "missing",
            "tap/pkg/pkg",
            "only/full/solo",
        ] {
            assert_eq!(
                index
                    .find_name(key)
                    .map(|formula| formula.versions.stable.as_str()),
                by_name.get(key).copied()
            );
            assert_eq!(
                index
                    .find_full_name(key)
                    .map(|formula| formula.versions.stable.as_str()),
                by_full.get(key).copied()
            );
            let map_find = by_name.get(key).or_else(|| by_full.get(key)).copied();
            assert_eq!(
                index
                    .find(key)
                    .map(|formula| formula.versions.stable.as_str()),
                map_find
            );
        }

        let shared: Vec<&str> = index
            .candidates("shared")
            .map(|formula| formula.versions.stable.as_str())
            .collect();
        assert_eq!(shared, ["2.0", "1.0"]);
        assert_eq!(
            index.candidates("pkg").next().unwrap().versions.stable,
            "4.0"
        );
        assert!(index
            .candidates("pkg")
            .all(|formula| formula.full_name != "pkg"));
        assert_eq!(
            index
                .candidates("only/full/solo")
                .map(|formula| formula.versions.stable.as_str())
                .collect::<Vec<_>>(),
            ["5.0"]
        );
        assert!(index.candidates("missing").next().is_none());

        let casks = vec![
            cask_ver("app", "homebrew/cask/app", "1"),
            cask_ver("app", "someone/tap/app", "2"),
            cask_ver("only", "full/only", "3"),
        ];
        let mut by_token = HashMap::new();
        let mut by_full_token = HashMap::new();
        for cask in &casks {
            by_token.insert(cask.token.as_str(), cask.version.as_str());
            by_full_token.insert(cask.full_token.as_str(), cask.version.as_str());
        }
        let casks_index = CaskIndex::new(&casks);
        for key in [
            "app",
            "only",
            "homebrew/cask/app",
            "someone/tap/app",
            "full/only",
            "missing",
        ] {
            let map = by_token
                .get(key)
                .or_else(|| by_full_token.get(key))
                .copied();
            assert_eq!(casks_index.find(key).map(|cask| cask.version.as_str()), map);
            assert_eq!(
                casks_index.contains(key),
                by_token.contains_key(key) || by_full_token.contains_key(key)
            );
        }

        let tapped = vec![
            formula_ver("wget", "wget", "core"),
            formula_ver("wget", "ampcode/tap/wget", "old"),
            formula_ver("wget", "ampcode/tap/wget", "new"),
            formula_ver("wget", "other/tap/wget", "side"),
        ];
        let tap = "ampcode/tap";
        let picked = FormulaIndex::new(&tapped)
            .candidates("wget")
            .find(|formula| {
                formula
                    .full_name
                    .strip_prefix(tap)
                    .is_some_and(|rest| rest.starts_with('/'))
            });
        let last_in_tap = tapped.iter().rev().find(|formula| {
            formula
                .full_name
                .strip_prefix(tap)
                .is_some_and(|rest| rest.starts_with('/'))
        });
        assert_eq!(
            picked.map(|formula| formula.versions.stable.as_str()),
            last_in_tap.map(|formula| formula.versions.stable.as_str())
        );
        assert_eq!(picked.unwrap().versions.stable, "new");
    }
}
