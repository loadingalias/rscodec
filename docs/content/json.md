# Read and Write JSON

```toml
[dependencies]
rscodec = { version = "0.1.0", features = ["json"] }
```

## Migrate a JSON Reader

Check the duplicate policy first. Both [profiles](#select-the-profile) reject repeated decoded keys, including keys in skipped objects.
Keep the existing reader if callers need every occurrence or depend on the last value.
The [Linux measurements](https://github.com/loadingalias/rscodec/blob/main/benches/README.md#json-comparison-at-48d75bd) cover the source at `48d75bd`.
The [bound on duplicate comparisons](#set-the-limits) came after release 0.1.0.

1. Frame each document before parsing. For JSON Lines, pass one record at a time.
2. Use [typed reads](#read-a-document) for known fields or [tokens](#read-the-tokens) for input order. Neither reader builds a tree.
3. Set all six [limits](#set-the-limits). Reuse the [slots](#size-the-scratch) and string buffer across documents.
4. Compare application values, error kinds and byte offsets with the existing reader. Include the cases below.
5. Commit results only after the full read succeeds. A late error can invalidate earlier callbacks.

| Input or requirement | What to check |
| --- | --- |
| `{"x":1,"\u0078":2}` | `Duplicate` at byte 7, the opening quote of the second key. |
| `{"a":{"x":1,"x":2}}` | `Duplicate` at byte 12, even if the decoder skips the inner object. |
| Exact decimals | Use `Rfc8259` and [check the number type](#read-numbers). For `1.50`, `as_str()` preserves the spelling and `to_decimal()` gives 150 × 10⁻². `to_i64()` returns `Type`. |
| Public SHA-256 digest | [Decode into 32 bytes](#decode-a-public-digest) and check the returned length. Accept escaped lowercase digits. Reject uppercase digits, invalid digits and incorrect lengths. |
| Signed input | Keep the original bytes for signature verification. The [writer](#write-a-document) cannot replay arbitrary number text or raw JSON. |

## Read a Document

The reader branches on input and uses public-data timing, except for a [secret string](#read-a-secret-string). Pass one document, its limits, a profile, scratch slots, and a closure to `json::read`.
Use `reader.value().members()?` for an object or `.elements()?` for an array. Call `next()?` to read each item.
When you know the field type, call `str`, `number`, `bool`, or `null` directly.
For example, `value.str()` reports `ErrorKind::Type` at the start of a non-string value.
If you accept several types, bind `mut value` and inspect `value.kind()?` before you read it.

The reader validates skipped values and the remaining input when the closure succeeds.
Returning early with `Ok` still rejects a duplicate key or trailing garbage. A caller error stops the read.

The [JOSE header example](../../examples/jose_header.rs) reads `alg` and checks the rest of the header.
Key comparison decodes escapes, so `"\u0061lg"` matches `"alg"`.

```sh
cargo run --locked --example jose_header --features json
```

## Decode a Public Digest

Enable `json` and `hex`. Pass `value.str()?` from a typed read to this function.
It accepts `sha256:` and exactly 64 lowercase hex digits. Treat `None` as an invalid descriptor.

```rust
use rscodec::{hex, json};

fn sha256(text: json::Str<'_>) -> Option<[u8; 32]> {
    let mut buf = [0; 71];
    let digits = text.decode(&mut buf).ok()?.strip_prefix("sha256:")?;
    let mut bytes = [0; 32];
    (hex::decode(digits.as_bytes(), &mut bytes).ok()?.len() == 32).then_some(bytes)
}
```

Plain text borrows the input. Escaped text uses the 71-byte buffer.
Check the returned length because [hex decoding](base64-and-hex.md) also accepts shorter values.

## Read a Secret String

Enable `json` and `base64`. Inside `with_dit`, read the document with `json::read_secret`, whose classifiers keep DIT timing.
Then `Value::base64url_secret` decodes one base64url string with the secret kernels. A reader of `json::read` or `json::visit` refuses it with `PublicReader`.
The document outside the string is public, and so are the length and the end of the string. The bytes of the string are secret.

```rust
use rscodec::{
    json::{self, Limits, Profile, Slot},
    with_dit,
};

fn main() -> Result<(), Box<dyn core::error::Error>> {
    let response = br#"{"type":"webauthn.create","challenge":"Zm9vYmFy"}"#;
    let limits = Limits {
        input_bytes_max: 4096,
        depth_max: 1,
        string_bytes_max: 512,
        members_max: 8,
        elements_max: 0,
        number_digits_max: 0,
    };
    let mut scratch = [Slot::EMPTY; 9];
    let mut challenge = [0; 64];
    let len = with_dit(|dit| {
        json::read_secret(dit, response, &limits, Profile::IJson, &mut scratch, |reader| {
            let mut members = reader.value().members()?;
            let mut len = None;
            while let Some((key, value)) = members.next()? {
                if key == "challenge" {
                    len = Some(value.base64url_secret(dit, &mut challenge)?.len());
                } else {
                    value.skip()?;
                }
            }
            Ok(len)
        })
    })??;
    assert_eq!(len.map(|len| &challenge[..len]), Some(&b"foobar"[..]));
    Ok(())
}
```

The text has no escape and no padding. The first byte outside the alphabet gives `Encoding` at its offset.
A short destination gives `Output` with the decoded length. After a symbol or trailing-bit error, the call clears the result region.
Clear the destination after use, also after a failure. `json::read` and `json::visit` keep their faster public classifiers.
On x86_64, a CPU without AVX2, BMI1, BMI2, and PCLMULQDQ reads with SWAR, which has no timing claim for the secret string.
On Windows, an unwind clears DIT. `json::read_secret` sets it again, but a panic caught inside the decoder clears it for the rest of that read.
[Timing evidence](base64-and-hex.md#timing-evidence)

## Read the Tokens

`json::visit` emits keys, scalar values, and both ends of each container in input order.
Strings and numbers borrow the input. Track container depth when a key must belong to a specific object.
Use token results only after the visit succeeds. Late errors can invalidate an earlier token prefix.

The [Cargo sparse-index example](../../examples/sparse_index.rs) keeps two top-level strings.
A nested feature named `cksum` cannot replace the package checksum.

```sh
cargo run --locked --example sparse_index --features json
```

`Str::borrowed()` borrows strings that contain no escapes.
`Str::decode(&mut buf)` also handles escapes. Use `Str::len()` for the decoded byte count.

## Read Numbers

| Method                     | Result                                                                                                                                                                          |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Number::as_str`           | Original number text                                                                                                                                                            |
| `Number::class`            | Integer, decimal fraction, or exponent form                                                                                                                                     |
| `Number::to_i64`, `to_u64` | Integer value. A fraction or exponent gives `Type`. A value outside the type gives `Range`.                                                                                     |
| `Number::to_decimal`       | Sign, `u128` coefficient, and `i32` exponent. `1.50` gives 150 × 10⁻². More than 38 coefficient digits after leading zeros or a resulting exponent outside `i32` gives `Range`. |
| `Number::to_f64`           | Nearest binary64 value, with ties to even. Underflow preserves the sign of zero. Overflow gives `Range`.                                                                        |

## Select the Profile

Both profiles reject duplicate decoded keys within an object and unpaired surrogate escapes.
`Profile::Rfc8259` accepts any JSON number within the caller's digit limit. Its accessors check the requested representation.

`Profile::IJson` also rejects Unicode noncharacters, regardless of how they are encoded.
Its number policy rejects integers outside ±(2⁵³ − 1), numbers with more than 17 significant digits,
overflow to infinity, and nonzero values that round to zero.
An integer here has no fraction or exponent. Leading and trailing zero digits of the coefficient do not count as significant.

## Set the Limits

Set all six fields of `Limits` for the documents you accept.

| Field                         | What it counts                                                          |
| ----------------------------- | ----------------------------------------------------------------------- |
| `input_bytes_max`             | Bytes in the whole document, checked before parsing                     |
| `depth_max`                   | Open containers. A scalar has depth 0 and `[]` has depth 1.             |
| `string_bytes_max`            | Input bytes between the quotes of each string or key, including escapes |
| `members_max`, `elements_max` | Members per object and elements per array                               |
| `number_digits_max`           | Digits across the integer, fraction, and exponent                       |

In the unreleased reader, duplicate checks compare each decoded key byte at most 16 times, even when many keys share a long prefix.
This count excludes validation, fingerprint calculation, and sorting numeric values.
The reader compares literal bytes in blocks after the last escape. It needs no extra slots or decoded key buffer.
A `Duplicate` error identifies the opening quote of the first repeated key, even if another error follows.

## Size the Scratch

Lend one `Slot` per open container and one per key of each open object. An object with eight scalar members needs nine slots.
Initialize them with `Slot::EMPTY`. For depth `d` and at most `m` members per object, `d × (m + 1)` slots suffice.
A shorter slice sets a storage limit. `Scratch` identifies the container or key that exceeded it.

## Write a Document

`json::write(&mut out, |root| ...)` returns the length of one compact JSON value.
Read only `&out[..len]` after success. Use `object` and `member` for objects, or `array` and `item` for arrays.
The writer escapes strings and keys. The caller selects unique keys.

Enable `base64` with `json` to write base64url strings directly.
Use `base64url` for public bytes and `base64url_secret` inside `with_dit` for a secret.
The [ceremony options example](../../examples/ceremony_options.rs) writes a WebAuthn challenge into the output buffer.

```sh
cargo run --locked --example ceremony_options --features json,base64
```

A write error restores the logical length of the failed value. The buffer can still contain bytes from that value.
Retry the entire document in a larger buffer after `Full`. Clear caller-owned secret buffers after use, including after failure.

## Size the Slice

| Value                   | Output bytes                                                           |
| ----------------------- | ---------------------------------------------------------------------- |
| String or key           | `json::string_len(text)`, including quotes and escapes                 |
| Object key separator    | 1 for `:`                                                              |
| Base64url string        | Encoded length plus 2 quotes                                           |
| Integer or finite float | At most `I64_BYTES_MAX`, `U64_BYTES_MAX` (20), or `F64_BYTES_MAX` (24) |
| `true`, `false`, `null` | 4, 5, 4                                                                |
| Object or array         | 2 delimiters and 1 comma between adjacent items                        |

## Errors

Inspect `error.kind()` and `error.offset()`. Input offsets count bytes from zero.

| Kind                                | Meaning                                                                                                                                   |
| ----------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| `Syntax`, `End`                     | Invalid syntax at the offset, or an incomplete value at end of input                                                                      |
| `Utf8`, `Surrogate`, `Noncharacter` | Invalid UTF-8, an unpaired surrogate escape, or an I-JSON noncharacter                                                                    |
| `Duplicate`                         | Opening quote of the first repeated decoded key in the same object                                                                        |
| `Number`, `Range`                   | The I-JSON profile rejects the number, or the requested type cannot represent it.                                                         |
| `Limit(limit)`, `Scratch`           | The configured limit or slot capacity was exceeded.                                                                                       |
| `Type`                              | The value has the wrong type, or the writer closure supplied no root value.                                                               |
| `Output`                            | An escaped string or a secret base64url string needs a larger buffer. The offset is the required size.                                    |
| `Encoding`                          | A secret base64url string has a byte outside the alphabet, a length that no text has, or trailing bits that are not zero.                 |
| `PublicReader`                      | `Value::base64url_secret` ran in a reader of `json::read` or `json::visit`. Read the document with `json::read_secret`.                   |
| `Full`, `NonFinite`                 | The writer ran out of space or received NaN or infinity. The offset is the logical length before the failed value or enclosing container. |

## JSONTestSuite

Both profiles reject every `n_` file in JSONTestSuite at `1ef36fa`. They accept the `y_` files with these exceptions.

| File                                                                                                                                                                                                                                                                                                                                       | `Rfc8259`   | `IJson`        |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------- | -------------- |
| `y_object_duplicated_key.json`, `y_object_duplicated_key_and_value.json`                                                                                                                                                                                                                                                                   | `Duplicate` | `Duplicate`    |
| `y_string_escaped_noncharacter.json`, `y_string_last_surrogates_1_and_2.json`, `y_string_nonCharacterInUTF-8_U+10FFFF.json`, `y_string_nonCharacterInUTF-8_U+FFFF.json`, `y_string_unicode_U+10FFFE_nonchar.json`, `y_string_unicode_U+1FFFE_nonchar.json`, `y_string_unicode_U+FDD0_nonchar.json`, `y_string_unicode_U+FFFE_nonchar.json` | reads       | `Noncharacter` |

The suite leaves the `i_` cases to the reader.

| Files                                                                                               | `Rfc8259`                                      | `IJson`      |
| --------------------------------------------------------------------------------------------------- | ---------------------------------------------- | ------------ |
| The 10 `i_number_` files: a huge exponent, an overflow, an underflow, and integers past ±(2^53 − 1) | reads, if `number_digits_max` holds the digits | `Number`     |
| The 10 `i_string_` and `i_object_` files with a surrogate escape without its pair                   | `Surrogate`                                    | `Surrogate`  |
| The 11 `i_string_` files that are not UTF-8, `i_string_UTF-16LE_with_BOM.json` among them           | `Utf8`                                         | `Utf8`       |
| `i_string_utf16BE_no_BOM.json`, `i_string_utf16LE_no_BOM.json`                                      | `Syntax` (a NUL byte)                          | `Syntax`     |
| `i_structure_500_nested_arrays.json`                                                                | reads, if `depth_max` is 500 or more           | as `Rfc8259` |
| `i_structure_UTF-8_BOM_empty_object.json`                                                           | `Syntax` at offset 0 (a byte order mark)       | `Syntax`     |
