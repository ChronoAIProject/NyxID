//! Report unsupported builds before native dependencies can fail on WebAssembly.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let web = std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32")
        && std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("unknown");
    if web
        && (!cfg!(feature = "browser")
            || cfg!(feature = "reqwest")
            || !cfg!(feature = "rust-crypto")
            || cfg!(feature = "aws-lc-rs"))
    {
        println!(
            "cargo::error=wasm32-unknown-unknown requires --no-default-features --features browser,rust-crypto. Supply a Transport without reqwest or aws-lc-rs."
        );
    }
}
