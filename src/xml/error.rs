use core::fmt;

/// The cause of a refusal. A later release can add a kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorKind {
    /// The grammar of XML 1.0 does not allow the byte at the offset there. A second root element,
    /// text outside the root, and `]]>` in text are examples.
    Syntax,
    /// The input or an entity ends before the current construct ends.
    End,
    /// The bytes from the offset are not UTF-8. The offset is the `valid_up_to` of
    /// [`core::str::from_utf8`].
    Utf8,
    /// The character at the offset, or the character that the reference at the offset names, is
    /// outside the `Char` production of XML 1.0: a control character other than tab, line feed, and
    /// carriage return, or U+FFFE or U+FFFF.
    Character,
    /// No name of XML 1.0 starts at the offset, or Namespaces in XML 1.0 refuses the colon at the offset. Such a colon is
    /// the first or the last character of a name, a second colon, a colon before a character that cannot start a name,
    /// or a colon in an instruction target. The writer gives the offset of the whole name.
    Name,
    /// The end tag at the offset does not name the open element.
    EndTag,
    /// The attribute at the offset has the name of an earlier attribute of its tag. Or it has the namespace and the
    /// local part of an earlier attribute, with another prefix.
    Duplicate,
    /// The name at the offset has a prefix that no namespace declaration in scope binds, or an element name has the
    /// prefix `xmlns`.
    Prefix,
    /// The namespace declaration at the offset breaks a rule of Namespaces in XML 1.0. It declares the prefix `xmlns`,
    /// binds `xml` to another URI, or binds another prefix or the default namespace to the URI of `xml` or `xmlns`. Or
    /// it gives a prefix an empty URI.
    Binding,
    /// An undeclared, unparsed, or forbidden entity, or a bad declaration of a predefined entity.
    Entity,
    /// The entity at the reference contains a reference to itself, directly or through other entities.
    Recursive,
    /// The reference needs external data, and no [`External`](super::External) callback gives it.
    External,
    /// The XML declaration names, at the offset, an encoding that the reader does not read, or one that contradicts
    /// the byte-order mark or the byte form of the input. A document in UTF-16 without a byte-order mark gives it at
    /// offset 0 when its declaration names no encoding.
    Encoding,
    /// The byte at the offset has no character in the encoding of the document: a byte that a single-byte encoding
    /// does not map, a UTF-16 surrogate without its pair, or the odd last byte of UTF-16.
    Unmapped,
    /// The conversion, a DTD rewrite, or an external entity exceeds the caller buffer or the `u32` offset range.
    Buffer,
    /// The buffer of a [`Session`](super::Session) is too short. The offset is the length of the buffer to lend. After
    /// [`Session::grow`](super::Session::grow) the session continues, so this refusal is not final.
    Token,
    /// The input exceeds one of the [limits](super::Limits). For expansion, the offset identifies
    /// the outer reference or the tag that needs a default.
    Limit(Limit),
    /// No scratch slot remains for a declaration, group, entity, element, or attribute. Lend more [`super::Slot`]s.
    Scratch,
    /// The buffer of a decode is too short. The offset is the length of the decoded text, and the
    /// recovery is a buffer of that length.
    Output,
    /// The element at the offset holds an element, and the call reads its text. For
    /// [`Element::text_secret`](super::Element::text_secret), the offset is that of any other content. The writer: the
    /// content does not belong at its place, for example text outside the root or a second root.
    Type,
    /// [`Element::text_secret`](super::Element::text_secret) reads the element at the offset in a reader of
    /// [`read`](super::read). Read the document with [`read_secret`](super::read_secret).
    PublicReader,
    /// The writer: the output has no room for the next bytes and the end tags of the open elements.
    /// The offset is the written length before the failed write. A [`WriteSession`](super::WriteSession) can continue
    /// after this refusal.
    Full,
}

/// The limit of [`Limits`](super::Limits) that the input passes. A later release can add a limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Limit {
    /// [`Limits::input_bytes_max`](super::Limits::input_bytes_max).
    InputBytes,
    /// [`Limits::depth_max`](super::Limits::depth_max).
    Depth,
    /// [`Limits::name_bytes_max`](super::Limits::name_bytes_max).
    NameBytes,
    /// [`Limits::attributes_max`](super::Limits::attributes_max).
    Attributes,
    /// [`Limits::text_bytes_max`](super::Limits::text_bytes_max).
    TextBytes,
    /// [`Limits::bindings_max`](super::Limits::bindings_max).
    Bindings,
    /// [`Limits::expansion_bytes_max`](super::Limits::expansion_bytes_max).
    ExpansionBytes,
    /// [`Limits::entity_depth_max`](super::Limits::entity_depth_max).
    EntityDepth,
}

/// A refusal: its cause and the offset of the cause in the input. It holds no byte of the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Error {
    kind: ErrorKind,
    offset: usize,
}

impl Error {
    /// The refusal of `kind` at `offset`. A decoder that refuses a valid document, for example one
    /// that lacks an element that its type needs, gives its own refusal with it.
    #[must_use]
    pub const fn new(kind: ErrorKind, offset: usize) -> Self {
        Self { kind, offset }
    }

    /// The cause.
    #[must_use]
    pub const fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The byte offset in the input. For the writer, the output bytes before the refused name, character, or write.
    /// For [`ErrorKind::Output`] and [`ErrorKind::Token`], the length of the buffer to lend.
    #[must_use]
    pub const fn offset(&self) -> usize {
        self.offset
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "XML {:?} at byte {}", self.kind, self.offset)
    }
}

impl core::error::Error for Error {}
