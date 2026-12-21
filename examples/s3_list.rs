//! Read the sizes and the truncation flag of an S3 `ListObjectsV2` page, by namespace and local name.

use rscodec::xml::{self, ErrorKind, Limits, Slot};

const S3: &str = "http://s3.amazonaws.com/doc/2006-03-01/";

fn main() -> Result<(), xml::Error> {
    let page = br#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <Name>bucket</Name>
  <KeyCount>2</KeyCount>
  <IsTruncated>true</IsTruncated>
  <Contents><Key>a.jpg</Key><ETag>&quot;7e1c&quot;</ETag><Size>434234</Size></Contents>
  <Contents><Key>b &amp; c.jpg</Key><ETag>&quot;9f2a&quot;</ETag><Size>12</Size></Contents>
  <NextContinuationToken>1ueGcxLPRx1Tr</NextContinuationToken>
</ListBucketResult>"#;
    let limits = Limits {
        input_bytes_max: 1 << 20,
        depth_max: 3,
        name_bytes_max: 64,
        attributes_max: 1,
        text_bytes_max: 1024,
        bindings_max: 1,
        expansion_bytes_max: 0,
        entity_depth_max: 0,
    };
    // Three open elements, `ListBucketResult`, `Contents`, and one field, and the declaration of the root.
    let mut scratch = [Slot::EMPTY; 4];
    let mut buf = [0; 1024];
    let (mut bytes, mut truncated) = (0_u64, false);
    xml::read(page, &limits, &mut scratch, &mut [], None, |reader| {
        let mut fields = reader.root()?.children();
        while let Some(field) = fields.next()? {
            if field.is(S3, "IsTruncated") {
                truncated = field.text(&mut buf)? == "true";
            } else if field.is(S3, "Contents") {
                let mut object = field.children();
                while let Some(field) = object.next()? {
                    if field.is(S3, "Size") {
                        let at = field.offset();
                        let size = field.text(&mut buf)?.parse::<u64>();
                        bytes += size.map_err(|_| xml::Error::new(ErrorKind::Type, at))?;
                    }
                }
            }
        }
        Ok(())
    })?;
    assert!(truncated && bytes == 434_246);
    Ok(())
}
