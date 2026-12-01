//! The crate's integration tests, one module per file, linked into one test binary
//! (`autotests = false` in Cargo.toml): one link and one binary on disk instead of
//! one per file (edom decision 0153).
mod core_grants;
mod facade;
mod lsp;

/// The packages these tests run with: this one and those it needs (decision 0182).
pub(crate) fn packages() -> Vec<edom_api::package::NativePackage> {
    vec![edom_lsp::package()]
}
