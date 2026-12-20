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
