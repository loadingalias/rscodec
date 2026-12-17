//! Measure the pure-Rust DEFLATE rivals of C301, with libdeflate as a reference row.
//! The rivals build only where the benches measure: not on MSVC and not on WebAssembly.

#[cfg(not(any(target_env = "msvc", target_family = "wasm")))]
#[path = "deflate/mod.rs"]
mod rivals;

fn main() -> Result<(), Box<dyn core::error::Error>> {
    #[cfg(not(any(target_env = "msvc", target_family = "wasm")))]
    rivals::main()?;
    Ok(())
}
