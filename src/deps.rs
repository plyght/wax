use crate::api::Formula;
use crate::error::{Result, WaxError};
use crate::formula_index::FormulaIndex;
use std::collections::{HashMap, HashSet, VecDeque};
use tracing::{debug, instrument};

#[derive(Debug, Clone)]
pub struct DependencyGraph {
    nodes: HashMap<String, Vec<String>>,
}

impl DependencyGraph {
    pub fn new() -> Self {
        Self {
            nodes: HashMap::new(),
        }
    }

    pub fn add_node(&mut self, name: String, deps: Vec<String>) {
        self.nodes.insert(name, deps);
    }

    #[instrument(skip(self))]
    pub fn topological_sort(&self) -> Result<Vec<String>> {
        debug!("Performing topological sort on dependency graph");

        let mut in_degree: HashMap<&str, usize> = HashMap::with_capacity(self.nodes.len());
        let mut adj_list: HashMap<&str, Vec<&str>> = HashMap::with_capacity(self.nodes.len());

        for (node, deps) in &self.nodes {
            in_degree.entry(node.as_str()).or_insert(0);

            for dep in deps {
                in_degree.entry(dep.as_str()).or_insert(0);
                adj_list
                    .entry(dep.as_str())
                    .or_default()
                    .push(node.as_str());
            }
        }

        for (node, deps) in &self.nodes {
            let count = deps.len();
            *in_degree.entry(node.as_str()).or_insert(0) = count;
        }

        let mut queue: VecDeque<&str> = in_degree
            .iter()
            .filter(|(_, &count)| count == 0)
            .map(|(&node, _)| node)
            .collect();

        let mut result = Vec::new();

        while let Some(node) = queue.pop_front() {
            result.push(node.to_string());

            if let Some(neighbors) = adj_list.get(node) {
                for &neighbor in neighbors {
                    if let Some(count) = in_degree.get_mut(neighbor) {
                        *count -= 1;
                        if *count == 0 {
                            queue.push_back(neighbor);
                        }
                    }
                }
            }
        }

        if result.len() != in_degree.len() {
            return Err(WaxError::DependencyCycle(
                "Circular dependency detected".to_string(),
            ));
        }

        debug!("Topological sort result: {:?}", result);
        Ok(result)
    }
}

