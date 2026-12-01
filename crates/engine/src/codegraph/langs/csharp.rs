//! C# pack (feature `pack-c`, D14) — task T6.
//!
//! Kinds: `class`, `interface`, `enum`, `struct`, methods and properties.
//! A `record` is extracted as [`SymbolKind::Class`]: the frozen migration-005
//! vocabulary has no `record` literal, and a record is a reference type
//! (documented choice, same rule as the Java pack).
//!
//! Qualified names: namespace nesting is the container chain. Both namespace
//! forms are honoured — a braced `namespace X { … }` nests during the walk,
//! and a file-scoped `namespace X;` prefixes every following declaration.
//! Example: `namespace Acme.Core; public class App { public int Size { get; } }`
//! yields `Acme.Core.App` and `Acme.Core.App.Size`.
//!
//! Visibility: `public`/`protected`/`internal`/`private` map directly
//! (`internal` -> `protected`, the closest existing literal). A declaration
//! with no modifier is reported `protected`: C# defaults to `private` for
//! members and `internal` for top-level types, and neither may read as
//! `public`. `is_exported` is true exactly for an explicit `public`.
//!
//! Imports: `using` directives (`global using`, `static using` and `using X =
//! Y` aliases included) become one deferred ref per directive.

use tree_sitter::Node;

use super::{parse_tree, Pack, MAX_WALK_DEPTH};
use crate::codegraph::{ParsedFile, SymbolKind, Visibility};

pub(crate) fn extract(source: &str, tree: &tree_sitter::Tree, rel_path: &str) -> ParsedFile {
    parse_tree(source, tree, rel_path, |pack| {
        let file_namespace = file_scoped_namespace(pack, tree.root_node());
        let mut walker = Walker { pack };
        let mut containers: Vec<String> = file_namespace.into_iter().collect();
        walker.walk(tree.root_node(), &mut containers, 0);
    })
}

/// `namespace Acme.Core;` (C# 10) scopes the rest of the file.
fn file_scoped_namespace(pack: &Pack<'_>, root: Node<'_>) -> Option<String> {
    let declaration = (0..root.child_count())
        .filter_map(|index| root.child(index))
        .find(|child| child.kind() == "file_scoped_namespace_declaration")?;
    let name = declaration.child_by_field_name("name")?;
    let name = pack.text(name).trim().to_owned();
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
            "namespace_declaration" => Some(SymbolKind::Namespace),
            "class_declaration" | "record_declaration" => Some(SymbolKind::Class),
            "struct_declaration" => Some(SymbolKind::Struct),
            "interface_declaration" => Some(SymbolKind::Interface),
            "enum_declaration" => Some(SymbolKind::Enum),
            _ => None,
        };
        if let Some(kind) = kind {
            self.container(node, kind, containers, depth);
            return;
        }
        match node.kind() {
            "method_declaration" => self.declaration(node, SymbolKind::Method, containers, None),
            "property_declaration" => {
                // A property's identity is its accessor/expression body, never
                // its name (rename tolerance, D13).
                let body = node
                    .child_by_field_name("accessors")
                    .or_else(|| node.child_by_field_name("value"));
                self.declaration(node, SymbolKind::Property, containers, body);
            }
            "using_directive" => self.record_using(node),
            "file_scoped_namespace_declaration" => {}
            _ => self.walk_children(node, containers, depth),
        }
    }

    fn declaration(
        &mut self,
        node: Node<'_>,
        kind: SymbolKind,
        containers: &mut Vec<String>,
        body: Option<Node<'_>>,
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
        let body = body.or_else(|| node.child_by_field_name("body"));
        self.pack.push_symbol(
            node,
            kind,
            name,
            qualified,
            visibility == Visibility::Public,
            body,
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

    /// `using System.Text;` / `global using X;` / `using Alias = A.B;`
    /// (the alias becomes the ref's qualifier).
    fn record_using(&mut self, node: Node<'_>) {
        let text = self.pack.text(node);
        let mut body = text.trim().trim_end_matches(';').trim();
        body = body.strip_prefix("global ").unwrap_or(body).trim();
        body = body.strip_prefix("using ").unwrap_or(body).trim();
        body = body.strip_prefix("static ").unwrap_or(body).trim();
        if let Some((alias, target)) = body.split_once('=') {
            self.pack.push_import(
                target.trim().to_owned(),
                Some(alias.trim().to_owned()),
                node,
            );
        } else {
            self.pack.push_import(body.to_owned(), None, node);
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
