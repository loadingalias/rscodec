//! Compares the Zstd decoder with zefiro, structured-zstd, rust-zstd, zstd-native, and mzstd, and the encoder with libzstd,
//! zstd-native, and mzstd. `cargo bench` times the inputs whose `<group>/<input>` has one of the arguments in it, and
//! `cargo test` only checks them.

#[cfg(not(target_family = "wasm"))]
#[path = "zstd/mod.rs"]
mod rivals;

fn main() {
    #[cfg(not(target_family = "wasm"))]
    rivals::main();
}
