use syn::Attribute;

use super::CfgPredicate;

/// Recognition of a `cfg` gate that means `test` alone, such as `#[cfg(test)]`.
/// Constant operands do not change that meaning, so `#[cfg(all(true, test))]` is direct too.
/// `NotDirectCfgTest` makes no claim about whether other attributes permit every build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AttributeTestGate {
    DirectCfgTest,
    NotDirectCfgTest,
}

pub(crate) fn attribute_test_gate(attributes: &[Attribute]) -> AttributeTestGate {
    if attributes
        .iter()
        .any(|attribute| CfgPredicate::from_attribute(&attribute.meta).is_test())
    {
        AttributeTestGate::DirectCfgTest
    } else {
        AttributeTestGate::NotDirectCfgTest
    }
}

#[cfg(test)]
mod tests {
    use syn::ItemMod;
    use syn::parse_str;

    use super::AttributeTestGate;
    use super::attribute_test_gate;

    #[test]
    fn a_gate_that_means_test_alone_is_direct() -> syn::Result<()> {
        for (attribute, expected) in [
            ("#[cfg(test)]", AttributeTestGate::DirectCfgTest),
            ("#[cfg(test,)]", AttributeTestGate::DirectCfgTest),
            ("#[cfg(all(true, test))]", AttributeTestGate::DirectCfgTest),
            ("#[cfg(any(false, test))]", AttributeTestGate::DirectCfgTest),
            (
                "#[cfg_attr(true, cfg(test))]",
                AttributeTestGate::DirectCfgTest,
            ),
            ("#[cfg(true)]", AttributeTestGate::NotDirectCfgTest),
            ("#[cfg(not(test))]", AttributeTestGate::NotDirectCfgTest),
            (
                "#[cfg(all(test, unix))]",
                AttributeTestGate::NotDirectCfgTest,
            ),
            (
                "#[cfg(any(true, test))]",
                AttributeTestGate::NotDirectCfgTest,
            ),
            (
                "#[cfg_attr(unix, cfg(test))]",
                AttributeTestGate::NotDirectCfgTest,
            ),
            (
                "#[cfg_attr(test, inline)]",
                AttributeTestGate::NotDirectCfgTest,
            ),
        ] {
            let declaration: ItemMod = parse_str(&format!("{attribute} mod child;"))?;
            assert_eq!(
                attribute_test_gate(&declaration.attrs),
                expected,
                "{attribute}"
            );
        }
        Ok(())
    }
}
