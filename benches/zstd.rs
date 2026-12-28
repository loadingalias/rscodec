//! Measure the Zstd decoder against zefiro, structured-zstd, rust-zstd, zstd-native, and mzstd, with libzstd as a reference
//! row, and the encoder against libzstd, zstd-native, and mzstd.

#[cfg(not(target_family = "wasm"))]
#[path = "zstd/mod.rs"]
mod rivals;

fn main() -> Result<(), Box<dyn core::error::Error>> {
    #[cfg(not(target_family = "wasm"))]
    rivals::main()?;
    Ok(())
}
