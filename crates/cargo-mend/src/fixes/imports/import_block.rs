use anyhow::Context;
use anyhow::Result;
use syn::Item;
use syn::spanned::Spanned;

use super::ImportSource;

pub(in crate::fixes) enum ImportBlock {
    Present {
        last_import_start: usize,
        end:               usize,
    },
    Absent,
}

impl ImportBlock {
    /// Use the last import of the first block for indentation and insertion.
    /// Only another kind of item ends the block.
    pub(in crate::fixes) fn first(
        items: &[Item],
        text: &str,
        source: &ImportSource<'_>,
    ) -> Result<Self> {
        let mut last_use = None;
        for item in items {
            if let Item::Use(import) = item {
                last_use = Some(import);
            } else if last_use.is_some() {
                break;
            }
        }
        let Some(import) = last_use else {
            return Ok(Self::Absent);
        };
        let span = import.span();
        let location = source
            .locate(span.start(), span.end())
            .context("invalid import position")?;
        let mut end = location.end();
        if text.as_bytes().get(end) == Some(&b'\n') {
            end += 1;
        }
        Ok(Self::Present {
            last_import_start: location.start(),
            end,
        })
    }
}
