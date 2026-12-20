use std::env;
use std::path::PathBuf;

#[must_use]
pub fn program(name: &str) -> String {
    let named = format!("CARGO_BIN_EXE_{name}");
    env::var(&named).unwrap_or_else(|error| {
        panic!(
            "{named}: {error}: run the tests with cargo test or nextest, which say where {name} is"
        )
    })
}

#[must_use]
pub fn crate_dir() -> PathBuf {
    let dir = env::var_os("CARGO_MANIFEST_DIR");
    dir.map(PathBuf::from).expect(
        "CARGO_MANIFEST_DIR: run the tests with cargo test or nextest, which say where the crate is",
    )
}
