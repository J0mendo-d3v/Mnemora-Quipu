//! PHP pack (feature `pack-c`, D14) — task T6.
//!
//! Kinds: `class`, `interface`, `trait`, `enum`, functions and methods.
//!
//! Qualified names: a file header `namespace App\Support;` prefixes every
//! declaration, and members nest under their type with PHP's `\` separator, so
//! `namespace App\Support; class Helper { function make() {} }` yields
//! `App\Support\Helper` and `App\Support\Helper\make`. A braced
//! `namespace App { … }` nests as a container during the walk.
//!
//! Visibility: `public`/`protected`/`private` are explicit in PHP; a declaration
//! with no modifier is `public` (PHP's default). `is_exported` mirrors public
//! visibility — PHP has no module boundary, so a public declaration is the
//! exportable unit.
//!
//! Imports: `use App\Util\Helper;` (and `use … as Alias;`) become one deferred
//! ref per imported name; the alias, when present, is the qualifier. Grouped
//! `use A\{B, C};` clauses are recorded through the same clause rule.

use tree_sitter::Node;

use super::{first_named_child_of, parse_tree, Pack, MAX_WALK_DEPTH};
use crate::codegraph::{ParsedFile, SymbolKind, Visibility};

pub(crate) fn extract(source: &str, tree: &tree_sitter::Tree, rel_path: &str) -> ParsedFile {
    parse_tree(source, tree, rel_path, |pack| {
        let namespace = namespace_header(pack, tree.root_node());
        let mut walker = Walker { pack };
        let mut containers: Vec<String> = namespace.into_iter().collect();
        walker.walk(tree.root_node(), &mut containers, 0);
    })
}

/// `namespace App\Support;` (the semicolon form) scopes the rest of the file.
fn namespace_header(pack: &Pack<'_>, root: Node<'_>) -> Option<String> {
    for index in 0..root.child_count() {
        let Some(child) = root.child(index) else {
            continue;
        };
        if child.kind() != "namespace_definition" || child.child_by_field_name("body").is_some() {
            continue;
        }
        let name = child.child_by_field_name("name")?;
        let name = pack.text(name).trim().to_owned();
        return (!name.is_empty()).then_some(name);
    }
    None
}

struct Walker<'a, 'p> {
    pack: &'a mut Pack<'p>,
}

impl Walker<'_, '_> {
    fn walk(&mut self, node: Node<'_>, containers: &mut Vec<String>, depth: usize) {
        if depth > MAX_WALK_DEPTH {
            return;
        }
        let kind = match node.kind() {
            "namespace_definition" => Some(SymbolKind::Namespace),
            "class_declaration" => Some(SymbolKind::Class),
            "interface_declaration" => Some(SymbolKind::Interface),
            "trait_declaration" => Some(SymbolKind::Trait),
            "enum_declaration" => Some(SymbolKind::Enum),
            _ => None,
        };
        if let Some(kind) = kind {
            self.container(node, kind, containers, depth);
            return;
        }
        match node.kind() {
            "function_definition" => {
                let kind = if containers.is_empty() {
                    SymbolKind::Function
                } else {
                    SymbolKind::Method
                };
                self.declaration(node, kind, containers);
            }
            "method_declaration" => self.declaration(node, SymbolKind::Method, containers),
            "namespace_use_declaration" => self.record_uses(node),
            _ => self.walk_children(node, containers, depth),
        }
    }

    fn declaration(&mut self, node: Node<'_>, kind: SymbolKind, containers: &mut Vec<String>) {
        let Some(name) = node
            .child_by_field_name("name")
            .map(|name| self.pack.text(name).trim().to_owned())
            .filter(|name| !name.is_empty())
        else {
            return;
        };
        let visibility = self.pack.modifier_visibility(node, Visibility::Public);
        let qualified = self.pack.qualified(containers, "\\", "\\", &name);
        self.pack.push_symbol(
            node,
            kind,
            name,
            qualified,
            visibility == Visibility::Public,
            node.child_by_field_name("body"),
            visibility,
        );
    }

    fn container(
        &mut self,
        node: Node<'_>,
        kind: SymbolKind,
        containers: &mut Vec<String>,
        depth: usize,
    ) {
        let Some(name) = node
            .child_by_field_name("name")
            .map(|name| self.pack.text(name).trim().to_owned())
            .filter(|name| !name.is_empty())
        else {
            return;
        };
        let visibility = self.pack.modifier_visibility(node, Visibility::Public);
        let qualified = self.pack.qualified(containers, "\\", "\\", &name);
        self.pack.push_symbol(
            node,
            kind,
            name.clone(),
            qualified,
            visibility == Visibility::Public,
            node.child_by_field_name("body"),
            visibility,
        );
        if let Some(body) = node.child_by_field_name("body") {
            containers.push(name);
            self.walk_children(body, containers, depth + 1);
            containers.pop();
        }
    }

    /// One ref per imported clause name, alias as qualifier.
    fn record_uses(&mut self, node: Node<'_>) {
        let mut clauses = Vec::new();
        collect_clauses(node, &mut clauses);
        for clause in clauses {
            let Some(name) =
                first_named_child_of(clause, &["namespace_name", "qualified_name", "name"])
            else {
                continue;
            };
            let ref_name = self.pack.text(name).trim().to_owned();
            let qualifier = clause
                .child_by_field_name("alias")
                .map(|alias| self.pack.text(alias).trim().to_owned());
            self.pack.push_import(ref_name, qualifier, name);
        }
    }

    fn walk_children(&mut self, node: Node<'_>, containers: &mut Vec<String>, depth: usize) {
        for index in 0..node.child_count() {
            if let Some(child) = node.child(index)
                && child.is_named()
            {
                self.walk(child, containers, depth + 1);
            }
        }
    }
}

/// `namespace_use_clause` nodes of a `use` declaration, including the ones
/// nested in a grouped `use A\{B, C};` list.
fn collect_clauses<'t>(node: Node<'t>, clauses: &mut Vec<Node<'t>>) {
    for index in 0..node.child_count() {
        let Some(child) = node.child(index) else {
            continue;
        };
        if child.kind() == "namespace_use_clause" {
            clauses.push(child);
        } else if child.is_named() {
            collect_clauses(child, clauses);
        }
    }
}
