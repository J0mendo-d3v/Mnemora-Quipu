//! C/C++ pack (feature `pack-c`, D14) — task T6. One extractor covers both
//! grammars: C is the subset, and both share the declarator spine that carries
//! a declaration's name.
//!
//! Kinds: `function` (C and C++), `struct` (both), `enum` (both), `class` and
//! `namespace` (C++), `type_alias` (`typedef` in both, `using X = Y` in C++).
//! A function defined inside a class/struct body is a `method`. A typedef keeps
//! the struct it names: `typedef struct Point { … } Vec;` emits the struct and
//! the alias (a `struct` without a body is a *reference*, never emitted).
//!
//! Qualified names are minimal (D14): C has no declaration nesting, so names
//! are file-scoped; C++ nests through namespaces (`geo.Shape.area`). An
//! out-of-line member definition keeps its grammar text as the name
//! (`Foo::bar`), because the pack does not resolve types.
//!
//! Templates: a `template` wrapper is walked only for class/struct/enum/alias
//! declarations. Function templates are skipped (an instantiated template has
//! no stable identity in v1) and never break the walk.
//!
//! Visibility: C has no modifiers and C++ `public:`/`private:` sections are
//! stateful, so both are reported `public` at file scope. `is_exported` is true
//! for a declaration with no container (linkage rules are not modelled).
//!
//! Imports: `#include <x>` / `#include "x"` become one deferred ref named after
//! the header.

use tree_sitter::Node;

use super::{body_of, parse_tree, Pack, ANONYMOUS, MAX_WALK_DEPTH};
use crate::codegraph::{ParsedFile, SymbolKind, Visibility};

pub(crate) fn extract_c(source: &str, tree: &tree_sitter::Tree, rel_path: &str) -> ParsedFile {
    extract(source, tree, rel_path, false)
}

pub(crate) fn extract_cpp(source: &str, tree: &tree_sitter::Tree, rel_path: &str) -> ParsedFile {
    extract(source, tree, rel_path, true)
}

fn extract(source: &str, tree: &tree_sitter::Tree, rel_path: &str, cpp: bool) -> ParsedFile {
    parse_tree(source, tree, rel_path, |pack| {
        let mut walker = Walker { pack, cpp };
        let mut containers = Vec::new();
        walker.walk(tree.root_node(), &mut containers, 0);
    })
}

struct Walker<'a, 'p> {
    pack: &'a mut Pack<'p>,
    /// C++ grammar (adds classes, namespaces, templates and `using` aliases).
    cpp: bool,
}

impl Walker<'_, '_> {
    fn walk(&mut self, node: Node<'_>, containers: &mut Vec<String>, depth: usize) {
        if depth > MAX_WALK_DEPTH {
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
            "struct_specifier" => self.container(node, SymbolKind::Struct, containers, depth),
            "class_specifier" if self.cpp => {
                self.container(node, SymbolKind::Class, containers, depth)
            }
            "enum_specifier" => {
                // An enum used as a type (`enum Color x;`) has no body: it is a
                // reference, not a declaration.
                if body_of(node).is_some() {
                    self.declaration(node, SymbolKind::Enum, containers);
                }
            }
            "namespace_definition" if self.cpp => {
                self.container(node, SymbolKind::Namespace, containers, depth)
            }
            "type_definition" => {
                self.declaration(node, SymbolKind::TypeAlias, containers);
                // The aliased type may be a struct/enum definition of its own.
                self.walk_children(node, containers, depth);
            }
            "alias_declaration" if self.cpp => {
                self.declaration(node, SymbolKind::TypeAlias, containers);
            }
            "template_declaration" if self.cpp => self.template(node, containers, depth),
            "preproc_include" => self.record_include(node),
            _ => self.walk_children(node, containers, depth),
        }
    }

    /// A template wrapper only contributes its class/struct/enum/alias
    /// declarations; function templates are skipped safely.
    fn template(&mut self, node: Node<'_>, containers: &mut Vec<String>, depth: usize) {
        for index in 0..node.child_count() {
            let Some(child) = node.child(index) else {
                continue;
            };
            if matches!(
                child.kind(),
                "class_specifier"
                    | "struct_specifier"
                    | "enum_specifier"
                    | "alias_declaration"
                    | "type_definition"
                    | "namespace_definition"
            ) {
                self.walk(child, containers, depth + 1);
            }
        }
    }

    fn declaration(&mut self, node: Node<'_>, kind: SymbolKind, containers: &mut Vec<String>) {
        let name = node
            .child_by_field_name("declarator")
            .and_then(|declarator| self.declarator_name(declarator))
            .or_else(|| {
                node.child_by_field_name("name")
                    .map(|name| self.pack.text(name).trim().to_owned())
            })
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| ANONYMOUS.to_owned());
        let qualified = self.pack.qualified(containers, ".", ".", &name);
        self.pack.push_symbol(
            node,
            kind,
            name,
            qualified,
            containers.is_empty(),
            body_of(node),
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
        if body_of(node).is_none() {
            return;
        }
        let name = node
            .child_by_field_name("name")
            .map(|name| self.pack.text(name).trim().to_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| ANONYMOUS.to_owned());
        let qualified = self.pack.qualified(containers, ".", ".", &name);
        let visibility = Visibility::Public;
        self.pack.push_symbol(
            node,
            kind,
            name.clone(),
            qualified,
            containers.is_empty(),
            body_of(node),
            visibility,
        );
        if let Some(body) = body_of(node) {
            containers.push(name);
            self.walk_children(body, containers, depth + 1);
            containers.pop();
        }
    }

    /// Walk the declarator spine (`pointer_declarator` -> `function_declarator`
    /// -> ...) down to the identifier that names the declaration.
    fn declarator_name(&self, mut node: Node<'_>) -> Option<String> {
        while let Some(inner) = node.child_by_field_name("declarator") {
            node = inner;
        }
        matches!(
            node.kind(),
            "identifier"
                | "field_identifier"
                | "type_identifier"
                | "qualified_identifier"
                | "destructor_name"
                | "operator_name"
        )
        .then(|| self.pack.text(node).trim().to_owned())
        .filter(|name| !name.is_empty())
    }

    /// `#include <stdio.h>` / `#include "local.h"` -> `stdio.h` / `local.h`.
    fn record_include(&mut self, node: Node<'_>) {
        let Some(path) = node.child_by_field_name("path") else {
            return;
        };
        let ref_name = self
            .pack
            .text(path)
            .trim()
            .trim_start_matches('<')
            .trim_end_matches('>')
            .trim_matches('"')
            .to_owned();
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
