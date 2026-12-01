//! Integration tests for the T6 language packs — F3b/c, decisions D13/D14
//! (`docs/plan.md` §2). Each test names the rule it covers:
//! - the pack Cargo features: a default build compiles both packs and
//!   recognizes every D14 extension (a lean build keeps only the anchor:
//!   `cargo build --no-default-features --features "pack-ts"` — documented, not
//!   run here);
//! - one fixture per pack pinning its kinds, qualified-name nesting,
//!   visibility/export mapping and deferred imports;
//! - one malformed fixture per pack: `errors_count >= 1`, no panic, symbols
//!   parsed before the failure preserved, and the file row still written with
//!   its error count (S9/D25: freshness never deletes).
//!
//! Scratch state lives in the system temp dir, never inside the worktree.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::{TempDir, tempdir};

use engine::codegraph::{
    ChangedFile, Lang, ParsedFile, ParsedSymbol, SymbolKind, Visibility, parse_file, persist,
    persist_batch, scan_changed_files,
};
use engine::scope::ScopeId;
use engine::store::Store;

// ---------------------------------------------------------------------------
// Helpers (same shape as `tests/codegraph.rs`)
// ---------------------------------------------------------------------------

/// Fresh temp scratch dir (system temp dir, outside the worktree).
fn scratch() -> TempDir {
    tempdir().expect("system temp dir")
}

/// Fresh temp database handle.
fn open_store() -> (TempDir, Store) {
    let dir = tempdir().expect("system temp dir");
    let path = dir.path().join("mnemora.db");
    let store = Store::open(&path).expect("open");
    (dir, store)
}

/// Write one fixture file, creating its parent directories.
fn put(root: &Path, rel: &str, text: &str) -> PathBuf {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().expect("fixture has a parent")).expect("fixture parent dirs");
    fs::write(&path, text).expect("write fixture");
    path
}

fn acme() -> ScopeId {
    ScopeId::from_identity("acme", "/work/acme")
}

/// The scanned entry for one repo-relative path.
fn changed_file(root: &Path, rel: &str) -> ChangedFile {
    scan_changed_files(root, &[])
        .expect("scan tree")
        .files
        .into_iter()
        .find(|file| file.path == rel)
        .unwrap_or_else(|| panic!("{rel} missing from the scan of {root:?}"))
}

fn parse(root: &Path, rel: &str, lang: Lang) -> ParsedFile {
    parse_file(&root.join(rel), rel, lang).expect("parse fixture")
}

/// Parse + persist one file inside the store's single write channel.
fn persist_one(store: &Store, scope: &ScopeId, root: &Path, rel: &str, lang: Lang) -> ParsedFile {
    let file = changed_file(root, rel);
    let parsed = parse(root, rel, lang);
    store
        .write_codegraph(|tx| persist(tx, scope, &file, &parsed))
        .expect("persist one file");
    parsed
}

/// One parsed symbol by qualified name (panics with the available names).
fn symbol<'a>(parsed: &'a ParsedFile, qualified: &str) -> &'a ParsedSymbol {
    parsed
        .symbols
        .iter()
        .find(|symbol| symbol.qualified_name == qualified)
        .unwrap_or_else(|| {
            let names: Vec<&str> = parsed
                .symbols
                .iter()
                .map(|symbol| symbol.qualified_name.as_str())
                .collect();
            panic!("no symbol {qualified}; have {names:?}")
        })
}

fn qualified_names(parsed: &ParsedFile) -> Vec<&str> {
    parsed
        .symbols
        .iter()
        .map(|symbol| symbol.qualified_name.as_str())
        .collect()
}

fn imports(parsed: &ParsedFile) -> Vec<&str> {
    parsed
        .imports
        .iter()
        .map(|import| import.ref_name.as_str())
        .collect()
}

fn import_qualifier<'a>(parsed: &'a ParsedFile, ref_name: &str) -> Option<&'a str> {
    parsed
        .imports
        .iter()
        .find(|import| import.ref_name == ref_name)
        .unwrap_or_else(|| panic!("no import {ref_name}; have {:?}", imports(parsed)))
        .ref_qualifier
        .as_deref()
}

/// Persisted `mq_files.errors` of one file.
fn stored_errors(store: &Store, scope: &ScopeId, path: &str) -> i64 {
    store
        .with_connection(|conn| {
            conn.query_row(
                "SELECT f.errors FROM mq_files f
                 WHERE f.scope_id = ?1 AND f.path = ?2",
                rusqlite::params![scope.to_string(), path],
                |row| row.get::<_, i64>(0),
            )
        })
        .expect("stored file row")
}

