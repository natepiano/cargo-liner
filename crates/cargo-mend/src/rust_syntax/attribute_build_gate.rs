use syn::Attribute;

use super::CfgPredicate;
use super::cfg_predicate::PredicateValue;

/// Whether the `cfg` gates on an item let any build compile it.
/// `MayBuild` includes platform, feature, and test gates: another build can satisfy them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttributeBuildGate {
    NeverBuilt,
    MayBuild,
}

pub(crate) fn attribute_build_gate(attributes: &[Attribute]) -> AttributeBuildGate {
    if attributes.iter().any(|attribute| {
        CfgPredicate::from_attribute(&attribute.meta).value() == PredicateValue::Never
    }) {
        AttributeBuildGate::NeverBuilt
    } else {
        AttributeBuildGate::MayBuild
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
            "#[cfg(all(version(\"1.90\"), false))]",
            "#[cfg_attr(true, cfg(false))]",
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
            "#[cfg(version(\"1.90\"))]",
            "#[cfg_attr(unix, cfg(false))]",
            "#[cfg_attr(false, cfg(false))]",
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
