//! Select the Python checkout for parity tests.

use std::path::PathBuf;

/// The explicit permission to read the Python checkout.
pub(crate) enum ParityCheckout {
    Enabled(PathBuf),
    Disabled,
}

/// Read the checkout setting before a parity test creates its fixtures.
pub(crate) fn parity_checkout() -> ParityCheckout {
    std::env::var_os("STYLE_PARITY_CHECKOUT").map_or_else(
        || {
            eprintln!("Parity test skipped: set STYLE_PARITY_CHECKOUT to the Python checkout.");
            ParityCheckout::Disabled
        },
        |path| ParityCheckout::Enabled(path.into()),
    )
}
