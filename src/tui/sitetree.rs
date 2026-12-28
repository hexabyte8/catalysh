// src/tui/sitetree.rs
// Site health records from GET /dna/intent/api/v1/site-health arranged as an
// expandable area/building hierarchy for the health dashboard.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use crate::api::sites::hierarchy::SiteNode;

impl SiteNode {
    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or("(unnamed)")
    }

    pub fn kind(&self) -> &str {
        self.site_type.as_deref().unwrap_or("site")
    }
}

/// Areas first, then buildings, then floors (by floor number), each alphabetically.
fn sibling_order(a: &SiteNode, b: &SiteNode) -> Ordering {
    let rank = |s: &SiteNode| match s.kind().to_lowercase().as_str() {
        "global" => 0,
        "area" => 1,
        "building" => 2,
        "floor" => 3,
        _ => 4,
    };
    rank(a)
        .cmp(&rank(b))
        .then_with(|| {
            a.floor_number
                .partial_cmp(&b.floor_number)
                .unwrap_or(Ordering::Equal)
        })
        .then_with(|| {
            a.display_name()
                .to_lowercase()
                .cmp(&b.display_name().to_lowercase())
        })
}

pub struct VisibleRow {
    pub index: usize,
    pub depth: usize,
    pub has_children: bool,
    pub expanded: bool,
}

#[derive(Default)]
pub struct SiteTree {
    pub sites: Vec<SiteNode>,
    roots: Vec<usize>,
    children: HashMap<usize, Vec<usize>>,
    parent: HashMap<usize, usize>,
}

