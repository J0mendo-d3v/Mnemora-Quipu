//! Python pack (feature `pack-b`, D14) — task T6.
//!
//! Kinds: `class`, `def`, `async def` and decorated definitions. The frozen
//! migration-005 vocabulary has no `async` literal, so an `async def` keeps its
//! function/method kind and the `async` marker plus every decorator live in the
//! symbol's `signature` (a decorated definition is emitted over the decorator
//! span, which is also why a decorator's line starts the symbol).
//!
//! Qualified names: class nesting (`Outer.Inner.method`); function bodies are
//! leaves (T5 rule), so a `def` inside a `def` is not extracted.
//!
//! Visibility/export: Python has no keyword modifiers, so both are best effort
//! from the name — a leading `_` is private, and a module-level public name is
//! `is_exported`.
//!
//! Imports: `import x` (one ref per module, no qualifier) and
//! `from x import y` (ref name = `x`, qualifier = the literal marker `from`:
//! a from-import binds several names at once, so storing just one of them would
//! be arbitrary — the ref records the form a resolution pass has to handle).

use tree_sitter::Node;

use super::{body_of, parse_tree, Pack, ANONYMOUS, MAX_WALK_DEPTH};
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
            "class_definition" | "function_definition" => {
                self.declare(node, node, containers, depth);
            }
            "decorated_definition" => {
                // The decorator wrapper is the symbol's span (its signature
                // carries the decorators); the inner declaration supplies the
                // name, kind and body.
                if let Some(definition) = node.child_by_field_name("definition") {
                    self.declare(node, definition, containers, depth);
                }
            }
            "import_statement" => self.record_import(node),
            "import_from_statement" => self.record_from_import(node),
            _ => self.walk_children(node, containers, depth),
        }
    }

    /// `span` is what the symbol's source range (and signature) covers,
    /// `declaration` what it names.
    fn declare(
        &mut self,
        span: Node<'_>,
        declaration: Node<'_>,
        containers: &mut Vec<String>,
        depth: usize,
    ) {
        let name = declaration
            .child_by_field_name("name")
            .map(|name| self.pack.text(name).trim().to_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| ANONYMOUS.to_owned());
        let is_class = declaration.kind() == "class_definition";
        let kind = if is_class {
            SymbolKind::Class
        } else if containers.is_empty() {
            SymbolKind::Function
        } else {
            SymbolKind::Method
        };
        let qualified = self.pack.qualified(containers, ".", ".", &name);
        let visibility = if name.starts_with('_') {
            Visibility::Private
        } else {
            Visibility::Public
        };
        let is_exported = containers.is_empty() && visibility == Visibility::Public;
        self.pack.push_symbol(
            span,
            kind,
            name.clone(),
            qualified,
            is_exported,
            body_of(declaration),
            visibility,
        );
        // Class members nest under the class; function bodies are leaves.
        if is_class && let Some(body) = body_of(declaration) {
            containers.push(name);
            self.walk_children(body, containers, depth + 1);
            containers.pop();
        }
    }

    fn record_import(&mut self, node: Node<'_>) {
        for index in 0..node.child_count() {
            let Some(child) = node.child(index) else {
                continue;
            };
            if node.field_name_for_child(index as u32) != Some("name") {
                continue;
            }
            let (ref_name, qualifier) = match child.kind() {
                "aliased_import" => (
                    child
                        .child_by_field_name("name")
                        .map(|name| self.pack.text(name).trim().to_owned())
                        .unwrap_or_default(),
                    child
                        .child_by_field_name("alias")
                        .map(|alias| self.pack.text(alias).trim().to_owned()),
                ),
                _ => (self.pack.text(child).trim().to_owned(), None),
            };
            self.pack.push_import(ref_name, qualifier, child);
        }
    }

    fn record_from_import(&mut self, node: Node<'_>) {
        let Some(module) = node.child_by_field_name("module_name") else {
            return;
        };
        let ref_name = self.pack.text(module).trim().to_owned();
        self.pack
            .push_import(ref_name, Some("from".to_owned()), module);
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
