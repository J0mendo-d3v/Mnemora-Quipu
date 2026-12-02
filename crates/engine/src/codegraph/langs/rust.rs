//! Rust pack (feature `pack-b`, D14) — task T6.
//!
//! Kinds: `fn`/`struct`/`enum`/`trait`/`mod`/`const`/`static`/`type` plus the
//! `impl` block as a namespace container, so methods qualify as `Type.method`.
//! `static` items are [`SymbolKind::Constant`]: the frozen migration-005 kind
//! vocabulary has no `static` literal and a static is a const-shaped item.
//!
//! Qualified names: Rust's mod-path nesting (`mod outer { fn inner }` ->
//! `outer.inner`); an `impl` block nests under its container (`mod m { impl
//! Foo { fn bar } }` -> `m.Foo.bar`). A declaration with no name falls back to
//! `<relpath>::<name>` (the shared [`Pack::qualified`] rule).
//!
//! Visibility: `pub` -> public, `pub(crate)`/`pub(super)`/`pub(in ...)` ->
//! protected (crate-restricted is the closest existing literal), no modifier ->
//! private. `is_exported` is best effort: true only for a plain `pub` item.
//!
//! Imports: `use` paths become one deferred ref per imported path,
//! `a::{b, c}` groups one ref per item (`self` skipped) and `as` aliases set
//! the local binding as the ref's qualifier.
//!
//! Function bodies are leaves (T5 rule): locals and parameters are not
//! navigable nodes.

use tree_sitter::Node;

use super::{body_of, parse_tree, simple_name, Pack, ANONYMOUS, MAX_WALK_DEPTH};
use crate::codegraph::{ParsedFile, SymbolKind, Visibility};

pub(crate) fn extract(source: &str, tree: &tree_sitter::Tree, rel_path: &str) -> ParsedFile {
    parse_tree(source, tree, rel_path, |pack| {
        let mut walker = Walker { pack };
        let mut containers = Vec::new();
        walker.walk(tree.root_node(), &mut containers, false, 0);
    })
}

struct Walker<'a, 'p> {
    pack: &'a mut Pack<'p>,
}

impl Walker<'_, '_> {
    /// `in_type` distinguishes a type's members (methods) from a module's
    /// items (functions): `mod m { fn f() }` is a function, `impl T { fn f() }`
    /// a method.
    fn walk(
        &mut self,
        node: Node<'_>,
        containers: &mut Vec<String>,
        in_type: bool,
        depth: usize,
    ) {
        if depth > MAX_WALK_DEPTH {
            return;
        }
        match node.kind() {
            "function_item" | "function_signature_item" => {
                let kind = if in_type {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                self.declaration(node, kind, containers);
            }
            "struct_item" => self.container(node, SymbolKind::Struct, containers, depth),
            "enum_item" => self.container(node, SymbolKind::Enum, containers, depth),
            "trait_item" => self.container(node, SymbolKind::Trait, containers, depth),
            "mod_item" => self.container(node, SymbolKind::Module, containers, depth),
            "impl_item" => self.impl_block(node, containers, depth),
            "const_item" | "static_item" => self.declaration(node, SymbolKind::Constant, containers),
            "type_item" => self.declaration(node, SymbolKind::TypeAlias, containers),
            "use_declaration" => self.record_use(node),
            _ => self.walk_children(node, containers, in_type, depth),
        }
    }

    /// An `impl` block is a namespace container named after the implemented
    /// type; its members nest under that name.
    fn impl_block(&mut self, node: Node<'_>, containers: &mut Vec<String>, depth: usize) {
        let owner = node
            .child_by_field_name("type")
            .map(|type_node| simple_name(self.pack.text(type_node)))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| ANONYMOUS.to_owned());
        let qualified = self.pack.qualified(containers, ".", ".", &owner);
        self.pack.push_symbol(
            node,
            SymbolKind::Namespace,
            owner.clone(),
            qualified,
            false,
            body_of(node),
            Visibility::Public,
        );
        if let Some(body) = body_of(node) {
            containers.push(owner);
            self.walk_children(body, containers, true, depth + 1);
            containers.pop();
        }
    }

    fn declaration(&mut self, node: Node<'_>, kind: SymbolKind, containers: &mut Vec<String>) {
        let name = self.name(node);
        let qualified = self.pack.qualified(containers, ".", ".", &name);
        let visibility = self.pack.modifier_visibility(node, Visibility::Private);
        self.pack.push_symbol(
            node,
            kind,
            name,
            qualified,
            visibility == Visibility::Public,
            body_of(node),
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
        let name = self.name(node);
        let qualified = self.pack.qualified(containers, ".", ".", &name);
        let visibility = self.pack.modifier_visibility(node, Visibility::Private);
        self.pack.push_symbol(
            node,
            kind,
            name.clone(),
            qualified,
            visibility == Visibility::Public,
            body_of(node),
            visibility,
        );
        if let Some(body) = body_of(node) {
            containers.push(name);
            self.walk_children(body, containers, kind == SymbolKind::Trait, depth + 1);
            containers.pop();
        }
    }

    /// `use a::b::{c, d as e};` — the ref name is the path a later resolution
    /// pass has to resolve; the qualifier is the local binding.
    fn record_use(&mut self, node: Node<'_>) {
        let Some(argument) = node.child_by_field_name("argument") else {
            return;
        };
        let raw = self.pack.text(argument).trim();

        if let Some((prefix, rest)) = raw.split_once("::{") {
            let prefix: String = prefix.split_whitespace().collect();
            for item in rest.trim_end_matches('}').split(',') {
                let item = item.trim();
                if item.is_empty() || item == "self" {
                    continue;
                }
                let (name, alias) = split_alias(item);
                let ref_name = format!("{prefix}::{name}");
                let qualifier = alias.unwrap_or_else(|| name.to_owned());
                self.pack.push_import(ref_name, Some(qualifier), argument);
            }
            return;
        }

        let (path, alias) = split_alias(raw);
        let path: String = path.split_whitespace().collect();
        let qualifier = alias.unwrap_or_else(|| simple_name(&path));
        self.pack.push_import(path, Some(qualifier), argument);
    }

    fn name(&self, node: Node<'_>) -> String {
        node.child_by_field_name("name")
            .map(|name| self.pack.text(name).trim().to_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| ANONYMOUS.to_owned())
    }

    fn walk_children(
        &mut self,
        node: Node<'_>,
        containers: &mut Vec<String>,
        in_type: bool,
        depth: usize,
    ) {
        for index in 0..node.child_count() {
            if let Some(child) = node.child(index)
                && child.is_named()
            {
                self.walk(child, containers, in_type, depth + 1);
            }
        }
    }
}

/// `std::fmt as f` -> (`std::fmt`, `Some("f")`).
fn split_alias(text: &str) -> (&str, Option<String>) {
    match text.split_once(" as ") {
        Some((path, alias)) => (path.trim(), Some(alias.trim().to_owned())),
        None => (text.trim(), None),
    }
}
