use syn::Attribute;
use syn::Ident;
use syn::Lit;
use syn::LitBool;
use syn::MetaList;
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
                .meta
                .require_list()
                .and_then(parse_cfg_predicates)
                .is_ok_and(|predicates| {
                    predicates
                        .iter()
                        .any(|predicate| predicate.value() == PredicateValue::Never)
                })
    }) {
        AttributeBuildGate::NeverBuilt
    } else {
        AttributeBuildGate::MayBuild
    }
}

/// The predicates inside a `cfg(...)` list.
pub(crate) fn parse_cfg_predicates(list: &MetaList) -> Result<Punctuated<CfgPredicate, Token![,]>> {
    list.parse_args_with(Punctuated::parse_terminated)
}

/// A `cfg` predicate.
/// `syn::Meta` cannot hold the `true` and `false` literals, so this type parses them itself.
pub(crate) enum CfgPredicate {
    Always,
    Never,
    Feature,
    /// A condition that is not a Cargo feature, such as `unix` or `target_os = "linux"`.
    Condition,
    All(Vec<Self>),
    Any(Vec<Self>),
    Not(Box<Self>),
}

impl CfgPredicate {
    fn value(&self) -> PredicateValue {
        match self {
            Self::Always => PredicateValue::Always,
            Self::Never => PredicateValue::Never,
            Self::Feature | Self::Condition => PredicateValue::Varies,
            Self::All(operands) => PredicateValue::all(operands),
            Self::Any(operands) => PredicateValue::any(operands),
            Self::Not(operand) => operand.value().negated(),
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
            return Ok(if name == "feature" {
                Self::Feature
            } else {
                Self::Condition
            });
        }
        if !input.peek(Paren) {
            return Ok(Self::Condition);
        }
        let operands;
        parenthesized!(operands in input);
        if name == "not" {
            let operand = operands.parse()?;
            operands.parse::<Option<Token![,]>>()?;
            return Ok(Self::Not(Box::new(operand)));
        }
        let operands = Punctuated::<Self, Token![,]>::parse_terminated(&operands)?
            .into_iter()
            .collect();
        Ok(match name.to_string().as_str() {
            "all" => Self::All(operands),
            "any" => Self::Any(operands),
            _ => Self::Condition,
        })
    }
}

/// The value of a `cfg` predicate across all builds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PredicateValue {
    Always,
    Never,
    Varies,
}

impl PredicateValue {
    const fn negated(self) -> Self {
        match self {
            Self::Always => Self::Never,
            Self::Never => Self::Always,
            Self::Varies => Self::Varies,
        }
    }

    fn all(operands: &[CfgPredicate]) -> Self {
        operands
            .iter()
            .map(CfgPredicate::value)
            .fold(Self::Always, |value, operand| match (value, operand) {
                (Self::Never, _) | (_, Self::Never) => Self::Never,
                (Self::Always, Self::Always) => Self::Always,
                (Self::Varies, _) | (_, Self::Varies) => Self::Varies,
            })
    }

    fn any(operands: &[CfgPredicate]) -> Self {
        operands
            .iter()
            .map(CfgPredicate::value)
            .fold(Self::Never, |value, operand| match (value, operand) {
                (Self::Always, _) | (_, Self::Always) => Self::Always,
                (Self::Never, Self::Never) => Self::Never,
                (Self::Varies, _) | (_, Self::Varies) => Self::Varies,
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
