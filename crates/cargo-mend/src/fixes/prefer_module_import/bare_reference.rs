use std::collections::BTreeSet;

use anyhow::Result;
use proc_macro2::Spacing;
use proc_macro2::TokenStream;
use proc_macro2::TokenTree;

use super::support::SourceSpan;
use crate::fixes::imports::ImportSource;

pub(super) struct BareReference {
    pub(super) name:             String,
    pub(super) byte_start:       usize,
    pub(super) byte_end:         usize,
    /// Inline `mod` nesting at the reference site, counted from the file scope.
    /// `build_reference_fixes` subtracts the depth of the import to count the `super` segments
    /// of a parent-module rewrite.
    pub(super) inline_mod_depth: usize,
}

/// Whether the `PreviousToken` permits an unqualified imported name to be rewritten;
/// `PreviousToken::ColonColon` and `PreviousToken::Dot` block it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BareReferencePermission {
    Allowed,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreviousToken {
    Other,
    JointColon,
    ColonColon,
    JointDot,
    Dot,
}

impl PreviousToken {
    const fn bare_reference_permission(self) -> BareReferencePermission {
        match self {
            Self::ColonColon | Self::Dot => BareReferencePermission::Blocked,
            Self::Other | Self::JointColon | Self::JointDot => BareReferencePermission::Allowed,
        }
    }

    const fn after_colon(self, spacing: Spacing) -> Self {
        match self {
            Self::JointColon => Self::ColonColon,
            _ if matches!(spacing, Spacing::Joint) => Self::JointColon,
            _ => Self::Other,
        }
    }

    /// A single `.` introduces a field access or a method name — `progress.normalized()`
    /// names an inherent method, never a path root, so rewriting the ident to
    /// `ledger::normalized` produces `progress.ledger::normalized()`, which the
    /// macro matcher rejects with "no rules expected `::`". `..` and `..=` are
    /// range operators whose endpoint *is* a value path, so they must keep
    /// allowing the ident that follows.
    const fn after_dot(self, spacing: Spacing) -> Self {
        match self {
            Self::JointDot => Self::Other,
            _ if matches!(spacing, Spacing::Joint) => Self::JointDot,
            _ => Self::Dot,
        }
    }

    const fn after_group(self) -> Self {
        match self {
            Self::ColonColon | Self::Dot => Self::Other,
            other => other,
        }
    }
}

pub(super) fn collect_bare_refs_from_tokens(
    token_stream: &TokenStream,
    source: &ImportSource<'_>,
    imported_names: &BTreeSet<String>,
    inline_mod_depth: usize,
    references: &mut Vec<BareReference>,
) -> Result<()> {
    let mut previous_token = PreviousToken::Other;
    for token_tree in token_stream.clone() {
        match token_tree {
            TokenTree::Ident(ref ident) => {
                let name = ident.to_string();
                if matches!(
                    previous_token.bare_reference_permission(),
                    BareReferencePermission::Allowed
                ) && imported_names.contains(&name)
                {
                    let span = ident.span();
                    let location = SourceSpan::new(source, span.start(), span.end())?;
                    references.push(BareReference {
                        name,
                        byte_start: location.start().byte(),
                        byte_end: location.end(),
                        inline_mod_depth,
                    });
                }
                previous_token = PreviousToken::Other;
            },
            TokenTree::Punct(ref punct) => {
                previous_token = match punct.as_char() {
                    ':' => previous_token.after_colon(punct.spacing()),
                    '.' => previous_token.after_dot(punct.spacing()),
                    _ => PreviousToken::Other,
                };
            },
            TokenTree::Group(ref group) => {
                collect_bare_refs_from_tokens(
                    &group.stream(),
                    source,
                    imported_names,
                    inline_mod_depth,
                    references,
                )?;
                previous_token = previous_token.after_group();
            },
            TokenTree::Literal(_) => {
                previous_token = PreviousToken::Other;
            },
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    use std::collections::BTreeSet;

    use proc_macro2::TokenStream;

    use super::BareReference;
    use super::collect_bare_refs_from_tokens;
    use crate::fixes::imports::ImportSource;

    #[test]
    fn collect_bare_refs_finds_ident_in_macro_tokens() {
        let src = r"matches!(do_thing(x), MyEnum::Variant)";
        let source = ImportSource::new(src);
        let mut names = BTreeSet::new();
        names.insert("do_thing".to_string());
        let token_stream: TokenStream = src.parse().expect("parse tokens");
        let mut bare_references: Vec<BareReference> = Vec::new();
        collect_bare_refs_from_tokens(&token_stream, &source, &names, 0, &mut bare_references)
            .expect("valid source positions");
        assert_eq!(bare_references.len(), 1);
        assert_eq!(bare_references[0].name, "do_thing");
        assert_eq!(
            &src[bare_references[0].byte_start..bare_references[0].byte_end],
            "do_thing"
        );
    }

    #[test]
    fn collect_bare_refs_skips_qualified_ident_in_macro_tokens() {
        let src = r"matches!(module::do_thing(x), MyEnum::Variant)";
        let source = ImportSource::new(src);
        let mut names = BTreeSet::new();
        names.insert("do_thing".to_string());
        let token_stream: TokenStream = src.parse().expect("parse tokens");
        let mut bare_references: Vec<BareReference> = Vec::new();
        collect_bare_refs_from_tokens(&token_stream, &source, &names, 0, &mut bare_references)
            .expect("valid source positions");
        assert!(
            bare_references.is_empty(),
            "qualified path should not match"
        );
    }

    #[test]
    fn collect_bare_refs_finds_nested_in_group() {
        let src = r"assert!(do_thing(foo(bar())))";
        let source = ImportSource::new(src);
        let mut names = BTreeSet::new();
        names.insert("do_thing".to_string());
        let token_stream: TokenStream = src.parse().expect("parse tokens");
        let mut bare_references: Vec<BareReference> = Vec::new();
        collect_bare_refs_from_tokens(&token_stream, &source, &names, 0, &mut bare_references)
            .expect("valid source positions");
        assert_eq!(bare_references.len(), 1);
        assert_eq!(bare_references[0].name, "do_thing");
    }
}
