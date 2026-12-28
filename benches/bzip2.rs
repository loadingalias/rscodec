//! Measure the bzip2 decoder against mibz2, libbz2-rs-sys, and bzip2 1.0.8.

#[cfg(not(target_family = "wasm"))]
#[path = "bzip2/mod.rs"]
mod rivals;

fn main() -> Result<(), Box<dyn core::error::Error>> {
    #[cfg(not(target_family = "wasm"))]
    rivals::main()?;
    Ok(())
}