impl SiteTree {
    pub fn new(sites: Vec<SiteNode>) -> Self {
        let by_id: HashMap<&str, usize> = sites
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.id.as_deref().map(|id| (id, i)))
            .collect();
        let mut roots = Vec::new();
        let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut parent = HashMap::new();
        for (i, site) in sites.iter().enumerate() {
            match site
                .parent_id
                .as_deref()
                .and_then(|p| by_id.get(p).copied())
                .filter(|&p| p != i)
            {
                Some(p) => {
                    children.entry(p).or_default().push(i);
                    parent.insert(i, p);
                }
                None => roots.push(i),
            }
        }
        let order = |a: &usize, b: &usize| sibling_order(&sites[*a], &sites[*b]);
        roots.sort_by(order);
        for list in children.values_mut() {
            list.sort_by(order);
        }
        let mut tree = Self {
            sites,
            roots,
            children,
            parent,
        };
        tree.adopt_cycles();
        tree
    }

    /// Sites whose parent chain loops never reach a root; show them at the top level
    /// rather than hiding them.
    fn adopt_cycles(&mut self) {
        let mut reachable = HashSet::new();
        let mut stack = self.roots.clone();
        while let Some(i) = stack.pop() {
            if reachable.insert(i) {
                stack.extend(self.children.get(&i).into_iter().flatten());
            }
        }
        for i in 0..self.sites.len() {
            if !reachable.contains(&i) {
                let mut stack = vec![i];
                while let Some(j) = stack.pop() {
                    if reachable.insert(j) {
                        stack.extend(self.children.get(&j).into_iter().flatten());
                    }
                }
                if let Some(p) = self.parent.remove(&i)
                    && let Some(list) = self.children.get_mut(&p)
                {
                    list.retain(|&c| c != i);
                }
                self.roots.push(i);
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.sites.is_empty()
    }

    /// Stable identity for a site across refreshes.
    pub fn key(&self, index: usize) -> String {
        self.sites[index]
            .id
            .clone()
            .unwrap_or_else(|| format!("#{}", self.sites[index].display_name()))
    }

    pub fn index_of(&self, key: &str) -> Option<usize> {
        (0..self.sites.len()).find(|&i| self.key(i) == key)
    }

    pub fn roots(&self) -> &[usize] {
        &self.roots
    }

    pub fn parent_of(&self, index: usize) -> Option<usize> {
        self.parent.get(&index).copied()
    }

    pub fn has_children(&self, index: usize) -> bool {
        self.children.get(&index).is_some_and(|c| !c.is_empty())
    }

    pub fn child_count(&self, index: usize) -> usize {
        self.children.get(&index).map_or(0, Vec::len)
    }

    /// Rows to display, depth-first, descending only into expanded sites.
    pub fn visible(&self, expanded: &HashSet<String>) -> Vec<VisibleRow> {
        let mut rows = Vec::new();
        let mut stack: Vec<(usize, usize)> = self.roots.iter().rev().map(|&r| (r, 0)).collect();
        while let Some((index, depth)) = stack.pop() {
            let has_children = self.has_children(index);
            let is_expanded = has_children && expanded.contains(&self.key(index));
            rows.push(VisibleRow {
                index,
                depth,
                has_children,
                expanded: is_expanded,
            });
            if is_expanded {
                stack.extend(self.children[&index].iter().rev().map(|&c| (c, depth + 1)));
            }
        }
        rows
    }

    /// Sites whose name or path matches the search, with their parents, fully expanded.
    pub fn matching(&self, search: &super::search::Search) -> Vec<VisibleRow> {
        let mut keep = HashSet::new();
        for index in 0..self.sites.len() {
            let site = &self.sites[index];
            if search.matches([
                site.display_name(),
                site.name_hierarchy.as_deref().unwrap_or_default(),
            ]) {
                let mut current = Some(index);
                // Guard against parent cycles.
                while let Some(i) = current.filter(|i| keep.insert(*i)) {
                    current = self.parent_of(i);
                }
            }
        }
        let mut rows = Vec::new();
        let mut stack: Vec<(usize, usize)> = self
            .roots
            .iter()
            .rev()
            .filter(|r| keep.contains(r))
            .map(|&r| (r, 0))
            .collect();
        while let Some((index, depth)) = stack.pop() {
            let kids: Vec<usize> = self
                .children
                .get(&index)
                .map(|c| c.iter().copied().filter(|c| keep.contains(c)).collect())
                .unwrap_or_default();
            rows.push(VisibleRow {
                index,
                depth,
                has_children: self.has_children(index),
                expanded: !kids.is_empty(),
            });
            stack.extend(kids.into_iter().rev().map(|c| (c, depth + 1)));
        }
        rows
    }

    /// "Global / Area / Building" path from the top of the hierarchy.
    pub fn path(&self, index: usize) -> String {
        if let Some(path) = self.sites[index].name_hierarchy.as_deref() {
            return path.replace('/', " / ");
        }
        let mut names = vec![self.sites[index].display_name()];
        let mut current = index;
        while let Some(p) = self.parent_of(current) {
            if names.len() > self.sites.len() {
                break;
            }
            names.push(self.sites[p].display_name());
            current = p;
        }
        names.reverse();
        names.join(" / ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(id: &str, parent: Option<&str>, name: &str, kind: &str) -> SiteNode {
        SiteNode {
            id: Some(id.into()),
            parent_id: parent.map(Into::into),
            name: Some(name.into()),
            site_type: Some(kind.into()),
            ..Default::default()
        }
    }

    fn floor(id: &str, parent: &str, name: &str, number: f64) -> SiteNode {
        SiteNode {
            floor_number: Some(number),
            ..site(id, Some(parent), name, "floor")
        }
    }

    fn names(tree: &SiteTree, expanded: &[&str]) -> Vec<String> {
        let expanded = expanded.iter().map(|s| s.to_string()).collect();
        tree.visible(&expanded)
            .iter()
            .map(|r| {
                format!(
                    "{}{}",
                    "  ".repeat(r.depth),
                    tree.sites[r.index].display_name()
                )
            })
            .collect()
    }

    #[test]
    fn nests_sites_by_parent_and_expands_on_demand() {
        let tree = SiteTree::new(vec![
            site("b2", Some("tn"), "Nashville West", "building"),
            site("g", None, "Global", "global"),
            site("tn", Some("g"), "Nashville", "area"),
            floor("f10", "b1", "Floor 10", 10.0),
            site("b1", Some("tn"), "Nashville HQ", "building"),
            site("mid", Some("tn"), "Midtown", "area"),
            floor("f2", "b1", "Floor 2", 2.0),
        ]);
        assert_eq!(names(&tree, &[]), ["Global"]);
        assert_eq!(
            names(&tree, &["g", "tn", "b1"]),
            [
                "Global",
                "  Nashville",
                // Areas before buildings; floors by floor number, not text.
                "    Midtown",
                "    Nashville HQ",
                "      Floor 2",
                "      Floor 10",
                "    Nashville West",
            ]
        );
        // Collapsing a parent hides its expanded descendants too.
        assert_eq!(names(&tree, &["tn", "b1"]), ["Global"]);
        let f2 = tree.index_of("f2").unwrap();
        assert_eq!(tree.path(f2), "Global / Nashville / Nashville HQ / Floor 2");
        assert!(!tree.has_children(tree.index_of("mid").unwrap()));
    }

    #[test]
    fn search_shows_matching_sites_under_their_parents() {
        let tree = SiteTree::new(vec![
            site("g", None, "Global", "global"),
            site("a", Some("g"), "Nashville", "area"),
            site("b1", Some("a"), "Medical Center East", "building"),
            site("b2", Some("a"), "Children's Hospital", "building"),
            floor("f1", "b1", "Floor 4", 4.0),
        ]);
        let search = crate::tui::search::Search {
            query: "east".into(),
            ..Default::default()
        };
        let names: Vec<&str> = tree
            .matching(&search)
            .iter()
            .map(|r| tree.sites[r.index].display_name())
            .collect();
        assert_eq!(names, ["Global", "Nashville", "Medical Center East"]);
    }

    #[test]
    fn keeps_sites_in_parent_cycles_visible() {
        let tree = SiteTree::new(vec![
            site("a", Some("b"), "A", "area"),
            site("b", Some("a"), "B", "area"),
            site("c", None, "C", "area"),
        ]);
        let shown = names(&tree, &["a", "b"]);
        assert_eq!(shown.len(), 3, "{shown:?}");
        assert!(shown.iter().any(|n| n.trim() == "A") && shown.iter().any(|n| n.trim() == "B"));
        for i in 0..3 {
            tree.path(i);
        }
    }
}
