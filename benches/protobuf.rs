//! Measure the Protocol Buffers reader, writer, and session against their rivals.
//! The rivals build only where the benches measure: not on WebAssembly.

#[cfg(not(target_family = "wasm"))]
#[path = "protobuf/mod.rs"]
mod rivals;

fn main() {
    #[cfg(not(target_family = "wasm"))]
    rivals::main();
}
