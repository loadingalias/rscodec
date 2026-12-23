//! Measure the XML reader and writer against their rivals: token visits, typed reads of list pages, and writes.
//! The rivals build only where the benches measure: not on WebAssembly.

#[cfg(not(target_family = "wasm"))]
#[path = "xml/mod.rs"]
mod rivals;

fn main() {
    #[cfg(not(target_family = "wasm"))]
    rivals::main();
}
