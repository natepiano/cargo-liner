//! The grammar for file rename instructions.

/// Python folds these letters into ASCII ranges with `re.IGNORECASE`.
pub(super) const CASE_INSENSITIVE_RUST_FILE: &str =
    r"(?:[A-Za-zİıſK0-9_-]+/)*[A-Za-zİıſK_][A-Za-zİıſK0-9_]*\.rs";

pub(super) const RUST_FILE: &str = r"(?:[A-Za-z0-9_-]+/)*[A-Za-z_][A-Za-z0-9_]*\.rs";
pub(super) const RENAME_FILE_PAIR: &str = r"(?P<old_quote>`?)(?P<old>{file})\k<old_quote>\s+to\s+(?P<new_quote>`?)(?P<new>{file})\k<new_quote>(?=\z|\s|[;,:)]|\.(?:\s|\z))";
pub(super) const RENAME_VERB: &str = r"rename\s+(?:(?:the\s+)?(?:compan[iİı]on\s+)?f[iİı]le\s+)?";
pub(super) const FILE_INSTRUCTION_VERB: &str = r"\A(?:rename|move|relocate)\s+";
pub(super) const MOVE_DESTINATION: &str = concat!(
    r"(?:\A|[.;]{space}+)(?:(?:Create|Add) (?:a new f[iİı]le |the f[iİı]le |f[iİı]le )?",
    r"|(?:Move|Spl[iİı]t|Extract|Place) (?:[^\n.;]|\.(?!{space}|\z))+? ",
    r"(?:[iİı]nto|to|[iİı]n) (?:a new f[iİı]le |the f[iİı]le |f[iİı]le )?)",
    r"`?({file})`?(?=\z|{space}|[;,:)]|\.(?:{space}|\z))",
);
pub(super) const SENTENCE_SEPARATOR: &str = r"\s*[.;]\s+";
pub(super) const PAIR_SEPARATOR: &str = r"(?:\s*,\s*(?:(?:and|plus)\s+)?|\s+(?:and|plus)\s+)";
pub(super) const RENAME_DESCRIPTION: &str = concat!(
    r"\A\s+(?:\(the type [iİı]t holds\)|[iİı]n the same d[iİı]rectory",
    r"(?: \(the parent already carr[iİı]es any dropped doma[iİı]n pref[iİı]x\))?)",
);
pub(super) const END_OF_RENAME: &str = concat!(
    r"\A(?:\.\s+Preserve any separately proposed extract[iİı]on",
    r" before select[iİı]ng f[iİı]nal [iİı]mports)?\s*\.?\z",
);
pub(super) const REFERENCE_NAME: &str = r"[A-Za-zİıſK_][A-Za-zİıſK0-9_]*";
pub(super) const REFERENCE_TARGET: &str = concat!(
    r"(?:the\s+|all\s+|any\s+|[iİı]ts\s+|both\s+)?(?:(?:parent\s+)?(?:module declarat[iİı]ons?|",
    r"mod(?: declarat[iİı]ons?| l[iİı]nes?)?|declarat[iİı]ons?)|use/pub use paths?|pub use(?: l[iİı]nes?| paths?)?|",
    r"(?:caller\s+)?[iİı]mports?|(?:(?:two|three|four|f[iİı]ve)\s+)?(?:{name}\s+)?re-?export paths?|re-?exports?|",
    r"path attr[iİı]butes?|tests?|match[iİı]ng test paths?|documentat[iİı]on references?|(?:module\s+)?path references?|",
    r"`{file}`|{file}|(?:{name}::)+{name}\s+paths?)(?=\z|\s|[;,]|\.(?:\s|\z))",
);
pub(super) const REFERENCE_SEPARATOR: &str = r"(?:\s*,\s*(?:and\s+)?|\s+and\s+)";

/// Python's space class includes these four separators in addition to Unicode whitespace.
pub(super) const PYTHON_SPACE: &str = r"[\s\x1c-\x1f]";
