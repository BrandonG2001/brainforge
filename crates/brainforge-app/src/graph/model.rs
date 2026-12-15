//! What the graph shows: nodes for notes (and optionally attachments, tags and links
//! to missing notes) and edges for links, built from the vault index.

use std::collections::{HashMap, HashSet, VecDeque};

use brainforge_core::{FileId, VaultIndex, VaultPath};

/// What a node stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    /// A Markdown note.
    Note,
    /// Any other file.
    Attachment,
    /// A link target that does not exist yet.
    Unresolved,
    /// A tag.
    Tag,
}

/// One node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphNode {
    /// Stable identity across rebuilds (keeps the node where it was): the path, `?name`
    /// for a missing note, `#tag` for a tag.
    pub key: String,
    /// Text drawn under the node.
    pub label: String,
    /// The file, for notes and attachments.
    pub path: Option<VaultPath>,
    /// What the node stands for.
    pub kind: NodeKind,
    /// The first color group whose query matches the file.
    pub group: Option<usize>,
}

/// Which nodes the graph includes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filters {
    /// Search query files must match (empty: all files).
    pub search: String,
    /// Show tags as nodes linked to their notes.
    pub tags: bool,
    /// Show non-Markdown files.
    pub attachments: bool,
    /// Hide links to notes that do not exist.
    pub existing_only: bool,
    /// Show nodes without links.
    pub orphans: bool,
}

impl Default for Filters {
    fn default() -> Self {
        Self {
            search: String::new(),
            tags: false,
            attachments: false,
            existing_only: true,
            orphans: true,
        }
    }
}

/// Everything a graph is built from.
#[derive(Debug, Clone, Copy)]
pub struct BuildInput<'a> {
    /// The vault index.
    pub index: &'a VaultIndex,
    /// Node filters.
    pub filters: &'a Filters,
    /// Paths matching the filter query (`None`: no query, every file passes).
    pub matches: Option<&'a HashSet<String>>,
    /// Paths matching each color group's query, in group order.
    pub groups: &'a [HashSet<String>],
    /// For a local graph: the note at its center and how many links out to go.
    pub local: Option<(FileId, usize)>,
}

/// Nodes and the links between them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphData {
    /// The nodes.
    pub nodes: Vec<GraphNode>,
    /// Links as `(source, target)` indices into `nodes`, without duplicates.
    pub edges: Vec<(u32, u32)>,
    /// `neighbors[offsets[i]..offsets[i + 1]]` are the nodes linked to node `i`, in
    /// either direction.
    offsets: Vec<u32>,
    neighbors: Vec<u32>,
}

impl GraphData {
    /// Build the graph.
    pub fn build(input: BuildInput<'_>) -> Self {
        let BuildInput {
            index,
            filters,
            matches,
            groups,
            local,
        } = input;
        let passes = |path: &VaultPath| {
            (filters.attachments || path.is_markdown())
                && matches.is_none_or(|matches| matches.contains(path.as_str()))
        };
        let files: Vec<FileId> = match local {
            Some((center, depth)) => neighborhood(index, center, depth, &passes),
            None => index
                .files()
                .filter(|(_, path)| passes(path))
                .map(|(id, _)| id)
                .collect(),
        };
        let mut builder = Builder::default();
        let file_nodes: HashMap<FileId, u32> = files
            .iter()
            .filter_map(|&id| {
                let path = index.path(id)?;
                let node = builder.add(file_node(path, groups));
                Some((id, node))
            })
            .collect();
        for &id in &files {
            let source = file_nodes[&id];
            for (link, target) in index.outgoing(id) {
                let target = match target {
                    Some(target) => match file_nodes.get(&target) {
                        Some(&node) => node,
                        None => continue,
                    },
                    None if filters.existing_only || link.target().is_empty() => continue,
                    None => {
                        builder.named(format!("?{}", link.target().to_lowercase()), || GraphNode {
                            key: String::new(),
                            label: link.target().to_owned(),
                            path: None,
                            kind: NodeKind::Unresolved,
                            group: None,
                        })
                    }
                };
                builder.link(source, target);
            }
            if !filters.tags {
                continue;
            }
            for tag in index.metadata(id).into_iter().flat_map(|meta| meta.tags()) {
                let node =
                    builder.named(format!("#{}", tag.as_str().to_lowercase()), || GraphNode {
                        key: String::new(),
                        label: format!("#{}", tag.as_str()),
                        path: None,
                        kind: NodeKind::Tag,
                        group: None,
                    });
                builder.link(source, node);
            }
        }
        let center = local.and_then(|(center, _)| file_nodes.get(&center).copied());
        builder.finish(filters.orphans, center)
    }

