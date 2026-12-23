//! Write a `FindMissingBlobsRequest` of the Remote Execution API into a stack buffer, and read it back.

use rscodec::protobuf::{self, Error, Message, Writer};

/// `message Digest { string hash = 1; int64 size_bytes = 2; }`
#[derive(Debug, Default, PartialEq)]
struct Digest<'a> {
    hash: &'a str,
    size_bytes: i64,
}

impl<'a> Digest<'a> {
    fn read(&mut self, mut message: Message<'a>) -> Result<(), Error> {
        while let Some(field) = message.next()? {
            match field.number() {
                1 => self.hash = field.string()?,
                2 => self.size_bytes = field.int64()?,
                _ => {}
            }
        }
        Ok(())
    }

    fn write(&self, out: &mut Writer<'_>) -> Result<(), Error> {
        out.string(1, self.hash)?;
        out.int64(2, self.size_bytes)
    }
}

/// ```proto
/// message FindMissingBlobsRequest {
///   string instance_name = 1;
///   repeated Digest blob_digests = 2;
///   DigestFunction.Value digest_function = 3;
/// }
/// ```
#[derive(Debug, Default, PartialEq)]
struct FindMissingBlobs<'a> {
    instance_name: &'a str,
    blob_digests: Vec<Digest<'a>>,
    digest_function: i32,
}

impl<'a> FindMissingBlobs<'a> {
    fn read(&mut self, mut message: Message<'a>) -> Result<(), Error> {
        while let Some(field) = message.next()? {
            match field.number() {
                1 => self.instance_name = field.string()?,
                2 => self.blob_digests.push_mut(Digest::default()).read(field.message()?)?,
                3 => self.digest_function = field.int32()?,
                _ => {}
            }
        }
        Ok(())
    }

    fn write(&self, out: &mut Writer<'_>) -> Result<(), Error> {
        out.string(1, self.instance_name)?;
        for digest in &self.blob_digests {
            out.message(2, |out| digest.write(out))?;
        }
        out.int32(3, self.digest_function)
    }
}

fn main() -> Result<(), Error> {
    let hashes = [
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
    ];
    let request = FindMissingBlobs {
        instance_name: "main",
        blob_digests: hashes
            .into_iter()
            .zip([0, 5])
            .map(|(hash, size_bytes)| Digest { hash, size_bytes })
            .collect(),
        digest_function: 1,
    };
    let mut buffer = [0; 256];
    let len = protobuf::write(&mut buffer, |out| request.write(out))?;
    assert_eq!(len, 146);

    let mut decoded = FindMissingBlobs::default();
    decoded.read(protobuf::read(&buffer[..len]))?;
    assert_eq!(decoded, request);
    Ok(())
}
