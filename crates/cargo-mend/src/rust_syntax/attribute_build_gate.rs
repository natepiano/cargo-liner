use syn::Attribute;
use syn::Ident;
use syn::Lit;
use syn::LitBool;
use syn::Result;
use syn::Token;
use syn::ext::IdentExt;
use syn::parenthesized;
use syn::parse::Parse;
use syn::parse::ParseStream;
use syn::punctuated::Punctuated;
use syn::token::Paren;

/// Whether the `#[cfg]` attributes on an item let any build compile it.
/// `MayBuild` includes platform, feature, and test gates: another build can satisfy them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttributeBuildGate {
    NeverBuilt,
    MayBuild,
}

pub(crate) fn attribute_build_gate(attributes: &[Attribute]) -> AttributeBuildGate {
    if attributes.iter().any(|attribute| {
        attribute.path().is_ident("cfg")
            && attribute
                .parse_args_with(Punctuated::<CfgPredicate, Token![,]>::parse_terminated)
                .is_ok_and(|predicates| {
                    predicates
                        .iter()
                        .any(|predicate| *predicate == CfgPredicate::Never)
                })
    }) {
        AttributeBuildGate::NeverBuilt
    } else {
        AttributeBuildGate::MayBuild
    }
}

/// The value of a `cfg` predicate across all builds.
/// `syn::Meta` cannot hold the `true` and `false` literals, so this type parses them itself.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CfgPredicate {
    Always,
    Never,
    Varies,
}

impl CfgPredicate {
    const fn negated(self) -> Self {
        match self {
            Self::Always => Self::Never,
            Self::Never => Self::Always,
            Self::Varies => Self::Varies,
        }
    }

    fn all(predicates: &[Self]) -> Self {
        if predicates.contains(&Self::Never) {
            Self::Never
        } else if predicates
            .iter()
            .all(|predicate| *predicate == Self::Always)
        {
            Self::Always
        } else {
            Self::Varies
        }
    }

    fn any(predicates: &[Self]) -> Self {
        if predicates.contains(&Self::Always) {
            Self::Always
        } else if predicates.iter().all(|predicate| *predicate == Self::Never) {
            Self::Never
        } else {
            Self::Varies
        }
    }
}

impl Parse for CfgPredicate {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        if input.peek(LitBool) {
            let literal: LitBool = input.parse()?;
            return Ok(if literal.value {
                Self::Always
            } else {
                Self::Never
            });
        }
        let name = input.call(Ident::parse_any)?;
        if input.peek(Token![=]) {
            input.parse::<Token![=]>()?;
            input.parse::<Lit>()?;
            return Ok(Self::Varies);
        }
        if !input.peek(Paren) {
            return Ok(Self::Varies);
        }
        let operands;
        parenthesized!(operands in input);
        let operands = Punctuated::<Self, Token![,]>::parse_terminated(&operands)?
            .into_iter()
            .collect::<Vec<_>>();
        Ok(match (name.to_string().as_str(), operands.as_slice()) {
            ("all", predicates) => Self::all(predicates),
            ("any", predicates) => Self::any(predicates),
            ("not", [predicate]) => predicate.negated(),
            _ => Self::Varies,
        })
    }
}

#[cfg(test)]
mod tests {
    use syn::ItemMod;
    use syn::parse_str;

    use super::AttributeBuildGate;
    use super::attribute_build_gate;

    fn gate(attributes: &str) -> syn::Result<AttributeBuildGate> {
        parse_str::<ItemMod>(&format!("{attributes} mod child;"))
            .map(|declaration| attribute_build_gate(&declaration.attrs))
    }

    #[test]
    fn a_constant_false_predicate_is_never_built() -> syn::Result<()> {
        for attributes in [
            "#[cfg(false)]",
            "#[cfg(false,)]",
            "#[cfg(any())]",
            "#[cfg(not(true))]",
            "#[cfg(not(all()))]",
            "#[cfg(all(unix, false))]",
            "#[cfg(any(false, all(false, feature = \"extra\")))]",
            "#[cfg(unix)] #[cfg(false)]",
        ] {
            assert_eq!(
                gate(attributes)?,
                AttributeBuildGate::NeverBuilt,
                "{attributes}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_predicate_that_a_build_can_satisfy_may_build() -> syn::Result<()> {
        for attributes in [
            "",
            "#[cfg(true)]",
            "#[cfg(test)]",
            "#[cfg(windows)]",
            "#[cfg(not(false))]",
            "#[cfg(not(unix))]",
            "#[cfg(any(false, windows))]",
            "#[cfg(all(true, feature = \"extra\"))]",
            "#[cfg(target(os = \"linux\"))]",
            "#[cfg_attr(false, path = \"other.rs\")]",
        ] {
            assert_eq!(
                gate(attributes)?,
                AttributeBuildGate::MayBuild,
                "{attributes}"
            );
        }
        Ok(())
    }
}
