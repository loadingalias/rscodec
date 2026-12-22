//! The encodings of XML 1.0 section 4.3.3 that the reader reads, and their conversion to UTF-8.

use super::{Error, ErrorKind};

/// An encoding of a document, or of a name in its declaration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Encoding {
    Utf8,
    /// The name `UTF-16`, in either byte order.
    Utf16,
    Utf16Le,
    Utf16Be,
    /// The character of each byte from 0x80, or 0 where the byte has none.
    Single(&'static [u16; 128]),
}

impl Encoding {
    /// The UTF-16 form of `input` by XML 1.0 appendix F: a byte-order mark, or `<?` in UTF-16.
    pub(super) const fn utf16(input: &[u8]) -> Option<Self> {
        match input {
            [0xfe, 0xff, ..] | [0, b'<', 0, b'?', ..] => Some(Self::Utf16Be),
            [0xff, 0xfe, ..] | [b'<', 0, b'?', 0, ..] => Some(Self::Utf16Le),
            _ => None,
        }
    }

    /// The encoding of a document from its UTF-16 form, its byte-order mark, and the encoding name of its
    /// declaration. `None` when they disagree, or when the reader does not read the named encoding.
    pub(super) fn of(utf16: Option<Self>, bom: bool, name: Option<&str>) -> Option<Self> {
        let Some(name) = name else {
            // UTF-16 without a byte-order mark must name its encoding.
            return utf16.map_or(Some(Self::Utf8), |form| bom.then_some(form));
        };
        let (_, named) = NAMES
            .iter()
            .find(|(names, _)| names.split(' ').any(|known| known.eq_ignore_ascii_case(name)))?;
        match (utf16, *named) {
            (None, Self::Utf8) => Some(Self::Utf8),
            (None, Self::Single(table)) if !bom => Some(Self::Single(table)),
            (Some(form), Self::Utf16) => Some(form),
            (Some(form), named) if form == named => Some(form),
            _ => None,
        }
    }

    /// The character of `byte` in this single-byte encoding.
    pub(super) fn char(self, byte: u8) -> Option<char> {
        match (self, byte.checked_sub(0x80)) {
            (_, None) => Some(char::from(byte)),
            (Self::Single(table), Some(high)) => char::from_u32(table[usize::from(high)].into()).filter(|&c| c != '\0'),
            _ => None,
        }
    }

    /// The bytes of the input for each UTF-16 unit of the converted text, or 0 for UTF-8, which needs no conversion.
    pub(super) const fn unit_bytes(self) -> usize {
        match self {
            Self::Utf8 => 0,
            Self::Single(_) => 1,
            _ => 2,
        }
    }