    /// Nodes linked to node `index`.
    pub fn neighbors(&self, index: usize) -> &[u32] {
        match (self.offsets.get(index), self.offsets.get(index + 1)) {
            (Some(&start), Some(&end)) => &self.neighbors[start as usize..end as usize],
            _ => &[],
        }
    }

    /// Number of links at node `index`.
    pub fn degree(&self, index: usize) -> usize {
        self.neighbors(index).len()
    }

    /// True if both graphs have the same nodes (by key) and links.
    pub fn same_shape(&self, other: &Self) -> bool {
        self.edges == other.edges
            && self.nodes.len() == other.nodes.len()
            && self
                .nodes
                .iter()
                .zip(&other.nodes)
                .all(|(mine, theirs)| mine.key == theirs.key)
    }
}

/// A node for a file.
fn file_node(path: &VaultPath, groups: &[HashSet<String>]) -> GraphNode {
    let markdown = path.is_markdown();
    GraphNode {
        key: path.as_str().to_owned(),
        label: if markdown {
            path.stem().to_owned()
        } else {
            path.file_name().to_owned()
        },
        group: groups
            .iter()
            .position(|group| group.contains(path.as_str())),
        path: Some(path.clone()),
        kind: if markdown {
            NodeKind::Note
        } else {
            NodeKind::Attachment
        },
    }
}

/// Files within `depth` links of `center` (following links both ways) that pass the
/// filters; the center is always included.
fn neighborhood(
    index: &VaultIndex,
    center: FileId,
    depth: usize,
    passes: &impl Fn(&VaultPath) -> bool,
) -> Vec<FileId> {
    let mut seen = HashSet::from([center]);
    let mut found = vec![center];
    let mut queue = VecDeque::from([(center, 0)]);
    while let Some((id, distance)) = queue.pop_front() {
        if distance == depth {
            continue;
        }
        let linked = index
            .outgoing(id)
            .filter_map(|(_, target)| target)
            .chain(index.backlinks(id).iter().copied());
        for next in linked.collect::<Vec<_>>() {
            if !seen.insert(next) || !index.path(next).is_some_and(passes) {
                continue;
            }
            found.push(next);
            queue.push_back((next, distance + 1));
        }
    }
    found
}

/// Collects nodes and edges, deduplicating both.
#[derive(Debug, Default)]
struct Builder {
    nodes: Vec<GraphNode>,
    by_key: HashMap<String, u32>,
    edges: Vec<(u32, u32)>,
    seen: HashSet<(u32, u32)>,
}

impl Builder {
    fn add(&mut self, node: GraphNode) -> u32 {
        let index = self.nodes.len() as u32;
        self.nodes.push(node);
        index
    }

    /// The node with `key`, created by `make` (which leaves the key empty) if new.
    fn named(&mut self, key: String, make: impl FnOnce() -> GraphNode) -> u32 {
        if let Some(&index) = self.by_key.get(&key) {
            return index;
        }
        let index = self.add(GraphNode {
            key: key.clone(),
            ..make()
        });
        self.by_key.insert(key, index);
        index
    }

    fn link(&mut self, source: u32, target: u32) {
        if source != target && self.seen.insert((source, target)) {
            self.edges.push((source, target));
        }
    }

