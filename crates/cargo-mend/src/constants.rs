// `BUILD_INFO_UNKNOWN` is the fallback for unavailable build metadata.
pub(crate) const BUILD_INFO_UNKNOWN: &str = "unknown";
pub(crate) const BUILD_RUSTC_COMMIT_HASH: &str = env!("MEND_BUILD_RUSTC_COMMIT_HASH");
pub(crate) const BUILD_RUSTC_HOST: &str = env!("MEND_BUILD_RUSTC_HOST");
pub(crate) const BUILD_RUSTC_RELEASE: &str = env!("MEND_BUILD_RUSTC_RELEASE");

pub(crate) const TOOLCHAIN_DISPATCH_ENV: &str = "MEND_TOOLCHAIN_DISPATCHED";
pub(crate) const VERSIONED_MEND_PREFIX: &str = "cargo-mend-";

// `FINGERPRINT_HEX_WIDTH` sets the width of hexadecimal fingerprints.
pub(crate) const FINGERPRINT_HEX_WIDTH: usize = 16;

// `HELP_URL_BASE` is the base URL for cargo-mend help links.
pub(crate) const HELP_URL_BASE: &str = "https://github.com/natepiano/cargo-mend";

// `PACKAGE_ROOT_ENV` names the variable that Cargo sets to the manifest directory of a package.
pub(crate) const PACKAGE_ROOT_ENV: &str = "CARGO_MANIFEST_DIR";
