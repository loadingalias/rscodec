//! Measure the pure-Rust Brotli rivals of C305, with Google's C library as a reference row.
//! The rivals build only where the benches measure: not on MSVC and not on WebAssembly.

#[cfg(not(any(target_env = "msvc", target_family = "wasm")))]
#[path = "brotli/mod.rs"]
mod rivals;

fn main() {
    #[cfg(not(any(target_env = "msvc", target_family = "wasm")))]
    rivals::main();
}
