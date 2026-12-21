//! Check the names that each parent declares at the target path.

use super::RenameApplied;
use super::qualified;
use crate::finding_source::TreeFile;
use crate::rename_classifiers::QualifiedRename;

#[derive(Clone, Copy, Debug)]
enum Status {
    Applied,
    Unchanged,
    Uncertain,
}

fn check(owner: &str, old: &str, new: &str, path: &str, source: &str, expected: Status) {
    let rename = QualifiedRename { owner, old, new };
    let file = TreeFile::Bytes(source.as_bytes());
    let result = qualified::check(&rename, path, &file);
    let matches = match expected {
        Status::Applied => matches!(result, RenameApplied::AppliedInCode),
        Status::Unchanged => {
            matches!(result, RenameApplied::NotApplied { path: actual } if actual == path)
        },
        Status::Uncertain => {
            matches!(result, RenameApplied::NoAppliedCheck { kind } if kind == "rename")
        },
    };
    assert!(matches, "expected {expected:?} in {path}: {source}");
}

#[test]
fn members_belong_to_their_declaring_type() {
    let config = "pub struct Config {\n    #[serde(default)]\n    pub(crate) new_field: u8,\n    map: HashMap<u8, std::string::String>,\n}\n";
    for (source, status) in [
        (config, Status::Applied),
        (&config.replace("new_field", "old_field"), Status::Unchanged),
    ] {
        check(
            "Config",
            "old_field",
            "new_field",
            "src/config.rs",
            source,
            status,
        );
    }
    for (source, status) in [
        ("pub enum Kind { New, Other }\n", Status::Applied),
        ("pub enum Kind { Old, Other }\n", Status::Unchanged),
    ] {
        check("Kind", "Old", "New", "src/kind.rs", source, status);
    }
    check(
        "Wrap",
        "old",
        "new",
        "src/lib.rs",
        "struct Wrap { new: u8 }\nstruct Other { old: u8 }\n",
        Status::Applied,
    );
    check(
        "Config",
        "enabled",
        "is_enabled",
        "src/config.rs",
        "pub struct Config { is_enabled: bool }\nimpl Config { pub fn enabled(&self) -> bool { self.is_enabled } }\n",
        Status::Unchanged,
    );
}

#[test]
fn file_modules_and_crate_roots_own_top_level_items() {
    let module = "pub fn new_fn() {}\nmod tests { fn reads() { super::new_fn(); } }\n";
    for path in ["src/paths.rs", "src/paths/mod.rs"] {
        check("paths", "old_fn", "new_fn", path, module, Status::Applied);
    }
    check(
        "paths",
        "old_fn",
        "new_fn",
        "src/paths.rs",
        "pub fn old_fn() {}\n",
        Status::Unchanged,
    );
    for (path, source, expected) in [
        (
            "src/lib.rs",
            "pub struct NewType;\nmod inner;\n",
            Status::Applied,
        ),
        ("src/main.rs", "pub struct OldType;\n", Status::Unchanged),
        ("src/types.rs", "pub struct NewType;\n", Status::Uncertain),
    ] {
        check("crate", "OldType", "NewType", path, source, expected);
    }
}

#[test]
fn references_and_separate_scopes_do_not_prove_a_rename() {
    for (owner, old, new, path, source) in [
        (
            "Kind",
            "Old",
            "New",
            "src/read.rs",
            "use crate::kind::Kind;\nfn read() -> Kind { Kind::New }\n",
        ),
        (
            "paths",
            "old_fn",
            "new_fn",
            "src/paths.rs",
            "pub fn new_fn() {}\nmod tests { fn old_fn() {} }\n",
        ),
        (
            "Parser",
            "next",
            "advance",
            "src/parser.rs",
            "pub struct Parser;\nimpl Parser { fn advance() {} }\nimpl Iterator for Parser { fn next() {} }\n",
        ),
        (
            "ffi",
            "old",
            "new",
            "src/ffi.rs",
            "pub fn new() {}\nextern \"C\" { fn old(); }\n",
        ),
        (
            "ffi",
            "old",
            "new",
            "src/lib.rs",
            "mod ffi { pub fn new() {} items! { fn old() {} } }\n",
        ),
        (
            "Kind",
            "Old",
            "New",
            "src/kind.rs",
            "struct Kind;\nimpl Kind { fn New() {} }\nmod other { struct Kind; impl Kind { fn Old() {} } }\n",
        ),
    ] {
        check(owner, old, new, path, source, Status::Uncertain);
    }
}

