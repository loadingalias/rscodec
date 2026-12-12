//! Measure the Zstd archive decoders of C304: zefiro, structured-zstd, rust-zstd, and libzstd as a reference row.

#[cfg(not(target_family = "wasm"))]
#[path = "zstd/mod.rs"]
mod rivals;

fn main() -> Result<(), Box<dyn core::error::Error>> {
    #[cfg(not(target_family = "wasm"))]
    rivals::main()?;
    Ok(())
}