    /// Drop unlinked nodes unless `orphans` (the local graph's center always stays) and
    /// index the neighbors.
    fn finish(self, orphans: bool, center: Option<u32>) -> GraphData {
        let Self {
            mut nodes,
            mut edges,
            ..
        } = self;
        let degree_of = |count: usize, edges: &[(u32, u32)]| {
            let mut degree = vec![0_u32; count];
            for &(source, target) in edges {
                degree[source as usize] += 1;
                degree[target as usize] += 1;
            }
            degree
        };
        let mut degree = degree_of(nodes.len(), &edges);
        if !orphans {
            // `remap[old]` is the node's new index, or `None` if it is dropped.
            let mut kept = 0;
            let remap: Vec<Option<u32>> = degree
                .iter()
                .enumerate()
                .map(|(old, &links)| {
                    (links > 0 || center == Some(old as u32)).then(|| {
                        kept += 1;
                        kept - 1
                    })
                })
                .collect();
            let mut old = 0;
            nodes.retain(|_| {
                old += 1;
                remap[old - 1].is_some()
            });
            for edge in &mut edges {
                // Linked nodes are always kept, so both ends have a new index.
                *edge = (
                    remap[edge.0 as usize].unwrap_or(0),
                    remap[edge.1 as usize].unwrap_or(0),
                );
            }
            degree = degree_of(nodes.len(), &edges);
        }
        // Compressed adjacency: one offsets array and one flat neighbor list.
        let mut offsets = Vec::with_capacity(nodes.len() + 1);
        offsets.push(0_u32);
        for &links in &degree {
            offsets.push(offsets[offsets.len() - 1] + links);
        }
        let mut cursor: Vec<u32> = offsets[..nodes.len()].to_vec();
        let mut neighbors = vec![0_u32; edges.len() * 2];
        for &(source, target) in &edges {
            for (from, to) in [(source, target), (target, source)] {
                neighbors[cursor[from as usize] as usize] = to;
                cursor[from as usize] += 1;
            }
        }
        GraphData {
            nodes,
            edges,
            offsets,
            neighbors,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use brainforge_core::Vault;

    use super::*;

    fn vault() -> (tempfile::TempDir, Vault) {
        let folder = tempfile::tempdir().unwrap();
        let files = [
            ("A.md", "[[B]] [[Missing]] #topic ![[pic.png]]"),
            ("B.md", "[[C]] #topic"),
            ("C.md", "[[D]]"),
            ("D.md", ""),
            ("Lonely.md", "alone"),
            ("pic.png", ""),
        ];
        for (name, text) in files {
            fs::write(folder.path().join(name), text).unwrap();
        }
        let vault = Vault::open(folder.path(), None).unwrap();
        (folder, vault)
    }

    fn keys(graph: &GraphData) -> Vec<&str> {
        let mut keys: Vec<&str> = graph.nodes.iter().map(|node| node.key.as_str()).collect();
        keys.sort_unstable();
        keys
    }

    fn build(vault: &Vault, filters: &Filters, local: Option<(&str, usize)>) -> GraphData {
        let index = vault.index();
        let local = local.map(|(name, depth)| {
            let id = index.id(&VaultPath::new(name).unwrap()).unwrap();
            (id, depth)
        });
        GraphData::build(BuildInput {
            index,
            filters,
            matches: None,
            groups: &[],
            local,
        })
    }

    #[test]
    fn default_filters_show_notes_and_their_links() {
        let (_folder, vault) = vault();

        let graph = build(&vault, &Filters::default(), None);

        assert_eq!(keys(&graph), ["A.md", "B.md", "C.md", "D.md", "Lonely.md"]);
        assert_eq!(graph.edges.len(), 3);
        let lonely = graph
            .nodes
            .iter()
            .position(|node| node.key == "Lonely.md")
            .unwrap();
        assert_eq!(graph.degree(lonely), 0);
    }

    #[test]
    fn filters_add_tags_attachments_and_missing_notes_and_drop_orphans() {
        let (_folder, vault) = vault();
        let filters = Filters {
            tags: true,
            attachments: true,
            existing_only: false,
            orphans: false,
            ..Filters::default()
        };

        let graph = build(&vault, &filters, None);

        assert_eq!(
            keys(&graph),
            [
                "#topic", "?missing", "A.md", "B.md", "C.md", "D.md", "pic.png"
            ]
        );
        let topic = graph
            .nodes
            .iter()
            .position(|node| node.key == "#topic")
            .unwrap();
        assert_eq!(graph.nodes[topic].kind, NodeKind::Tag);
        assert_eq!(graph.degree(topic), 2);
        assert_eq!(graph.edges.len(), 7);
    }

    #[test]
    fn local_graph_follows_links_both_ways_to_the_depth() {
        let (_folder, vault) = vault();

        let near = build(&vault, &Filters::default(), Some(("B.md", 1)));
        let far = build(&vault, &Filters::default(), Some(("B.md", 2)));

        assert_eq!(keys(&near), ["A.md", "B.md", "C.md"]);
        assert_eq!(keys(&far), ["A.md", "B.md", "C.md", "D.md"]);
    }

    #[test]
    fn search_matches_and_groups_select_and_color_files() {
        let (_folder, vault) = vault();
        let matches = HashSet::from(["A.md".to_owned(), "B.md".to_owned()]);
        let groups = [HashSet::from(["B.md".to_owned()])];

        let graph = GraphData::build(BuildInput {
            index: vault.index(),
            filters: &Filters::default(),
            matches: Some(&matches),
            groups: &groups,
            local: None,
        });

        assert_eq!(keys(&graph), ["A.md", "B.md"]);
        let groups: Vec<Option<usize>> = graph.nodes.iter().map(|node| node.group).collect();
        assert!(groups.contains(&Some(0)) && groups.contains(&None));
        assert!(graph.same_shape(&graph.clone()));
        assert!(!graph.same_shape(&GraphData::default()));
    }

    #[test]
    fn an_isolated_local_center_survives_without_orphans() {
        let (_folder, vault) = vault();
        let filters = Filters {
            orphans: false,
            ..Filters::default()
        };

        let graph = build(&vault, &filters, Some(("Lonely.md", 2)));

        assert_eq!(keys(&graph), ["Lonely.md"]);
        assert_eq!(graph.degree(0), 0);
    }
}
