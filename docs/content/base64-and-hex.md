# Encode/Decode Base64 and Hex

Enable the codecs you need.

```toml
[dependencies]
rscodec = { version = "0.3.0", features = ["base64", "hex"] }
```

| Format    | API                         | Accepted text                                           |
| --------- | --------------------------- | ------------------------------------------------------- |
| Base64    | `base64::Profile::Standard` | Standard alphabet (`+`, `/`), with required `=` padding |
| Base64url | `base64::Profile::Url`      | URL alphabet (`-`, `_`), without padding                |
| Hex       | `hex`                       | Two lowercase hexadecimal digits per byte               |

Decoders reject whitespace, other alphabets, misplaced padding, and nonzero trailing bits.
Both timing classes return the same bytes, error kind, and offset.

## Decode a Base64url Token into a Stack Buffer

Call `Profile::Url.decode(text, &mut out)` for a public identifier. The result borrows the bytes written to `out`.
Run the [public identifier example](../../examples/base64url.rs) from the checkout.

```sh
cargo run --locked --example base64url --features base64
```

## Select the Timing Class

Use `encode` and `decode` for public data, such as a signature or digest.
Use `encode_secret` and `decode_secret` for private keys, bearer tokens, and other secrets.

```rust
use rscodec::{hex, with_dit};

fn main() -> Result<(), Box<dyn core::error::Error>> {
    let mut key = [0; 2];
    with_dit(|dit| hex::decode_secret(dit, b"c0de", &mut key))??;
    assert_eq!(key, [0xc0, 0xde]);
    Ok(())
}
```

One `with_dit` scope can serve several secret calls on the same thread.
On Arm CPUs with data independent timing (DIT), the scope sets `PSTATE.DIT` and restores its previous state.
On a CPU known to lack DIT, the scope runs without that hardware guarantee.
On AArch64, an unknown DIT capability gives `DitUnknown` before the closure runs.
Enable `std` for detection on Linux, Android, Apple systems, and Windows. A build for known DIT hardware can use `-C target-feature=+dit`.
On Windows, `std` reports no DIT, so the first scope runs one probe instruction. On a CPU without DIT, a debugger shows one first-chance exception.
On Windows, an unwind clears `PSTATE.DIT`. Each secret call in a scope sets it again. After an unwind out of the scope, the earlier state does not come back.

Secret functions clear explicit temporary arrays that held input or output. The caller owns the input and output.
Registers and stack slots that the compiler uses to spill registers fall outside this guarantee.

## Size the Output

`Profile::encoded_len(n)` and `hex::encoded_len(n)` return `None` if the required size exceeds `usize`.
`Profile::decoded_len(text)` and `hex::decoded_len(text)` check the length. Call `decode` to validate the characters.

## Errors

Read `error.kind()` and `error.offset()`. Decoders check length, output capacity, then characters and trailing bits.

| Error          | Offset                        | Action                               |
| -------------- | ----------------------------- | ------------------------------------ |
| `Length`       | Input length                  | Correct the text length or padding.  |
| `Output`       | Required output length        | Retry with a buffer of that size.    |
| `Symbol`       | First invalid byte            | Reject the text.                     |
| `TrailingBits` | Last character before padding | Reject the noncanonical base64 text. |

Length and capacity errors leave the buffer untouched. After a character or trailing-bit error, public output is unspecified.
Secret decode clears the result region. Bytes beyond that region stay untouched.

## Kernels

`Backend::new(kernel)` returns a backend when the CPU supports it.
Use `encode_with` or `decode_with` to select a public backend explicitly.
With `std`, dispatch can use CPU detection. Without it, dispatch uses build-time target features.

| Target  | Base64                                                  | Hex                              |
| ------- | ------------------------------------------------------- | -------------------------------- |
| x86_64  | AVX-512 VBMI (public), AVX-512BW, AVX2, SSSE3, portable | AVX-512BW, AVX2, SSSE3, portable |
| AArch64 | Neon, portable                                          | Neon, portable                   |
| wasm32  | SIMD128 when enabled, portable                          | SIMD128 when enabled, portable   |

Other architectures use the portable code. [Platform test coverage](support.md)

## Timing Evidence

Secret kernels have no branch and no memory address that depends on secret bytes. Length, padding, validity, error kind, and error offset are public.
A default build uses the default target features. A native build uses `-C target-cpu=native`.

| Check | Result |
| --- | --- |
| Instruction scan of the binary | No finding at `f5736c5` in the default Linux builds for x86-64 and AArch64, and none at `ea85a8e` in the native Graviton4 build. The scan includes the classifiers of `json::read_secret`. |
| Stack residue | None in 2,787 secret calls of each build at `ea85a8e`: default Xeon 6975P-C, default Graviton4, and native Graviton4. A public control left residue in 36 of 11,745 calls on Xeon and in 40 of 6,171 on Graviton4. |
| Instruction and branch counts | One count for each length and outcome, in the same builds at `ea85a8e`. Xeon ran 15,606 cases, and each Graviton4 build ran 9,620. |
| Fixed versus random inputs | All six secret operations passed at 16, 32, 64, and 4,096 decoded bytes, in the same builds at `28bdb86`. The largest absolute t statistic was 3.15, against a limit of 8. |
| The later hex decoder of `927d7db` | It passed the four checks in the default Xeon build. The largest absolute t statistic was 2.48. |

One result has no known cause. In the native Graviton4 build, standard base64 encode at 4,096 bytes exceeded the limit in two of 35 runs.
The largest absolute t statistic was 17.04. All 12 runs of the default build passed.

No timing claim covers WebAssembly engines, or native x86-64 builds that emit VBMI or FP16 instructions outside Intel's list.
Intel's guarantee needs data operand independent timing mode (DOITM), which the operating system must enable. The tests did not set it.

To scan your own Linux build, run this command from the checkout. It needs `objdump`.
The command turns off overflow checks, as the default release profile of a dependent crate does.

```sh
cargo run --locked --release -p rscodec-ct --config 'profile.release.overflow-checks=false' -- scan
```
