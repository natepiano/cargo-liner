use proc_macro2::TokenStream;
use proc_macro2::TokenTree;
use syn::Ident;
use syn::LitBool;
use syn::LitStr;
use syn::Meta;
use syn::MetaList;
use syn::Result;
use syn::Token;
use syn::ext::IdentExt;
use syn::parenthesized;
use syn::parse::Parse;
use syn::parse::ParseStream;
use syn::parse::discouraged::Speculative;
use syn::punctuated::Punctuated;
use syn::token::Paren;

/// A `cfg` predicate.
/// `syn::Meta` cannot hold the `true` and `false` literals, so this type parses them itself.
pub(crate) enum CfgPredicate {
    Always,
    Never,
    /// A name alone, such as `unix`.
    Name(String),
    /// A name with a value, such as `feature = "extra"`.
    NameValue {
        name:  String,
        value: String,
    },
    /// The text of a function whose operands are predicates, such as `target(os = "linux")`.
    Function(String),
    /// The text of a predicate that this type does not model, such as `version("1.90")`.
    Opaque(String),
    All(Vec<Self>),
    Any(Vec<Self>),
    Not(Box<Self>),
}

impl CfgPredicate {
    /// The condition that an attribute puts on its item.
    /// A `cfg_attr` applies the conditions that it holds when its own predicate is true.
    /// An attribute that is not a `cfg` or a `cfg_attr` puts no condition on its item.
    pub(crate) fn from_attribute(meta: &Meta) -> Self {
        let Meta::List(list) = meta else {
            return Self::Always;
        };
        if list.path.is_ident("cfg") {
            return parse_cfg_predicates(list).map_or_else(
                |_| Self::Opaque(list.tokens.to_string()),
                |predicates| Self::All(predicates.into_iter().collect()),
            );
        }
        if list.path.is_ident("cfg_attr") {
            return parse_cfg_attr(list).map_or(Self::Always, |(predicate, attributes)| {
                Self::Any(vec![
                    Self::Not(Box::new(predicate)),
                    Self::All(attributes.iter().map(Self::from_attribute).collect()),
                ])
            });
        }
        Self::Always
    }

    pub(super) fn value(&self) -> PredicateValue {
        match self {
            Self::Always => PredicateValue::Always,
            Self::Never => PredicateValue::Never,
            Self::Name(_) | Self::NameValue { .. } | Self::Function(_) | Self::Opaque(_) => {
                PredicateValue::Varies
            },
            Self::All(operands) => PredicateValue::all(operands),
            Self::Any(operands) => PredicateValue::any(operands),
            Self::Not(operand) => operand.value().negated(),
        }
    }

    /// Whether the predicate means `test` alone. Constant operands do not change that meaning.
    pub(super) fn is_test(&self) -> bool {
        let is_test_beside = |operands: &[Self], neutral| {
            operands.iter().any(Self::is_test)
                && operands
                    .iter()
                    .all(|operand| operand.is_test() || operand.value() == neutral)
        };
        match self {
            Self::Name(name) => name == "test",
            Self::All(operands) => is_test_beside(operands, PredicateValue::Always),
            Self::Any(operands) => is_test_beside(operands, PredicateValue::Never),
            Self::Always
            | Self::Never
            | Self::NameValue { .. }
            | Self::Function(_)
            | Self::Opaque(_)
            | Self::Not(_) => false,
        }
    }

    fn parse_modelled(input: ParseStream<'_>) -> Result<Self> {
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
            let value: LitStr = input.parse()?;
            return Ok(Self::NameValue {
                name:  name.to_string(),
                value: value.value(),
            });
        }
        if !input.peek(Paren) {
            return Ok(Self::Name(name.to_string()));
        }
        let content;
        parenthesized!(content in input);
        let tokens: TokenStream = content.fork().parse()?;
        let mut operands = Punctuated::<Self, Token![,]>::parse_terminated(&content)?
            .into_iter()
            .collect::<Vec<_>>();
        Ok(match name.to_string().as_str() {
            "all" => Self::All(operands),
            "any" => Self::Any(operands),
            "not" => {
                let (Some(operand), true) = (operands.pop(), operands.is_empty()) else {
                    return Err(content.error("`not` takes one predicate"));
                };
                Self::Not(Box::new(operand))
            },
            _ => {
                let text = format!("{name} ({tokens})");
                if operands
                    .iter()
                    .any(|operand| matches!(operand, Self::Opaque(_)))
                {
                    Self::Opaque(text)
                } else {
                    Self::Function(text)
                }
            },
        })
    }
}

impl Parse for CfgPredicate {
    fn parse(input: ParseStream<'_>) -> Result<Self> {
        let modelled = input.fork();
        if let Ok(predicate) = Self::parse_modelled(&modelled)
            && (modelled.is_empty() || modelled.peek(Token![,]))
        {
            input.advance_to(&modelled);
            return Ok(predicate);
        }
        let mut tokens = TokenStream::new();
        while !input.is_empty() && !input.peek(Token![,]) {
            tokens.extend([input.parse::<TokenTree>()?]);
        }
        if tokens.is_empty() {
            return Err(input.error("expected a `cfg` predicate"));
        }
        Ok(Self::Opaque(tokens.to_string()))
    }
}

/// The predicates inside a `cfg(...)` list.
pub(crate) fn parse_cfg_predicates(list: &MetaList) -> Result<Punctuated<CfgPredicate, Token![,]>> {
    list.parse_args_with(Punctuated::parse_terminated)
}

/// The predicate of a `cfg_attr(...)` list and the attributes that it applies.
pub(crate) fn parse_cfg_attr(
    list: &MetaList,
) -> Result<(CfgPredicate, Punctuated<Meta, Token![,]>)> {
    list.parse_args_with(|input: ParseStream<'_>| {
        let predicate = input.parse()?;
        input.parse::<Option<Token![,]>>()?;
        Ok((predicate, Punctuated::parse_terminated(input)?))
    })
}

/// The value of a `cfg` predicate across all builds.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PredicateValue {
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
