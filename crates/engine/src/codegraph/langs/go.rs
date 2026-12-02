//! Go pack (feature `pack-b`, D14) — task T6.
//!
//! Kinds: `func`, methods (receiver-qualified), `type` struct, `type` interface,
//! other type specs as `type_alias`, `const` and `var`.
//!
//! Qualified names: Go has no declaration nesting, so a function keeps its bare
//! name and a method qualifies through its receiver (`func (s *Server) Start()`
//! -> `Server.Start`).
//!
//! Visibility/export is Go's own rule, not a heuristic: an identifier is
//! exported when its first character is upper case. `is_exported` carries that
//! bit and `visibility` mirrors it (public/private), because Go has no
//! modifier keywords.
//!
//! Imports: `import "fmt"` and grouped `import ( ... )` blocks, one deferred ref
//! per spec. The qualifier is the explicit alias when there is one (`_`, `.`,
//! `name`), otherwise the package name Go derives from the path's last segment.

use tree_sitter::Node;

use super::{parse_tree, simple_name, unquote, Pack, ANONYMOUS, MAX_WALK_DEPTH};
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
            "function_declaration" => {
                self.declaration(node, SymbolKind::Function, containers);
            }
            "method_declaration" => {
                // A method nests under its receiver type (the only container Go
                // gives a declaration).
                let mut scope = Vec::new();
                if let Some(receiver) = node
                    .child_by_field_name("receiver")
                    .and_then(|receiver| self.receiver_name(receiver))
                {
                    scope.push(receiver);
                }
                self.declaration(node, SymbolKind::Method, &mut scope);
            }
            "type_declaration" => {
                for child in named_children(node) {
                    match child.kind() {
                        "type_spec" => {
                            let kind = match child.child_by_field_name("type").map(|node| node.kind()) {
                                Some("struct_type") => SymbolKind::Struct,
                                Some("interface_type") => SymbolKind::Interface,
                                // `type Handler func(…)`, `type ID string`: a
                                // named alias of an existing type shape.
                                _ => SymbolKind::TypeAlias,
                            };
                            self.declaration(child, kind, containers);
                        }
                        "type_alias" => {
                            self.declaration(child, SymbolKind::TypeAlias, containers);
                        }
                        _ => {}
                    }
                }
            }
            "const_declaration" => {
                for child in named_children(node) {
                    if child.kind() != "const_spec" {
                        continue;
                    }
                    // One spec can bind several names (`const a, b = 1, 2`).
                    for name_node in named_children(child) {
                        if name_node.kind() == "identifier" {
                            self.push_named(child, SymbolKind::Constant, name_node, containers);
                        }
                    }
                }
            }
            "var_declaration" => {
                for child in named_children(node) {
                    if child.kind() != "var_spec" {
                        continue;
                    }
                    self.declaration(child, SymbolKind::Variable, containers);
                }
            }
            "import_declaration" => self.record_imports(node),
            _ => self.walk_children(node, containers, depth),
        }
    }

    fn declaration(&mut self, node: Node<'_>, kind: SymbolKind, containers: &mut Vec<String>) {
        let name = node
            .child_by_field_name("name")
            .map(|name| self.pack.text(name).trim().to_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| ANONYMOUS.to_owned());
        self.emit(node, kind, name, containers, declaration_body(node));
    }

    /// One name of a multi-binding spec (`const a, b = 1, 2`).
    fn push_named(
        &mut self,
        spec: Node<'_>,
        kind: SymbolKind,
        name_node: Node<'_>,
        containers: &mut Vec<String>,
    ) {
        let name = self.pack.text(name_node).trim().to_owned();
        if name.is_empty() {
            return;
        }
        self.emit(spec, kind, name, containers, declaration_body(spec));
    }

    /// Shared row assembly: Go's export bit decides both visibility and
    /// `is_exported` (no modifier keywords in the language).
    fn emit(
        &mut self,
        node: Node<'_>,
        kind: SymbolKind,
        name: String,
        containers: &mut Vec<String>,
        body: Option<Node<'_>>,
    ) {
        let (exported, visibility) = go_visibility(&name);
        let qualified = self.pack.qualified(containers, ".", ".", &name);
        self.pack
            .push_symbol(node, kind, name, qualified, exported, body, visibility);
    }

    /// Receiver type of a method (`(s *Server)` -> `Server`).
    fn receiver_name(&self, receiver: Node<'_>) -> Option<String> {
        let parameter = receiver.named_child(0)?;
        let type_node = parameter.child_by_field_name("type")?;
        let raw = self.pack.text(type_node).trim();
        let raw = raw.trim_start_matches(['*', '&', '^']);
        let raw = raw.split('[').next().unwrap_or(raw);
        let name = simple_name(raw);
        (!name.is_empty()).then_some(name)
    }

    /// `import "fmt"` / `import ( alias "path" )`: one ref per spec.
    fn record_imports(&mut self, node: Node<'_>) {
        for child in named_children(node) {
            match child.kind() {
                "import_spec" => self.record_import(child),
                "import_spec_list" => {
                    for spec in named_children(child) {
                        if spec.kind() == "import_spec" {
                            self.record_import(spec);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn record_import(&mut self, spec: Node<'_>) {
        let Some(path) = spec.child_by_field_name("path") else {
            return;
        };
        let ref_name = unquote(self.pack.text(path));
        if ref_name.is_empty() {
            return;
        }
        let qualifier = spec
            .child_by_field_name("name")
            .map(|name| self.pack.text(name).trim().to_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| simple_name(&ref_name));
        self.pack.push_import(ref_name, Some(qualifier), path);
    }

    fn walk_children(&mut self, node: Node<'_>, containers: &mut Vec<String>, depth: usize) {
        for child in named_children(node) {
            self.walk(child, containers, depth + 1);
        }
    }
}

/// Canonical-body field of a Go declaration: the function block, the type
/// expression or the value — never the identifier, so a rename keeps the
/// `(qualified_name, body_hash)` lineage rule meaningful (D13).
fn declaration_body(node: Node<'_>) -> Option<Node<'_>> {
    node.child_by_field_name("body")
        .or_else(|| node.child_by_field_name("type"))
        .or_else(|| node.child_by_field_name("value"))
}

/// Go export rule + the closest visibility literal (Go has no modifiers).
fn go_visibility(name: &str) -> (bool, Visibility) {
    let exported = name.chars().next().is_some_and(char::is_uppercase);
    let visibility = if exported {
        Visibility::Public
    } else {
        Visibility::Private
    };
    (exported, visibility)
}

fn named_children(node: Node<'_>) -> Vec<Node<'_>> {
    (0..node.child_count())
        .filter_map(|index| node.child(index))
        .filter(Node::is_named)
        .collect()
}