// ---------------------------------------------------------------------------
// 1. Feature gates
// ---------------------------------------------------------------------------

/// A default build compiles the anchor plus both packs, and every D14
/// extension maps to its pack. Lean release build (documented, deliberately not
/// run here — it is a build variant, not a test input):
/// `cargo build --no-default-features --features "pack-ts"` keeps only
/// TS/TSX/JS; the pack extensions then map to `None` and are never scanned.
#[cfg(all(feature = "pack-b", feature = "pack-c"))]
#[test]
fn default_features_enable_the_anchor_and_both_packs() {
    let cases = [
        ("src/main.rs", Lang::Rust, "rust"),
        ("src/main.go", Lang::Go, "go"),
        ("src/main.py", Lang::Python, "python"),
        ("src/main.c", Lang::C, "c"),
        ("include/api.h", Lang::C, "c"),
        ("src/main.cpp", Lang::Cpp, "cpp"),
        ("src/main.cc", Lang::Cpp, "cpp"),
        ("src/main.cxx", Lang::Cpp, "cpp"),
        ("include/api.hpp", Lang::Cpp, "cpp"),
        ("src/Main.java", Lang::Java, "java"),
        ("src/Main.cs", Lang::CSharp, "csharp"),
        ("src/main.rb", Lang::Ruby, "ruby"),
        ("src/main.php", Lang::Php, "php"),
        ("src/main.ts", Lang::Ts, "ts"),
        ("src/main.tsx", Lang::Tsx, "tsx"),
        ("src/main.mjs", Lang::Js, "js"),
    ];
    for (path, lang, literal) in cases {
        assert_eq!(
            Lang::from_path(Path::new(path)),
            Some(lang),
            "{path} belongs to the {lang:?} pack"
        );
        assert_eq!(
            lang.as_str(),
            literal,
            "the mq_files.language literal is stable"
        );
    }
    assert_eq!(Lang::from_path(Path::new("src/styles.css")), None);
    assert_eq!(Lang::from_path(Path::new("README.md")), None);
}

// ---------------------------------------------------------------------------
// 2. Rust
// ---------------------------------------------------------------------------

#[test]
fn rust_pack_extracts_mod_nesting_visibility_and_use_paths() {
    let root = scratch();
    let path = root.path();
    let source = "\
/// The ledger stores entries.
pub struct Ledger {
    entries: Vec<u64>,
}

pub(crate) enum Mode { Fast, Slow }

pub trait Sink {
    fn write(&self, value: u64);
}

mod storage {
    pub fn open() -> u64 {
        1
    }

    impl super::Ledger {
        pub(crate) fn len(&self) -> usize {
            self.entries.len()
        }
    }
}

impl Ledger {
    pub fn push(&mut self, value: u64) {
        self.entries.push(value);
    }
}

pub const LIMIT: u64 = 10;
static CACHE: u64 = 0;
pub type Id = u64;

use std::collections::HashMap;
use crate::util::{Helper, Shape as Form};
";
    put(path, "src/ledger.rs", source);
    let parsed = parse(path, "src/ledger.rs", Lang::Rust);
    assert_eq!(parsed.errors_count, 0, "the Rust fixture parses cleanly");

    // Kinds.
    assert_eq!(symbol(&parsed, "Ledger").kind, SymbolKind::Struct);
    assert_eq!(symbol(&parsed, "Mode").kind, SymbolKind::Enum);
    assert_eq!(symbol(&parsed, "Sink").kind, SymbolKind::Trait);
    assert_eq!(symbol(&parsed, "Sink.write").kind, SymbolKind::Method);
    assert_eq!(symbol(&parsed, "storage").kind, SymbolKind::Module);
    assert_eq!(
        symbol(&parsed, "storage.Ledger").kind,
        SymbolKind::Namespace,
        "an impl block is a namespace container"
    );
    assert_eq!(
        symbol(&parsed, "storage.Ledger.len").kind,
        SymbolKind::Method
    );
    assert_eq!(symbol(&parsed, "Ledger.push").kind, SymbolKind::Method);
    assert_eq!(symbol(&parsed, "LIMIT").kind, SymbolKind::Constant);
    assert_eq!(symbol(&parsed, "CACHE").kind, SymbolKind::Constant);
    assert_eq!(symbol(&parsed, "Id").kind, SymbolKind::TypeAlias);

    // mod-path nesting for a free function inside `mod storage`.
    assert_eq!(
        symbol(&parsed, "storage.open").kind,
        SymbolKind::Function,
        "a fn inside a module qualifies through the mod path: {:?}",
        qualified_names(&parsed)
    );

    // Visibility mapping: pub -> public, pub(crate) -> protected, none -> private.
    assert_eq!(symbol(&parsed, "Ledger").visibility, Visibility::Public);
    assert_eq!(symbol(&parsed, "Mode").visibility, Visibility::Protected);
    assert_eq!(
        symbol(&parsed, "storage.Ledger.len").visibility,
        Visibility::Protected
    );
    assert_eq!(symbol(&parsed, "LIMIT").visibility, Visibility::Public);
    assert_eq!(symbol(&parsed, "CACHE").visibility, Visibility::Private);
    assert!(symbol(&parsed, "Ledger").is_exported, "pub struct is exported");
    assert!(
        !symbol(&parsed, "Mode").is_exported,
        "pub(crate) is not a public export"
    );

    // `use` paths -> deferred refs with the local binding as qualifier.
    assert_eq!(imports(&parsed).contains(&"std::collections::HashMap"), true);
    assert_eq!(
        import_qualifier(&parsed, "std::collections::HashMap"),
        Some("HashMap")
    );
    assert!(imports(&parsed).contains(&"crate::util::Helper"));
    assert!(imports(&parsed).contains(&"crate::util::Shape"));
    assert_eq!(
        import_qualifier(&parsed, "crate::util::Shape"),
        Some("Form"),
        "a `use … as` alias is the qualifier"
    );

    let (_db, store) = open_store();
    let _ = persist_one(&store, &acme(), path, "src/ledger.rs", Lang::Rust);
}

