// Stamps each build so a newer CLI/MCP binary can detect and replace an older
// running daemon after an upgrade.
fn main() {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    println!("cargo:rustc-env=AGENTLINK_BUILD_ID={ts}");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
}
