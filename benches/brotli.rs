//! Measure the pure-Rust Brotli rivals of C305, with Google's C library as a reference row.
//! The native benchmarks compare the same streams on Linux, Windows, and macOS.

#[cfg(not(target_family = "wasm"))]
#[path = "brotli/mod.rs"]
mod rivals;

fn main() -> Result<(), Box<dyn core::error::Error>> {
    #[cfg(not(target_family = "wasm"))]
    rivals::main()?;
    Ok(())
}
