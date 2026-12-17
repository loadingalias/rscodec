#![no_main]

use libfuzzer_sys::fuzz_target;

#[path = "../../tests/common/deflate.rs"]
mod compare;

const INPUT_MAX: usize = 64 << 10;
const OUTPUT_MAX: usize = 64 << 10;

fuzz_target!(|stream: &[u8]| {
    if stream.len() <= INPUT_MAX {
        assert!(
            compare::agrees_with_checked(stream, OUTPUT_MAX),
            "one call and the checked loops disagree"
        );
    }
});