#[test]
fn trait_methods_belong_to_the_trait() {
    let parser = "pub struct Parser;\nimpl Iterator for Parser { fn next() {} }\n";
    for (source, expected) in [
        (parser, Status::Uncertain),
        (&parser.replace("Iterator for ", ""), Status::Unchanged),
    ] {
        check(
            "Parser",
            "next",
            "advance",
            "src/parser.rs",
            source,
            expected,
        );
    }
    let shape = "pub trait Shape { fn sides(); }\nimpl<T> Shape for Square<T> { fn area() {} }\n";
    for (source, expected) in [
        (shape, Status::Applied),
        (&shape.replace("area", "size"), Status::Unchanged),
    ] {
        check("Shape", "size", "area", "src/shape.rs", source, expected);
    }
}

#[test]
fn impl_paths_must_agree_with_the_parent() {
    let paths = "impl a::Kind { fn new_fn() {} }\nimpl b::Kind { fn other() {} }\n";
    for (source, expected) in [
        (paths, Status::Uncertain),
        (&paths.replace("b::Kind", "a::Kind"), Status::Applied),
    ] {
        check(
            "a::Kind",
            "old_fn",
            "new_fn",
            "src/lib.rs",
            source,
            expected,
        );
    }
    for (source, expected) in [
        (
            "mod a { pub enum Kind { Gone } }\nimpl crate::b::Kind { pub const New: u8 = 0; }\n",
            Status::Uncertain,
        ),
        (
            "mod a { pub enum Kind { Gone } impl Kind { pub const Old: u8 = 0; } }\n",
            Status::Unchanged,
        ),
    ] {
        check("a::Kind", "Old", "New", "src/lib.rs", source, expected);
    }
    let modules = "mod a;\nmod b { pub enum Kind { New } }\n";
    for (owner, expected) in [("a::Kind", Status::Uncertain), ("b::Kind", Status::Applied)] {
        check(owner, "Old", "New", "src/lib.rs", modules, expected);
    }
}

#[test]
fn accessors_and_higher_ranked_bounds_keep_the_old_name() {
    check(
        "Config",
        "name",
        "label",
        "src/config.rs",
        "struct Config { name: String }\nimpl Config { fn name(&self) -> &str { &self.name } }\n",
        Status::Unchanged,
    );
    for source in [
        "impl<F> Parser<F> where F: for<'a> Fn(&'a u8) { fn old(&self) {} }\n",
        "impl Parser<Box<dyn for<'a> Fn(&'a u8)>> { fn old() {} }\n",
    ] {
        check(
            "Parser",
            "old",
            "new",
            "src/parser.rs",
            source,
            Status::Unchanged,
        );
    }
}

#[test]
fn generated_names_require_known_derives() {
    for (source, expected) in [
        (
            "pub struct Config { width: u32 }\nimpl Config { paste::paste! { pub fn [<get_ width>](&self) -> u32 { self.width } } }\n",
            Status::Uncertain,
        ),
        (
            "#[derive(Getters)]\n#[getset(get = \"pub with_prefix\")]\npub struct Config { width: u32 }\n",
            Status::Uncertain,
        ),
        (
            "pub struct Config { width: u32 }\nimpl Config { include!(\"legacy.rs\"); }\n",
            Status::Uncertain,
        ),
        (
            "#[derive(Clone, Debug)]\npub struct Config { width: u32 }\n",
            Status::Applied,
        ),
    ] {
        check(
            "Config",
            "get_width",
            "width",
            "src/config.rs",
            source,
            expected,
        );
    }
}

#[test]
fn old_names_outside_known_declarations_prevent_proof() {
    for form in [
        "pub use self::new_fn as old_fn;",
        "pub use crate::legacy::old_fn;",
        "extern crate old_fn;",
        "macro_rules! old_fn { () => {} }",
    ] {
        let source = format!("pub fn new_fn() {{}}\n{form}\n");
        check(
            "paths",
            "old_fn",
            "new_fn",
            "src/paths.rs",
            &source,
            Status::Uncertain,
        );
    }
    for (owner, source) in [
        ("Config", "pub struct Config { new: u8, r#old: u8 }\n"),
        (
            "Parser",
            "pub struct Parser;\ntype P = Parser;\nimpl Parser { fn new() {} }\nimpl P { fn old() {} }\n",
        ),
        (
            "Shape",
            "pub trait Shape { fn new(&self); }\nimpl dyn Shape { pub fn old(&self) {} }\n",
        ),
        (
            "Config",
            "macro_rules! cfg { ($f:ident) => { pub struct Config { new: u8, $f: u8 } } }\ncfg!(old);\n",
        ),
    ] {
        check(owner, "old", "new", "src/lib.rs", source, Status::Uncertain);
    }
}
