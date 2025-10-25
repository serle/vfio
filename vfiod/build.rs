//! Build script for vfiod
//!
//! Links DPDK libraries if available

fn main() {
    // Try to link DPDK via pkg-config
    if pkg_config::probe_library("libdpdk").is_ok() {
        println!("cargo:rustc-cfg=feature=\"dpdk\"");
        // pkg-config automatically adds all necessary link flags
        println!("cargo:rerun-if-changed=build.rs");
    } else {
        println!("cargo:warning=DPDK not found - building without DPDK support");
        println!("cargo:warning=DPDK primary initialization will fail at runtime");
    }
}