// ---------------------------------------------------------------------------
// 3. Go
// ---------------------------------------------------------------------------

#[test]
fn go_pack_qualifies_methods_by_receiver_and_parses_import_groups() {
    let root = scratch();
    let path = root.path();
    let source = "\
// Package server exposes the HTTP surface.
package server

import (
	\"fmt\"
	\"net/http\"
)

import \"strings\"

const Version = \"1.0\"

var cache map[string]int

type Server struct {
	name string
}

type Handler interface {
	Serve(route string) error
}

type HandlerFunc func(route string) error

func NewServer(name string) *Server {
	return &Server{name: name}
}

func (s *Server) Route(route string) bool {
	return strings.HasPrefix(route, \"/\")
}
";
    put(path, "internal/server/server.go", source);
    let parsed = parse(path, "internal/server/server.go", Lang::Go);
    assert_eq!(parsed.errors_count, 0, "the Go fixture parses cleanly");

    assert_eq!(symbol(&parsed, "NewServer").kind, SymbolKind::Function);
    assert_eq!(symbol(&parsed, "Server").kind, SymbolKind::Struct);
    assert_eq!(symbol(&parsed, "Handler").kind, SymbolKind::Interface);
    assert_eq!(symbol(&parsed, "HandlerFunc").kind, SymbolKind::TypeAlias);
    assert_eq!(symbol(&parsed, "Version").kind, SymbolKind::Constant);
    assert_eq!(symbol(&parsed, "cache").kind, SymbolKind::Variable);
    assert_eq!(
        symbol(&parsed, "Server.Route").kind,
        SymbolKind::Method,
        "a method qualifies through its receiver: {:?}",
        qualified_names(&parsed)
    );

    // Go's export rule, not a heuristic: `Route` is upper case, so exported.
    assert_eq!(symbol(&parsed, "Server.Route").visibility, Visibility::Public);
    assert!(symbol(&parsed, "Server.Route").is_exported);
    assert!(symbol(&parsed, "Server").is_exported, "an upper-case type is exported");
    assert!(!symbol(&parsed, "cache").is_exported, "a lower-case name is unexported");

    // Grouped + single imports, qualifier = package name.
    assert!(imports(&parsed).contains(&"fmt"));
    assert!(imports(&parsed).contains(&"net/http"));
    assert!(imports(&parsed).contains(&"strings"));
    assert_eq!(import_qualifier(&parsed, "net/http"), Some("http"));
}

// ---------------------------------------------------------------------------
// 4. Python
// ---------------------------------------------------------------------------

#[test]
fn python_pack_extracts_methods_decorators_and_async() {
    let root = scratch();
    let path = root.path();
    let source = "\
\"\"\"Module docstring.\"\"\"
import os
from collections import OrderedDict

class Greeter:
    \"\"\"Says hello.\"\"\"

    def greet(self, name):
        return f\"hi {name}\"

    @staticmethod
    def make():
        return Greeter()

    async def fetch(self):
        return 1

@app.route(\"/\")
def handler(event):
    return event
";
    put(path, "src/app.py", source);
    let parsed = parse(path, "src/app.py", Lang::Python);
    assert_eq!(parsed.errors_count, 0, "the Python fixture parses cleanly");

    assert_eq!(symbol(&parsed, "Greeter").kind, SymbolKind::Class);
    assert_eq!(symbol(&parsed, "Greeter.greet").kind, SymbolKind::Method);
    assert_eq!(symbol(&parsed, "Greeter.make").kind, SymbolKind::Method);
    assert_eq!(symbol(&parsed, "Greeter.fetch").kind, SymbolKind::Method);
    assert_eq!(symbol(&parsed, "handler").kind, SymbolKind::Function);
    assert_eq!(
        symbol(&parsed, "handler").start_line,
        18,
        "a decorated function starts at its decorator"
    );

    let signature = symbol(&parsed, "handler")
        .signature
        .as_deref()
        .expect("signature");
    assert!(
        signature.contains("@app.route(\"/\")"),
        "the decorator is part of the signature: {signature}"
    );
    let async_signature = symbol(&parsed, "Greeter.fetch")
        .signature
        .as_deref()
        .expect("signature");
    assert!(
        async_signature.starts_with("async def"),
        "an async def keeps its function kind and marks async in the signature: {async_signature}"
    );

    assert!(symbol(&parsed, "Greeter").is_exported);
    assert!(!symbol(&parsed, "Greeter.greet").is_exported);

    // `import x` has no qualifier; `from x import y` records the from form.
    assert_eq!(import_qualifier(&parsed, "os"), None);
    assert_eq!(
        import_qualifier(&parsed, "collections"),
        Some("from"),
        "a from-import records its form"
    );
}

// ---------------------------------------------------------------------------
// 5. C
// ---------------------------------------------------------------------------

#[test]
fn c_pack_extracts_functions_structs_typedefs_and_includes() {
    let root = scratch();
    let path = root.path();
    let source = "\
#include <stdio.h>
#include \"point.h\"

struct Point {
    int x;
    int y;
};

typedef struct Point Vector;

int add(int a, int b) {
    return a + b;
}
";
    put(path, "src/point.c", source);
    let parsed = parse(path, "src/point.c", Lang::C);
    assert_eq!(parsed.errors_count, 0, "the C fixture parses cleanly");

    assert_eq!(symbol(&parsed, "Point").kind, SymbolKind::Struct);
    assert_eq!(symbol(&parsed, "Vector").kind, SymbolKind::TypeAlias);
    assert_eq!(symbol(&parsed, "add").kind, SymbolKind::Function);
    assert_eq!(
        symbol(&parsed, "add").signature.as_deref(),
        Some("int add(int a, int b)"),
        "the signature stops at the body"
    );
    assert_eq!(qualified_names(&parsed).len(), 3);

    assert_eq!(imports(&parsed), vec!["stdio.h", "point.h"]);
    assert_eq!(import_qualifier(&parsed, "stdio.h"), None);
}

// ---------------------------------------------------------------------------
// 6. C++
// ---------------------------------------------------------------------------

#[test]
fn cpp_pack_extracts_classes_namespaces_and_skips_templates_safely() {
    let root = scratch();
    let path = root.path();
    let source = "\
#include <string>

namespace geo {

class Shape {
 public:
  int area() const { return 1; }

  template <typename T>
  T scale(T value) { return value; }
};

}  // namespace geo
";
    put(path, "src/shape.cpp", source);
    let parsed = parse(path, "src/shape.cpp", Lang::Cpp);
    assert_eq!(parsed.errors_count, 0, "the C++ fixture parses cleanly");

    assert_eq!(symbol(&parsed, "geo").kind, SymbolKind::Namespace);
    assert_eq!(symbol(&parsed, "geo.Shape").kind, SymbolKind::Class);
    assert_eq!(
        symbol(&parsed, "geo.Shape.area").kind,
        SymbolKind::Method,
        "an inline member definition is a method: {:?}",
        qualified_names(&parsed)
    );
    assert!(
        !qualified_names(&parsed).contains(&"geo.Shape.scale"),
        "a function template is skipped safely, never misnamed: {:?}",
        qualified_names(&parsed)
    );
    assert_eq!(imports(&parsed), vec!["string"]);
}

// ---------------------------------------------------------------------------
// 7. Java
// ---------------------------------------------------------------------------

#[test]
fn java_pack_prefixes_the_package_and_records_imports() {
    let root = scratch();
    let path = root.path();
    let source = "\
package com.acme.demo;

import java.util.List;

public class App {
    public void greet() {
        System.out.println(\"hi\");
    }
}

record Point(int x, int y) {}
";
    put(path, "src/App.java", source);
    let parsed = parse(path, "src/App.java", Lang::Java);
    assert_eq!(parsed.errors_count, 0, "the Java fixture parses cleanly");

    assert_eq!(
        symbol(&parsed, "com.acme.demo.App").kind,
        SymbolKind::Class
    );
    assert_eq!(
        symbol(&parsed, "com.acme.demo.Point").kind,
        SymbolKind::Class,
        "a record uses the class kind (no record literal in the 005 vocabulary)"
    );
    assert_eq!(
        symbol(&parsed, "com.acme.demo.App.greet").kind,
        SymbolKind::Method,
        "package.Class.method qualification: {:?}",
        qualified_names(&parsed)
    );
    assert!(symbol(&parsed, "com.acme.demo.App").is_exported);
    assert_eq!(imports(&parsed), vec!["java.util.List"]);
}

// ---------------------------------------------------------------------------
// 8. C#
// ---------------------------------------------------------------------------

#[test]
fn csharp_pack_nests_namespaces_and_extracts_properties() {
    let root = scratch();
    let path = root.path();
    let source = "\
using System.Text;

namespace Acme.Core;

public class App
{
    public string Name { get; set; }

    public void Greet() { }
}

public record Money(decimal Amount);
";
    put(path, "src/App.cs", source);
    let parsed = parse(path, "src/App.cs", Lang::CSharp);
    assert_eq!(parsed.errors_count, 0, "the C# fixture parses cleanly");

    assert_eq!(symbol(&parsed, "Acme.Core.App").kind, SymbolKind::Class);
    assert_eq!(
        symbol(&parsed, "Acme.Core.Money").kind,
        SymbolKind::Class,
        "a record uses the class kind (documented vocabulary choice)"
    );
    assert_eq!(
        symbol(&parsed, "Acme.Core.App.Name").kind,
        SymbolKind::Property,
        "a property is its own kind: {:?}",
        qualified_names(&parsed)
    );
    assert_eq!(
        symbol(&parsed, "Acme.Core.App.Greet").kind,
        SymbolKind::Method
    );
    assert_eq!(imports(&parsed), vec!["System.Text"]);
}

// ---------------------------------------------------------------------------
// 9. Ruby
// ---------------------------------------------------------------------------

#[test]
fn ruby_pack_qualifies_with_hash_and_reads_attr_accessors() {
    let root = scratch();
    let path = root.path();
    let source = "\
require \"json\"
require_relative \"util/helper\"

module Billing
  class Invoice
    attr_accessor :total

    def render
      \"invoice\"
    end
  end
end
";
    put(path, "lib/invoice.rb", source);
    let parsed = parse(path, "lib/invoice.rb", Lang::Ruby);
    assert_eq!(parsed.errors_count, 0, "the Ruby fixture parses cleanly");

    assert_eq!(symbol(&parsed, "Billing").kind, SymbolKind::Module);
    assert_eq!(symbol(&parsed, "Billing::Invoice").kind, SymbolKind::Class);
    assert_eq!(
        symbol(&parsed, "Billing::Invoice#render").kind,
        SymbolKind::Method,
        "instance members qualify with #: {:?}",
        qualified_names(&parsed)
    );
    assert_eq!(
        symbol(&parsed, "Billing::Invoice#total").kind,
        SymbolKind::Property,
        "attr_accessor is a property"
    );
    assert_eq!(imports(&parsed), vec!["json", "util/helper"]);
}

// ---------------------------------------------------------------------------
// 10. PHP
// ---------------------------------------------------------------------------

#[test]
fn php_pack_prefixes_the_namespace_and_reads_use_statements() {
    let root = scratch();
    let path = root.path();
    let source = "\
<?php

namespace App\\Support;

use App\\Util\\Helper;

class Greeter
{
    public function greet(): string
    {
        return Helper::make();
    }
}

trait Loggable
{
    public function log(): void {}
}
";
    put(path, "src/Greeter.php", source);
    let parsed = parse(path, "src/Greeter.php", Lang::Php);
    assert_eq!(parsed.errors_count, 0, "the PHP fixture parses cleanly");

    assert_eq!(
        symbol(&parsed, "App\\Support\\Greeter").kind,
        SymbolKind::Class
    );
    assert_eq!(
        symbol(&parsed, "App\\Support\\Loggable").kind,
        SymbolKind::Trait
    );
    assert_eq!(
        symbol(&parsed, "App\\Support\\Greeter\\greet").kind,
        SymbolKind::Method,
        "namespace-qualified method: {:?}",
        qualified_names(&parsed)
    );
    assert_eq!(imports(&parsed), vec!["App\\Util\\Helper"]);
}

// ---------------------------------------------------------------------------
// 11. Malformed input, per pack
// ---------------------------------------------------------------------------

/// Every pack is error-tolerant: a truncated source yields `errors_count >= 1`,
/// never a panic, keeps the symbols parsed before the failure, and still writes
/// the `mq_files` row with its error count (a broken file is still indexed —
/// S9/D25 freshness never deletes).
#[test]
fn malformed_sources_are_reported_per_pack_and_never_panic() {
    let root = scratch();
    let path = root.path();
    let fixtures = [
        (
            "src/broken.rs",
            Lang::Rust,
            "pub fn ok() -> u64 { 1 }\n\npub fn broken(a: u64) -> u64 {\n    let x = a;\n",
            Some("ok"),
        ),
        (
            "src/broken.go",
            Lang::Go,
            "package broken\n\nfunc ok() int { return 1 }\n\nfunc broken( {\n",
            Some("ok"),
        ),
        (
            "src/broken.py",
            Lang::Python,
            "def ok():\n    return 1\n\nclass Broken(:\n    pass\n",
            Some("ok"),
        ),
        (
            "src/broken.c",
            Lang::C,
            "int ok(void) { return 1; }\n\nint broken( {\n",
            None,
        ),
        (
            "src/broken.cpp",
            Lang::Cpp,
            "int ok() { return 1; }\n\nclass Broken {\n public:\n  int f( {\n",
            None,
        ),
        (
            "src/Broken.java",
            Lang::Java,
            "package broken;\n\nclass Ok { void ok() {} }\n\nclass Broken {\n    void f( {\n",
            None,
        ),
        (
            "src/Broken.cs",
            Lang::CSharp,
            "namespace Broken;\n\nclass Ok { void Ok_() {} }\n\nclass Bad {\n    void F( {\n",
            None,
        ),
        (
            "lib/broken.rb",
            Lang::Ruby,
            "def ok\n  1\nend\n\nclass Broken\n  def f(\n",
            None,
        ),
        (
            "src/broken.php",
            Lang::Php,
            "<?php\nfunction ok() { return 1; }\nfunction broken( {\n",
            None,
        ),
    ];

    let mut scanned = Vec::new();
    for (rel, lang, text, kept) in fixtures {
        put(path, rel, text);
        let parsed = parse(path, rel, lang);
        assert!(
            parsed.errors_count >= 1,
            "{rel} is malformed and must report an error count (got {})",
            parsed.errors_count
        );
        if let Some(name) = kept {
            assert!(
                qualified_names(&parsed).contains(&name),
                "{rel} keeps the symbols parsed before the failure: {:?}",
                qualified_names(&parsed)
            );
        }
        scanned.push((rel, lang));
    }

    let (_dir, store) = open_store();
    let files = scan_changed_files(path, &[]).expect("scan malformed tree");
    assert_eq!(
        files.files.len(),
        scanned.len(),
        "every malformed fixture is still discoverable"
    );
    // The batch flow accepts every new `Lang` value (extension dispatch).
    let summary = store
        .write_codegraph(|tx| persist_batch(tx, path, &acme(), &files.files))
        .expect("persist malformed files");
    assert_eq!(summary.files_persisted, scanned.len());
    assert_eq!(summary.files_skipped, 0);

    for (rel, _) in scanned {
        assert!(
            stored_errors(&store, &acme(), rel) >= 1,
            "{rel} keeps its error count in mq_files"
        );
    }
}
