use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");

    // Pass the path to the toy_mcp bin as an environment variable so we can
    // run it during tests. Tests may fail if the bin hasn't been built first.
    let target_dir = target_directory();
    let profile = env::var("PROFILE").unwrap();
    let bin = target_dir
        .join(&profile)
        .join(format!("toy_mcp{}", env::consts::EXE_SUFFIX));
    println!("cargo::rustc-env=TOY_MCP_BIN={}", bin.display());
    println!("cargo::rustc-env=CARGO_PROFILE={profile}");
}

fn target_directory() -> PathBuf {
    let output = Command::new(env::var("CARGO").unwrap())
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(env::var("CARGO_MANIFEST_DIR").unwrap())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    PathBuf::from(metadata["target_directory"].as_str().unwrap())
}
