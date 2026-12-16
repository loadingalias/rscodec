//! Check decoded key uniqueness before any tree can discard a repeated member.
use core::{fmt, fmt::Write as _};
use std::collections::HashSet;

use criterion::{Criterion, Throughput};
use rscodec::json::{self, ErrorKind, Profile, Slot};
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, Visitor},
};

use super::Text;
use crate::{Aligned, Group, LIMITS};

const KEYS: usize = 1024;

struct Unique(bool);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> Visitor<'de> for Object {
            type Value = Unique;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object of integers")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Unique, M::Error> {
                let mut seen = HashSet::with_capacity(KEYS + 1);
                let mut unique = true;
                while let Some((key, _)) = map.next_entry::<Text<'de>, u64>()? {
                    unique &= seen.insert(key);
                }
                Ok(Unique(unique))
            }
        }
        deserializer.deserialize_map(Object)
    }
}

fn jiter_unique(doc: &[u8]) -> bool {
    let mut parser = jiter::Jiter::new(doc);
    let mut seen = HashSet::with_capacity(KEYS + 1);
    let mut unique = true;
    let mut key = parser.next_object().expect("an object");
    while let Some(name) = key {
        unique &= seen.insert(name.to_owned());
        parser.next_int().expect("an integer");
        key = parser.next_key().expect("a key or the end");
    }
    parser.finish().expect("one document");
    unique
}

pub(crate) fn bench(criterion: &mut Criterion) {
    let mut group = Group::new(criterion, "json-strict");
    let body = "a".repeat(247);
    let mut wide = String::from("{");
    let mut early = wide.clone();
    let mut late = wide.clone();
    for i in 0..KEYS {
        let digits = i * 509 % KEYS;
        let comma = if i == 0 { "" } else { "," };
        write!(wide, r#"{comma}"key{i:04x}":0"#).expect("a String takes each key");
        write!(early, r#"{comma}"\u0061{digits:04x}{body}tail":0"#).expect("a String takes each key");
        write!(late, r#"{comma}"\u0061{body}{digits:04x}tail":0"#).expect("a String takes each key");
    }
    let repeat = format!(r#"{late},"a{body}{:04x}tail":0"#, 510 * 509 % KEYS);
    let offset = late.len() + 1;
    for (name, mut text, duplicate) in [
        ("wide", wide, None),
        ("early", early, None),
        ("late", late, None),
        ("repeat", repeat, Some(offset)),
    ] {
        text.push('}');
        let doc = Aligned::new(text.as_bytes());
        group.throughput(Throughput::Bytes(doc.len() as u64));
        let check = |unique, _: &mut ()| assert_eq!(unique, duplicate.is_none(), "{name}");
        group.row(
            "serde_json",
            name,
            (),
            |()| serde_json::from_slice::<Unique>(&doc).expect("valid").0,
            check,
        );
        group.row(
            "sonic-rs",
            name,
            (),
            |()| sonic_rs::from_slice::<Unique>(&doc).expect("valid").0,
            check,
        );
        group.row(
            "flexon",
            name,
            (),
            |()| flexon::from_slice::<Unique>(&doc).expect("valid").0,
            check,
        );
        group.row("jiter", name, (), |()| jiter_unique(&doc), check);
        group.row(
            "simd-json",
            name,
            Aligned::zeroed(doc.len()),
            |copy| {
                copy.copy_from_slice(&doc);
                simd_json::serde::from_slice::<Unique>(copy).expect("valid").0
            },
            |unique, _| check(unique, &mut ()),
        );
        group.row(
            "rscodec",
            name,
            vec![Slot::EMPTY; KEYS + 2],
            |scratch| {
                json::read(&doc, &LIMITS, Profile::Rfc8259, scratch, |reader| {
                    let mut members = reader.value().members()?;
                    while let Some((_, value)) = members.next()? {
                        value.number()?.to_u64()?;
                    }
                    Ok(())
                })
            },
            |result, _| {
                assert_eq!(
                    result.err().map(|e| (e.kind(), e.offset())),
                    duplicate.map(|at| (ErrorKind::Duplicate, at))
                )
            },
        );
    }
}