impl Default for DependencyGraph {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
pub fn resolve_dependencies(
    formula: &Formula,
    formulae: &[Formula],
    installed: &HashSet<String>,
) -> Result<Vec<String>> {
    resolve_dependencies_indexed(formula, &FormulaIndex::new(formulae), installed)
}

pub fn resolve_dependencies_indexed(
    formula: &Formula,
    index: &FormulaIndex<'_>,
    installed: &HashSet<String>,
) -> Result<Vec<String>> {
    debug!("Resolving dependencies for {}", formula.name);

    let mut graph = DependencyGraph::new();
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();

    queue.push_back(formula.name.clone());

    while let Some(name) = queue.pop_front() {
        if visited.contains(&name) || installed.contains(&name) {
            continue;
        }
        visited.insert(name.clone());

        let f = index
            .find_name(&name)
            .ok_or_else(|| WaxError::FormulaNotFound(name.clone()))?;

        let deps: Vec<String> = f
            .dependencies
            .iter()
            .flatten()
            .map(|dep| {
                index
                    .find_full_name(dep.as_str())
                    .map_or_else(|| dep.clone(), |f| f.name.clone())
            })
            .collect();

        graph.add_node(name.clone(), deps.clone());

        for dep in deps {
            if !installed.contains(&dep) {
                queue.push_back(dep);
            }
        }
    }

    let sorted = graph.topological_sort()?;

    let to_install: Vec<String> = sorted
        .into_iter()
        .filter(|name| !installed.contains(name))
        .collect();

    debug!("Packages to install: {:?}", to_install);
    Ok(to_install)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn formula(full_name: &str, deps: &[&str]) -> Formula {
        let mut f: Formula = serde_json::from_value(serde_json::json!({
            "name": full_name.rsplit('/').next().unwrap(),
            "full_name": full_name,
            "homepage": "",
            "versions": {"stable": "1.0", "bottle": false},
        }))
        .unwrap();
        f.dependencies = Some(deps.iter().map(|d| d.to_string()).collect());
        f
    }

    #[test]
    fn resolves_tap_qualified_dependencies() {
        let formulae = vec![
            formula("tursodatabase/tap/turso", &["libsql/sqld/sqld"]),
            formula("libsql/sqld/sqld", &[]),
        ];
        let order = resolve_dependencies(&formulae[0], &formulae, &HashSet::new()).unwrap();
        assert_eq!(order, vec!["sqld", "turso"]);
    }

    #[test]
    fn resolves_through_the_last_short_name() {
        let formulae = vec![
            formula("app", &["shared"]),
            formula("tap-a/one/shared", &[]),
            formula("tap-b/two/shared", &[]),
        ];
        let order = resolve_dependencies(&formulae[0], &formulae, &HashSet::new()).unwrap();
        assert_eq!(order, vec!["shared", "app"]);
        let index = FormulaIndex::new(&formulae);
        assert_eq!(
            index.find_name("shared").unwrap().full_name,
            "tap-b/two/shared"
        );
    }

    #[test]
    fn test_empty_graph() {
        let graph = DependencyGraph::new();
        let result = graph.topological_sort().unwrap();
        assert!(result.is_empty());
    }

    #[test]
    fn test_no_dependencies() {
        let mut graph = DependencyGraph::new();
        graph.add_node("A".to_string(), vec![]);
        graph.add_node("B".to_string(), vec![]);
        graph.add_node("C".to_string(), vec![]);

        let mut result = graph.topological_sort().unwrap();
        result.sort(); // Order is not guaranteed, so sort it
        assert_eq!(result, vec!["A", "B", "C"]);
    }

    #[test]
    fn test_linear_dependencies() {
        let mut graph = DependencyGraph::new();
        graph.add_node("C".to_string(), vec!["B".to_string()]);
        graph.add_node("B".to_string(), vec!["A".to_string()]);

        let result = graph.topological_sort().unwrap();
        assert_eq!(result, vec!["A", "B", "C"]);
    }

    #[test]
    fn test_multiple_dependencies() {
        let mut graph = DependencyGraph::new();
        graph.add_node("D".to_string(), vec!["B".to_string(), "C".to_string()]);
        graph.add_node("B".to_string(), vec!["A".to_string()]);
        graph.add_node("C".to_string(), vec!["A".to_string()]);

        let result = graph.topological_sort().unwrap();

        assert_eq!(result.first().unwrap(), "A");
        assert_eq!(result.last().unwrap(), "D");
        assert!(result.contains(&"B".to_string()));
        assert!(result.contains(&"C".to_string()));
        assert_eq!(result.len(), 4);
    }

    #[test]
    fn test_disconnected_graphs() {
        let mut graph = DependencyGraph::new();
        graph.add_node("B".to_string(), vec!["A".to_string()]);
        graph.add_node("D".to_string(), vec!["C".to_string()]);

        let result = graph.topological_sort().unwrap();

        assert_eq!(result.len(), 4);

        let pos_a = result.iter().position(|x| x == "A").unwrap();
        let pos_b = result.iter().position(|x| x == "B").unwrap();
        assert!(pos_a < pos_b);

        let pos_c = result.iter().position(|x| x == "C").unwrap();
        let pos_d = result.iter().position(|x| x == "D").unwrap();
        assert!(pos_c < pos_d);
    }

    #[test]
    fn test_cycle_detection() {
        let mut graph = DependencyGraph::new();
        graph.add_node("A".to_string(), vec!["B".to_string()]);
        graph.add_node("B".to_string(), vec!["A".to_string()]);

        let result = graph.topological_sort();
        assert!(result.is_err());
        match result.unwrap_err() {
            WaxError::DependencyCycle(_) => (),
            _ => panic!("Expected DependencyCycle error"),
        }
    }

    #[test]
    fn test_self_cycle() {
        let mut graph = DependencyGraph::new();
        graph.add_node("A".to_string(), vec!["A".to_string()]);

        let result = graph.topological_sort();
        assert!(result.is_err());
        match result.unwrap_err() {
            WaxError::DependencyCycle(_) => (),
            _ => panic!("Expected DependencyCycle error"),
        }
    }

    #[test]
    fn test_complex_cycle() {
        let mut graph = DependencyGraph::new();
        graph.add_node("A".to_string(), vec!["D".to_string()]);
        graph.add_node("B".to_string(), vec!["A".to_string()]);
        graph.add_node("C".to_string(), vec!["B".to_string()]);
        graph.add_node("D".to_string(), vec!["C".to_string()]);

        let result = graph.topological_sort();
        assert!(result.is_err());
        match result.unwrap_err() {
            WaxError::DependencyCycle(_) => (),
            _ => panic!("Expected DependencyCycle error"),
        }
    }
}
