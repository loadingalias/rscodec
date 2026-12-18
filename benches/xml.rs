//! Measure the XML rivals of C403: token visits, typed reads of list pages, and writes of request bodies.
//! The rivals build only where the benches measure: not on WebAssembly.

#[cfg(not(target_family = "wasm"))]
#[path = "xml/mod.rs"]
mod rivals;

fn main() {
    #[cfg(not(target_family = "wasm"))]
    rivals::main();
}
