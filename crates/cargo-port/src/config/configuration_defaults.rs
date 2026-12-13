/// Load Rust defaults from the same declarations used by config files and templates.
#[expect(
    clippy::expect_used,
    reason = "all fields have valid confique defaults; a missing default is a programming error"
)]
pub(super) fn load<T: confique::Config>() -> T {
    T::builder()
        .load()
        .expect("complete built-in configuration defaults")
}
