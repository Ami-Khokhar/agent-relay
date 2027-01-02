//! Capture the revision of the native relay and its embedded inputs.
#[path = "../build_revision.rs"]
mod build_revision;
fn main() {
    build_revision::capture(
        "../..",
        "rust/relay",
        &[
            "rust/build_revision.rs",
            "rust/development_build.rs",
            "rust/relay/Cargo.toml",
            "rust/relay/Cargo.lock",
            "rust/relay/build.rs",
            "rust/relay/src",
            "skills/agent-relay",
            "config/agents.example.json",
            "pyproject.toml",
        ],
    );
}
