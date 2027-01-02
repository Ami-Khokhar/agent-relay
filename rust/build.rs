//! Capture the revision of artifactd's sources.
mod build_revision;
fn main() {
    build_revision::capture(
        "..",
        "rust",
        &[
            "rust/build_revision.rs",
            "rust/development_build.rs",
            "rust/Cargo.toml",
            "rust/Cargo.lock",
            "rust/build.rs",
            "rust/src",
        ],
    );
}
