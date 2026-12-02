//! Ruby pack (feature `pack-c`, D14) — task T6.
//!
//! Kinds: `class`, `module`, `def` (method when it sits in a class/module, else
//! function) and `attr_accessor`/`attr_reader`/`attr_writer` symbols as
//! properties.
//!
//! Qualified names use Ruby's own conventions: a constant path nests with `::`
//! (`Outer::Inner`) and an instance member with `#` (`Greeter#greet`,
//! `Greeter#name` for `attr_accessor :name`).
//!
//! Visibility is reported `public`. Ruby's visibility is *file state*
//! (`private`/`protected` keyword sections), not a per-declaration modifier, and
//! v1 does not model stateful section tracking; a leading `_` stays only a
//! naming convention here. `is_exported` is true for a declaration with no
//! container.
//!
//! Imports: `require 'json'` and `require_relative 'util/helper'` become one
//! deferred ref named after the required path, verbatim (a `require_relative`
//! path keeps its relative form — resolution is deferred, D13). `def self.x`
//! singleton methods are not extracted in v1 (not named by the T6 scope).

use tree_sitter::Node;

use super::{parse_tree, unquote, Pack, MAX_WALK_DEPTH};
use crate::codegraph::{ParsedFile, SymbolKind, Visibility};

pub(crate) fn extract(source: &str, tree: &tree_sitter::Tree, rel_path: &str) -> ParsedFile {
    parse_tree(source, tree, rel_path, |pack| {
        let mut walker = Walker { pack };
        let mut containers = Vec::new();
        walker.walk(tree.root_node(), &mut containers, 0);
    })
}

struct Walker<'a, 'p> {
    pack: &'a mut Pack<'p>,
}

impl Walker<'_, '_> {
    fn walk(&mut self, node: Node<'_>, containers: &mut Vec<String>, depth: usize) {
        if depth > MAX_WALK_DEPTH {
            return;
        }
        match node.kind() {
            "class" => self.container(node, SymbolKind::Class, containers, depth),
            "module" => self.container(node, SymbolKind::Module, containers, depth),
            "method" => {
                let kind = if containers.is_empty() {
                    SymbolKind::Function
                } else {
                    SymbolKind::Method
                };
                self.declaration(node, kind, containers, "#");
            }
            "call" => self.record_call(node, containers),
            _ => self.walk_children(node, containers, depth),
        }
    }

    fn declaration(
        &mut self,
        node: Node<'_>,
        kind: SymbolKind,
        containers: &mut Vec<String>,
        member_sep: &str,
    ) {
        let Some(name) = node
            .child_by_field_name("name")
            .map(|name| self.pack.text(name).trim().to_owned())
            .filter(|name| !name.is_empty())
        else {
            return;
        };
        let qualified = self.pack.qualified(containers, "::", member_sep, &name);
        let body = node.child_by_field_name("body");
        self.pack.push_symbol(
            node,
            kind,
            name,
            qualified,
            containers.is_empty(),
            body,
            Visibility::Public,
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
        let qualified = self.pack.qualified(containers, "::", "::", &name);
        self.pack.push_symbol(
            node,
            kind,
            name.clone(),
            qualified,
            containers.is_empty(),
            node.child_by_field_name("body"),
            Visibility::Public,
        );
        if let Some(body) = node.child_by_field_name("body") {
            containers.push(name);
            self.walk_children(body, containers, depth + 1);
            containers.pop();
        }
    }

    /// A call is either an attribute macro (`attr_accessor :name` — one property
    /// per symbol argument) or a require (`require 'json'` — one deferred ref).
    fn record_call(&mut self, node: Node<'_>, containers: &mut Vec<String>) {
        let Some(method) = node.child_by_field_name("method") else {
            return;
        };
        let method_name = self.pack.text(method).trim().to_owned();
        let Some(arguments) = node.child_by_field_name("arguments") else {
            return;
        };
        if method_name.starts_with("attr_") {
            for argument in named_children(arguments) {
                let name = self.pack.text(argument).trim().trim_start_matches(':');
                let name = unquote(name);
                if name.is_empty() {
                    continue;
                }
                let qualified = self.pack.qualified(containers, "::", "#", &name);
                self.pack.push_symbol(
                    argument,
                    SymbolKind::Property,
                    name,
                    qualified,
                    false,
                    None,
                    Visibility::Public,
                );
            }
            return;
        }
        if method_name == "require" || method_name == "require_relative" {
            let Some(path) = named_children(arguments).into_iter().next() else {
                return;
            };
            let ref_name = unquote(self.pack.text(path));
            self.pack.push_import(ref_name, None, path);
        }
    }

    fn walk_children(&mut self, node: Node<'_>, containers: &mut Vec<String>, depth: usize) {
        for child in named_children(node) {
            self.walk(child, containers, depth + 1);
        }
    }
}

fn named_children(node: Node<'_>) -> Vec<Node<'_>> {
    (0..node.child_count())
        .filter_map(|index| node.child(index))
        .filter(Node::is_named)
        .collect()
}