    /// Converts `input`, in this encoding other than UTF-8, to UTF-8 in `buf`, up to its first byte that has no
    /// character. Gives the text, and the refusal at its end: [`ErrorKind::Unmapped`] or [`ErrorKind::End`].
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Buffer`] at the first character that `buf` cannot hold.
    pub(super) fn convert<'a>(self, input: &[u8], buf: &mut &'a mut [u8]) -> Result<(&'a str, ErrorKind), Error> {
        // Each offset of the reader fits in a `u32`.
        let capacity = buf.len().min(u32::MAX as usize);
        let (len, read, bad) = self.fill(input, &mut buf[..capacity]);
        if bad == ErrorKind::Buffer {
            return Err(Error::new(bad, read));
        }
        let (text, remaining) = core::mem::take(buf).split_at_mut(len);
        *buf = remaining;
        Ok((core::str::from_utf8(text).unwrap_or_default(), bad))
    }

    /// Writes the characters of `input` to `out` in UTF-8. Gives the bytes that it wrote, the bytes that it read, and
    /// why it stopped: [`ErrorKind::End`], [`ErrorKind::Buffer`] at a character that `out` cannot hold, or
    /// [`ErrorKind::Unmapped`] at bytes that have no character, which the end of `input` can also cause. It copies
    /// UTF-8 with no check, and stops only before a character that `input` cuts.
    pub(super) fn fill(self, input: &[u8], out: &mut [u8]) -> (usize, usize, ErrorKind) {
        let (units, odd) = input.as_chunks::<2>();
        let unit = |&pair: &[u8; 2]| match self {
            Self::Utf16Be => u16::from_be_bytes(pair),
            _ => u16::from_le_bytes(pair),
        };
        match self {
            Self::Utf8 => {
                let room = input.len().min(out.len());
                // The first byte of a character of n bytes has n leading ones, or none in ASCII.
                let bytes = input[..room].iter().rev().take(3).position(|&byte| byte & 0xc0 != 0x80);
                let cut = bytes
                    .map(|after| after + 1)
                    .filter(|&bytes| input[room - bytes].leading_ones() as usize > bytes);
                let len = room - cut.unwrap_or(0);
                out[..len].copy_from_slice(&input[..len]);
                let stop = if len == input.len() {
                    ErrorKind::End
                } else if room < input.len() {
                    ErrorKind::Buffer
                } else {
                    ErrorKind::Unmapped
                };
                (len, len, stop)
            }
            Self::Single(_) => copy(input.iter().map(|&byte| self.char(byte)), 1, out),
            // An odd last byte has no character.
            _ => copy(
                char::decode_utf16(units.iter().map(unit))
                    .map(Result::ok)
                    .chain(odd.first().map(|_| None)),
                2,
                out,
            ),
        }
    }
}

/// Writes `chars` to `out` in UTF-8 up to the first `None`, with the result of [`Encoding::fill`]. Each UTF-16 unit of
/// a character has `unit_bytes` bytes in the input.
fn copy(chars: impl Iterator<Item = Option<char>>, unit_bytes: usize, out: &mut [u8]) -> (usize, usize, ErrorKind) {
    let (mut len, mut read) = (0, 0);
    for c in chars {
        let Some(c) = c else {
            return (len, read, ErrorKind::Unmapped);
        };
        let Some(free) = out.get_mut(len..len + c.len_utf8()) else {
            return (len, read, ErrorKind::Buffer);
        };
        len += c.encode_utf8(free).len();
        read += unit_bytes * c.len_utf16();
    }
    (len, read, ErrorKind::End)
}

/// The table of a single-byte encoding: each byte below `first` from 0x80 is the control character of its value,
/// and `chars` holds the character of each byte from `first`, with `\0` where the byte has none.
const fn table(first: u8, chars: &str) -> [u16; 128] {
    let (mut table, mut byte, mut at) = ([0; 128], 0x80, 0);
    let bytes = chars.as_bytes();
    while byte < first {
        table[byte as usize - 0x80] = byte as u16;
        byte += 1;
    }
    while at < bytes.len() {
        // A character of the Basic Multilingual Plane has at most three bytes in UTF-8.
        let (c, len) = match bytes[at] {
            lead @ 0..0x80 => (lead as u16, 1),
            lead @ 0xc0..0xe0 => ((lead as u16 & 0x1f) << 6 | (bytes[at + 1] as u16 & 0x3f), 2),
            lead => (
                (lead as u16 & 0x0f) << 12 | (bytes[at + 1] as u16 & 0x3f) << 6 | (bytes[at + 2] as u16 & 0x3f),
                3,
            ),
        };
        table[byte as usize - 0x80] = c;
        (byte, at) = (byte.wrapping_add(1), at + len);
    }
    assert!(byte == 0, "a table has a character for each byte from 0x80");
    table
}

/// The IANA names and aliases of each encoding, as XML 1.0 section 4.3.3 recommends. The tables are the mapping files
/// of unicode.org: `ISO8859/8859-N.TXT` and `VENDORS/MICSFT/WINDOWS/CP125N.TXT`.
#[rustfmt::skip]
const NAMES: [(&str, Encoding); 29] = [
    ("UTF-8 csUTF8", Encoding::Utf8),
    ("UTF-16 csUTF16", Encoding::Utf16),
    ("UTF-16LE csUTF16LE", Encoding::Utf16Le),
    ("UTF-16BE csUTF16BE", Encoding::Utf16Be),
    ("US-ASCII ANSI_X3.4-1968 ANSI_X3.4-1986 cp367 csASCII IBM367 iso-ir-6 ISO646-US ISO_646.irv:1991 us",
        Encoding::Single(&[0; 128])),
    ("ISO-8859-1 ISO_8859-1 ISO_8859-1:1987 iso-ir-100 latin1 l1 IBM819 CP819 csISOLatin1", Encoding::Single(&table(0xa0,
        "\u{a0}¡¢£¤¥¦§¨©ª«¬\u{ad}®¯°±²³´µ¶·¸¹º»¼½¾¿ÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏÐÑÒÓÔÕÖ×ØÙÚÛÜÝÞßàáâãäåæçèéêëìíîïðñòóôõö÷øùúûüýþÿ"))),
    ("ISO-8859-2 ISO_8859-2 ISO_8859-2:1987 iso-ir-101 latin2 l2 csISOLatin2", Encoding::Single(&table(0xa0,
        "\u{a0}Ą˘Ł¤ĽŚ§¨ŠŞŤŹ\u{ad}ŽŻ°ą˛ł´ľśˇ¸šşťź˝žżŔÁÂĂÄĹĆÇČÉĘËĚÍÎĎĐŃŇÓÔŐÖ×ŘŮÚŰÜÝŢßŕáâăäĺćçčéęëěíîďđńňóôőö÷řůúűüýţ˙"))),
    ("ISO-8859-3 ISO_8859-3 ISO_8859-3:1988 iso-ir-109 latin3 l3 csISOLatin3", Encoding::Single(&table(0xa0,
        "\u{a0}Ħ˘£¤\0Ĥ§¨İŞĞĴ\u{ad}\0Ż°ħ²³´µĥ·¸ışğĵ½\0żÀÁÂ\0ÄĊĈÇÈÉÊËÌÍÎÏ\0ÑÒÓÔĠÖ×ĜÙÚÛÜŬŜßàáâ\0äċĉçèéêëìíîï\0ñòóôġö÷ĝùúûüŭŝ˙"))),
    ("ISO-8859-4 ISO_8859-4 ISO_8859-4:1988 iso-ir-110 latin4 l4 csISOLatin4", Encoding::Single(&table(0xa0,
        "\u{a0}ĄĸŖ¤ĨĻ§¨ŠĒĢŦ\u{ad}Ž¯°ą˛ŗ´ĩļˇ¸šēģŧŊžŋĀÁÂÃÄÅÆĮČÉĘËĖÍÎĪĐŅŌĶÔÕÖ×ØŲÚÛÜŨŪßāáâãäåæįčéęëėíîīđņōķôõö÷øųúûüũū˙"))),
    ("ISO-8859-5 ISO_8859-5 ISO_8859-5:1988 iso-ir-144 cyrillic csISOLatinCyrillic", Encoding::Single(&table(0xa0,
        "\u{a0}ЁЂЃЄЅІЇЈЉЊЋЌ\u{ad}ЎЏАБВГДЕЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯабвгдежзийклмнопрстуфхцчшщъыьэюя№ёђѓєѕіїјљњћќ§ўџ"))),
    ("ISO-8859-6 ISO_8859-6 ISO_8859-6:1987 iso-ir-127 ECMA-114 ASMO-708 arabic csISOLatinArabic ISO-8859-6-E \
        ISO_8859-6-E csISO88596E ISO-8859-6-I ISO_8859-6-I csISO88596I", Encoding::Single(&table(0xa0,
        "\u{a0}\0\0\0¤\0\0\0\0\0\0\0،\u{ad}\0\0\0\0\0\0\0\0\0\0\0\0\0؛\0\0\0؟\0ءآأؤإئابةتثجحخدذرزسشصضطظعغ\0\0\0\0\0ـفقكلمنهوىي\
        \u{64b}\u{64c}\u{64d}\u{64e}\u{64f}\u{650}\u{651}\u{652}\0\0\0\0\0\0\0\0\0\0\0\0\0"))),
    ("ISO-8859-7 ISO_8859-7 ISO_8859-7:1987 iso-ir-126 ELOT_928 ECMA-118 greek greek8 csISOLatinGreek",
        Encoding::Single(&table(0xa0,
        "\u{a0}‘’£€₯¦§¨©ͺ«¬\u{ad}\0―°±²³΄΅Ά·ΈΉΊ»Ό½ΎΏΐΑΒΓΔΕΖΗΘΙΚΛΜΝΞΟΠΡ\0ΣΤΥΦΧΨΩΪΫάέήίΰαβγδεζηθικλμνξοπρςστυφχψωϊϋόύώ\0"))),
    ("ISO-8859-8 ISO_8859-8 ISO_8859-8:1988 iso-ir-138 hebrew csISOLatinHebrew ISO-8859-8-E ISO_8859-8-E \
        csISO88598E ISO-8859-8-I ISO_8859-8-I csISO88598I", Encoding::Single(&table(0xa0,
        "\u{a0}\0¢£¤¥¦§¨©×«¬\u{ad}®¯°±²³´µ¶·¸¹÷»¼½¾\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\
        ‗אבגדהוזחטיךכלםמןנסעףפץצקרשת\0\0\u{200e}\u{200f}\0"))),
    ("ISO-8859-9 ISO_8859-9 ISO_8859-9:1989 iso-ir-148 latin5 l5 csISOLatin5", Encoding::Single(&table(0xa0,
        "\u{a0}¡¢£¤¥¦§¨©ª«¬\u{ad}®¯°±²³´µ¶·¸¹º»¼½¾¿ÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏĞÑÒÓÔÕÖ×ØÙÚÛÜİŞßàáâãäåæçèéêëìíîïğñòóôõö÷øùúûüışÿ"))),
    ("ISO-8859-10 ISO_8859-10:1992 iso-ir-157 latin6 l6 csISOLatin6", Encoding::Single(&table(0xa0,
        "\u{a0}ĄĒĢĪĨĶ§ĻĐŠŦŽ\u{ad}ŪŊ°ąēģīĩķ·ļđšŧž―ūŋĀÁÂÃÄÅÆĮČÉĘËĖÍÎÏÐŅŌÓÔÕÖŨØŲÚÛÜÝÞßāáâãäåæįčéęëėíîïðņōóôõöũøųúûüýþĸ"))),
    ("ISO-8859-11 TIS-620 csTIS620", Encoding::Single(&table(0xa0,
        "\u{a0}กขฃคฅฆงจฉชซฌญฎฏฐฑฒณดตถทธนบปผฝพฟภมยรฤลฦวศษสหฬอฮฯะ\u{e31}าำ\u{e34}\u{e35}\u{e36}\u{e37}\u{e38}\u{e39}\u{e3a}\
        \0\0\0\0฿เแโใไๅๆ\u{e47}\u{e48}\u{e49}\u{e4a}\u{e4b}\u{e4c}\u{e4d}\u{e4e}๏๐๑๒๓๔๕๖๗๘๙๚๛\0\0\0\0"))),
    ("ISO-8859-13 csISO885913", Encoding::Single(&table(0xa0,
        "\u{a0}”¢£¤„¦§Ø©Ŗ«¬\u{ad}®Æ°±²³“µ¶·ø¹ŗ»¼½¾æĄĮĀĆÄÅĘĒČÉŹĖĢĶĪĻŠŃŅÓŌÕÖ×ŲŁŚŪÜŻŽßąįāćäåęēčéźėģķīļšńņóōõö÷ųłśūüżž’"))),
    ("ISO-8859-14 ISO_8859-14 ISO_8859-14:1998 iso-ir-199 latin8 l8 iso-celtic csISO885914", Encoding::Single(&table(0xa0,
        "\u{a0}Ḃḃ£ĊċḊ§Ẁ©ẂḋỲ\u{ad}®ŸḞḟĠġṀṁ¶ṖẁṗẃṠỳẄẅṡÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏŴÑÒÓÔÕÖṪØÙÚÛÜÝŶßàáâãäåæçèéêëìíîïŵñòóôõöṫøùúûüýŷÿ"))),
    ("ISO-8859-15 ISO_8859-15 Latin-9 csISO885915", Encoding::Single(&table(0xa0,
        "\u{a0}¡¢£€¥Š§š©ª«¬\u{ad}®¯°±²³Žµ¶·ž¹º»ŒœŸ¿ÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏÐÑÒÓÔÕÖ×ØÙÚÛÜÝÞßàáâãäåæçèéêëìíîïðñòóôõö÷øùúûüýþÿ"))),
    ("ISO-8859-16 ISO_8859-16 ISO_8859-16:2001 iso-ir-226 latin10 l10 csISO885916", Encoding::Single(&table(0xa0,
        "\u{a0}ĄąŁ€„Š§š©Ș«Ź\u{ad}źŻ°±ČłŽ”¶·žčș»ŒœŸżÀÁÂĂÄĆÆÇÈÉÊËÌÍÎÏĐŃÒÓÔŐÖŚŰÙÚÛÜĘȚßàáâăäćæçèéêëìíîïđńòóôőöśűùúûüęțÿ"))),
    ("windows-1250 cswindows1250", Encoding::Single(&table(0x80,
        "€\0‚\0„…†‡\0‰Š‹ŚŤŽŹ\0‘’“”•–—\0™š›śťžź\u{a0}ˇ˘Ł¤Ą¦§¨©Ş«¬\u{ad}®Ż°±˛ł´µ¶·¸ąş»Ľ˝ľżŔÁÂĂÄĹĆÇČÉĘËĚÍÎĎĐŃŇÓÔŐÖ×ŘŮÚŰÜÝŢß\
        ŕáâăäĺćçčéęëěíîďđńňóôőö÷řůúűüýţ˙"))),
    ("windows-1251 cswindows1251", Encoding::Single(&table(0x80,
        "ЂЃ‚ѓ„…†‡€‰Љ‹ЊЌЋЏђ‘’“”•–—\0™љ›њќћџ\u{a0}ЎўЈ¤Ґ¦§Ё©Є«¬\u{ad}®Ї°±Ііґµ¶·ё№є»јЅѕїАБВГДЕЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯ\
        абвгдежзийклмнопрстуфхцчшщъыьэюя"))),
    ("windows-1252 cswindows1252", Encoding::Single(&table(0x80,
        "€\0‚ƒ„…†‡ˆ‰Š‹Œ\0Ž\0\0‘’“”•–—˜™š›œ\0žŸ\u{a0}¡¢£¤¥¦§¨©ª«¬\u{ad}®¯°±²³´µ¶·¸¹º»¼½¾¿ÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏÐÑÒÓÔÕÖ×ØÙÚÛÜÝÞß\
        àáâãäåæçèéêëìíîïðñòóôõö÷øùúûüýþÿ"))),
    ("windows-1253 cswindows1253", Encoding::Single(&table(0x80,
        "€\0‚ƒ„…†‡\0‰\0‹\0\0\0\0\0‘’“”•–—\0™\0›\0\0\0\0\u{a0}΅Ά£¤¥¦§¨©\0«¬\u{ad}®―°±²³΄µ¶·ΈΉΊ»Ό½ΎΏΐΑΒΓΔΕΖΗΘΙΚΛΜΝΞΟΠΡ\0ΣΤΥΦΧΨΩΪΫ\
        άέήίΰαβγδεζηθικλμνξοπρςστυφχψωϊϋόύώ\0"))),
    ("windows-1254 cswindows1254", Encoding::Single(&table(0x80,
        "€\0‚ƒ„…†‡ˆ‰Š‹Œ\0\0\0\0‘’“”•–—˜™š›œ\0\0Ÿ\u{a0}¡¢£¤¥¦§¨©ª«¬\u{ad}®¯°±²³´µ¶·¸¹º»¼½¾¿ÀÁÂÃÄÅÆÇÈÉÊËÌÍÎÏĞÑÒÓÔÕÖ×ØÙÚÛÜİŞß\
        àáâãäåæçèéêëìíîïğñòóôõö÷øùúûüışÿ"))),
    ("windows-1255 cswindows1255", Encoding::Single(&table(0x80,
        "€\0‚ƒ„…†‡ˆ‰\0‹\0\0\0\0\0‘’“”•–—˜™\0›\0\0\0\0\u{a0}¡¢£₪¥¦§¨©×«¬\u{ad}®¯°±²³´µ¶·¸¹÷»¼½¾¿\u{5b0}\u{5b1}\u{5b2}\u{5b3}\
        \u{5b4}\u{5b5}\u{5b6}\u{5b7}\u{5b8}\u{5b9}\0\u{5bb}\u{5bc}\u{5bd}־\u{5bf}׀\u{5c1}\u{5c2}׃װױײ׳״\0\0\0\0\0\0\0\
        אבגדהוזחטיךכלםמןנסעףפץצקרשת\0\0\u{200e}\u{200f}\0"))),
    ("windows-1256 cswindows1256", Encoding::Single(&table(0x80,
        "€پ‚ƒ„…†‡ˆ‰ٹ‹Œچژڈگ‘’“”•–—ک™ڑ›œ\u{200c}\u{200d}ں\u{a0}،¢£¤¥¦§¨©ھ«¬\u{ad}®¯°±²³´µ¶·¸¹؛»¼½¾؟ہءآأؤإئابةتثجحخدذرزسشصض×\
        طظعغـفقكàلâمنهوçèéêëىيîï\u{64b}\u{64c}\u{64d}\u{64e}ô\u{64f}\u{650}÷\u{651}ù\u{652}ûü\u{200e}\u{200f}ے"))),
    ("windows-1257 cswindows1257", Encoding::Single(&table(0x80,
        "€\0‚\0„…†‡\0‰\0‹\0¨ˇ¸\0‘’“”•–—\0™\0›\0¯˛\0\u{a0}\0¢£¤\0¦§Ø©Ŗ«¬\u{ad}®Æ°±²³´µ¶·ø¹ŗ»¼½¾æĄĮĀĆÄÅĘĒČÉŹĖĢĶĪĻŠŃŅÓŌÕÖ×ŲŁŚŪÜŻŽß\
        ąįāćäåęēčéźėģķīļšńņóōõö÷ųłśūüżž˙"))),
    ("windows-1258 cswindows1258", Encoding::Single(&table(0x80,
        "€\0‚ƒ„…†‡ˆ‰\0‹Œ\0\0\0\0‘’“”•–—˜™\0›œ\0\0Ÿ\u{a0}¡¢£¤¥¦§¨©ª«¬\u{ad}®¯°±²³´µ¶·¸¹º»¼½¾¿ÀÁÂĂÄÅÆÇÈÉÊË\u{300}ÍÎÏĐÑ\u{309}ÓÔƠÖ×\
        ØÙÚÛÜƯ\u{303}ßàáâăäåæçèéêë\u{301}íîïđñ\u{323}óôơö÷øùúûüư₫ÿ"))),
];
