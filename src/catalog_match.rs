//! Shared catalogue search scoring (Homebrew names, Scoop/winget/choco ids).

pub fn catalog_match_score(name: &str, query: &str) -> Option<i32> {
    name_score(name, &query.trim().to_lowercase(), &mut String::new())
}

fn lowercase<'a>(text: &'a str, scratch: &'a mut String) -> &'a str {
    if !text.is_ascii() {
        // Unicode lowercasing can expand characters and depend on surrounding text.
        *scratch = text.to_lowercase();
    } else if text.bytes().any(|b| b.is_ascii_uppercase()) {
        scratch.clear();
        scratch.push_str(text);
        scratch.make_ascii_lowercase();
    } else {
        return text;
    }
    scratch
}

fn name_score(name: &str, query: &str, scratch: &mut String) -> Option<i32> {
    if query.is_empty() {
        return None;
    }
    let name = lowercase(name, scratch);
    match name.find(query)? {
        0 if name.len() == query.len() => Some(1000),
        0 => Some(900),
        _ => Some(850),
    }
}

#[cfg(not(target_os = "windows"))]
pub struct CatalogMatcher {
    query: String,
    spaced: Option<String>,
    scratch: String,
}

#[cfg(not(target_os = "windows"))]
impl CatalogMatcher {
    pub fn new(query: &str) -> Self {
        let query = query.trim().to_lowercase();
        let spaced = query.contains('-').then(|| query.replace('-', " "));
        Self {
            query,
            spaced,
            scratch: String::new(),
        }
    }

    pub fn score<'a>(
        &mut self,
        names: impl IntoIterator<Item = &'a str>,
        desc: Option<&str>,
    ) -> Option<i32> {
        let best = names
            .into_iter()
            .filter_map(|name| name_score(name, &self.query, &mut self.scratch))
            .max();
        if best.is_some() || self.query.is_empty() {
            return best;
        }
        let desc = lowercase(desc?, &mut self.scratch);
        if desc.contains(&self.query) {
            Some(300)
        } else {
            desc.contains(self.spaced.as_deref()?).then_some(250)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_os = "windows"))]
    fn match_score(name: &str, desc: Option<&str>, query: &str) -> Option<i32> {
        CatalogMatcher::new(query).score([name], desc)
    }

    #[test]
    fn unicode_lowercase_preserves_expansion_and_final_sigma() {
        assert_eq!(catalog_match_score("İ", "i\u{307}"), Some(1000));
        assert_eq!(catalog_match_score("ος", " ΟΣ "), Some(1000));
    }

    #[test]
    #[cfg(not(target_os = "windows"))]
    fn reused_matcher_prefers_literal_over_spaced_description() {
        let mut matcher = CatalogMatcher::new(" CAFÉ-TOOL ");
        assert_eq!(matcher.score(["rg"], Some("CAFÉ TOOL")), Some(250));
        assert_eq!(matcher.score(["rg"], Some("café-tool")), Some(300));
        assert_eq!(matcher.score(["rg"], Some("TOOL")), None);
    }

    #[test]
    fn rejects_loose_matches() {
        assert!(catalog_match_score("antigravity", "agent-browser").is_none());
        assert_eq!(
            catalog_match_score("agent-browser", "agent-browser"),
            Some(1000)
        );
    }

    #[test]
    fn score_ladder_is_ordered_by_match_quality() {
        assert_eq!(catalog_match_score("ripgrep", "ripgrep"), Some(1000));
        assert_eq!(catalog_match_score("ripgrep-all", "ripgrep"), Some(900));
        assert_eq!(catalog_match_score("go-ripgrep", "ripgrep"), Some(850));
        assert_eq!(catalog_match_score("nothing", "ripgrep"), None);
    }

    #[test]
    fn substring_tier_absorbs_word_tiers() {
        // Any whole-word or word-prefix hit is also a substring hit, so the 800/700
        // tiers below `contains` are never reached.
        assert_eq!(catalog_match_score("go ripgrep tool", "ripgrep"), Some(850));
        assert_eq!(catalog_match_score("go ripgrepall", "ripgrep"), Some(850));
    }

    #[test]
    fn scoring_is_case_insensitive_both_ways() {
        assert_eq!(
            catalog_match_score("JesseDuffield.lazygit", "jesseduffield.lazygit"),
            Some(1000)
        );
        assert_eq!(
            catalog_match_score("microsoft.windowsterminal", "Microsoft.WindowsTerminal"),
            Some(1000)
        );
    }

    #[test]
    fn word_boundary_hit_scores_as_substring() {
        // A word-exact or word-prefix hit is always also a substring hit, so the
        // 800/700 tiers are only reachable when the substring check already fired.
        assert_eq!(catalog_match_score("gnu-tar", "tar"), Some(850));
        assert_eq!(catalog_match_score("gnu.tarball", "tar"), Some(850));
    }

    #[test]
    fn no_match_returns_none() {
        assert!(catalog_match_score("ripgrep", "lazygit").is_none());
        assert!(catalog_match_score("git", "gitgit").is_none());
        assert!(catalog_match_score("", "git").is_none());
    }

    #[test]
    fn empty_query_matches_nothing() {
        assert_eq!(catalog_match_score("anything", ""), None);
        assert_eq!(catalog_match_score("anything", "   "), None);
        assert_eq!(catalog_match_score("", ""), None);
        assert_eq!(catalog_match_score("ripgrep", ""), None);
        assert_eq!(catalog_match_score("ripgrep", "   "), None);
    }

    #[test]
    fn dotted_winget_ids_match_on_either_half() {
        assert_eq!(
            catalog_match_score("JesseDuffield.lazygit", "lazygit"),
            Some(850)
        );
        assert_eq!(
            catalog_match_score("Microsoft.VisualStudioCode", "visualstudio"),
            Some(850)
        );
    }

    #[test]
    fn query_is_trimmed_before_matching() {
        assert_eq!(catalog_match_score("ripgrep", "  ripgrep "), Some(1000));
    }

    #[test]
    #[cfg(not(target_os = "windows"))]
    fn empty_query_does_not_match_via_description() {
        assert_eq!(match_score("ripgrep", Some("search tool"), ""), None);
        assert_eq!(match_score("ripgrep", Some("search tool"), "  "), None);
    }

    #[test]
    #[cfg(not(target_os = "windows"))]
    fn name_match_outranks_description_match() {
        assert_eq!(
            match_score("ripgrep", Some("ripgrep is a search tool"), "ripgrep"),
            Some(1000)
        );
    }

    #[test]
    #[cfg(not(target_os = "windows"))]
    fn hyphenated_query_falls_back_to_spaced_description() {
        assert_eq!(
            match_score("rg", Some("recursive search tool"), "recursive-search"),
            Some(250)
        );
        assert_eq!(
            match_score("rg", Some("recursive search"), "no-match"),
            None
        );
    }

    #[test]
    #[cfg(not(target_os = "windows"))]
    fn missing_desc_falls_back_to_name_score() {
        assert_eq!(match_score("ripgrep", None, "rip"), Some(900));
        assert_eq!(match_score("ripgrep", None, "lazygit"), None);
    }

    #[test]
    #[cfg(not(target_os = "windows"))]
    fn desc_boosts_score() {
        assert_eq!(
            match_score("foo", Some("agent browser tool"), "browser"),
            Some(300)
        );
    }
}
