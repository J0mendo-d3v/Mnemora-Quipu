//! Java pack (feature `pack-c`, D14) — task T6.
//!
//! Kinds: `class`, `interface`, `enum`, methods, and `record` declarations.
//! The frozen migration-005 vocabulary has no `record` literal, so a record is
//! extracted as [`SymbolKind::Class`] (it is a reference type with fields and
//! accessors); see `docs/plan.md` §2 D13 for the kind vocabulary.
//!
//! Qualified names: the optional `package` header prefixes every declaration,
//! and type nesting is a container chain, so `package com.acme.demo;
//! class App { void greet() {} }` yields `com.acme.demo.App` and
//! `com.acme.demo.App.greet`.
//!
//! Visibility: `public`/`protected`/`private` map directly. Package-private (no
//! modifier) is modelled as `protected`, the closest existing literal: it is
//! more visible than `private`, which is what "no keyword" must not become.
//! `is_exported` is true exactly for an explicitly `public` declaration.
//!
//! Imports: one deferred ref per `import` statement, named after the imported
//! type's path (`java.util.List`). A wildcard import records its package path;
//! the `*` is grammar punctuation, not part of a resolvable name. `import
//! static` keeps the same path. Constructors and fields are not extracted in
//! v1 (neither is named by the T6 scope).

use tree_sitter::Node;

use super::{first_named_child_of, parse_tree, Pack, MAX_WALK_DEPTH};
use crate::codegraph::{ParsedFile, SymbolKind, Visibility};

pub(crate) fn extract(source: &str, tree: &tree_sitter::Tree, rel_path: &str) -> ParsedFile {
    parse_tree(source, tree, rel_path, |pack| {
        let package = package_prefix(pack, tree.root_node());
        let mut walker = Walker { pack };
        let mut containers: Vec<String> = package.into_iter().collect();
        walker.walk(tree.root_node(), &mut containers, 0);
    })
}

/// `package com.acme.demo;` -> `com.acme.demo` (absent header -> no prefix).
fn package_prefix(pack: &Pack<'_>, root: Node<'_>) -> Option<String> {
    let declaration = first_named_child_of(root, &["package_declaration"])?;
    let path = first_named_child_of(declaration, &["scoped_identifier", "identifier"])?;
    let name = pack.text(path).trim().to_owned();
    (!name.is_empty()).then_some(name)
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
            "class_declaration" | "record_declaration" => Some(SymbolKind::Class),
            "interface_declaration" => Some(SymbolKind::Interface),
            "enum_declaration" => Some(SymbolKind::Enum),
            _ => None,
        };
        if let Some(kind) = kind {
            self.container(node, kind, containers, depth);
            return;
        }
        if node.kind() == "method_declaration" {
            self.declaration(node, SymbolKind::Method, containers);
            return;
        }
        if node.kind() == "import_declaration" {
            self.record_import(node);
            return;
        }
        self.walk_children(node, containers, depth);
    }

    fn declaration(&mut self, node: Node<'_>, kind: SymbolKind, containers: &mut Vec<String>) {
        let name = node
            .child_by_field_name("name")
            .map(|name| self.pack.text(name).trim().to_owned())
            .unwrap_or_default();
        if name.is_empty() {
            return;
        }
        let visibility = self.pack.modifier_visibility(node, Visibility::Protected);
        let qualified = self.pack.qualified(containers, ".", ".", &name);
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
        let visibility = self.pack.modifier_visibility(node, Visibility::Protected);
        let qualified = self.pack.qualified(containers, ".", ".", &name);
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

    fn record_import(&mut self, node: Node<'_>) {
        let Some(path) =
            first_named_child_of(node, &["scoped_identifier", "identifier"])
        else {
            return;
        };
        let ref_name = self.pack.text(path).trim().to_owned();
        self.pack.push_import(ref_name, None, path);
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
