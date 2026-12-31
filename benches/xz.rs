//! Measure the XZ decoder against lzma-turbo, with 7-Zip's assembly loop, and lzma-rust2, with liblzma as a reference row.
//! Measure the encoder against all three.

#[cfg(not(target_family = "wasm"))]
#[path = "xz/mod.rs"]
mod rivals;

fn main() -> Result<(), Box<dyn core::error::Error>> {
    #[cfg(not(target_family = "wasm"))]
    rivals::main()?;
    Ok(())
}
