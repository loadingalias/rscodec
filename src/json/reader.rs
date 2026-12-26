#[cfg(test)]
pub(super) mod tests;

#[cfg(feature = "base64")]
use crate::cpu::Timing;

use super::{
    Backend, Error, ErrorKind, Limit, Limits, Profile,
    cursor::Cursor,
    number::{self, Number},
    scratch::{self, Container, Frame, Key, Slot},
    string::{self, Str},
};

pub(super) const LINEAR_KEYS_MAX: u32 = 16;

/// A token of the input, which [`visit`](super::visit) and [`Tokens`] give. Each borrows the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token<'a> {
    /// `{`.
    ObjectStart,
    /// `}`.
    ObjectEnd,
    /// `[`.
    ArrayStart,
    /// `]`.
    ArrayEnd,
    /// An object key. The reader has consumed its colon.
    Key(Str<'a>),
    /// A string value.
    Str(Str<'a>),
    /// A number.
    Number(Number<'a>),
    /// `true` or `false`.
    Bool(bool),
    /// `null`.
    Null,
}

/// The type of a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// An object.
    Object,
    /// An array.
    Array,
    /// A string.
    String,
    /// A number.
    Number,
    /// `true` or `false`.
    Bool,
    /// `null`.
    Null,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Value,
    First,
    Key,
    After,
    Done,
    Failed(Error),
}

#[derive(Clone, Copy, Debug)]
enum Item {
    Value(usize, Kind),
    Key(usize),
    Close(usize),
    End,
}

/// The tokens of one document, one for each call. It owns its slots, so a struct can hold it between calls.
///
/// The slots are an array, a vector, or a borrowed slice, and [`Slot`] gives their count. Use the tokens only after the
/// end of the document, because a late error can invalidate them.
///
/// ```
/// use rscodec::json::{Limits, Profile, Slot, Token, Tokens};
///
/// let limits = Limits {
///     input_bytes_max: 64, depth_max: 2, string_bytes_max: 8,
///     members_max: 4, elements_max: 4, number_digits_max: 8,
/// };
/// let mut tokens = Tokens::new(b"[true, 12]", &limits, Profile::RepeatedKeys, [Slot::EMPTY; 2])?;
/// assert_eq!(tokens.next()?, Some((0, Token::ArrayStart)));
/// assert_eq!(tokens.next()?, Some((1, Token::Bool(true))));
/// let Some((7, Token::Number(number))) = tokens.next()? else { panic!() };
/// assert_eq!(number.as_str(), "12");
/// assert_eq!(tokens.next()?, Some((9, Token::ArrayEnd)));
/// assert_eq!(tokens.next()?, None);
/// # Ok::<(), rscodec::json::Error>(())
/// ```
#[derive(Debug)]
pub struct Tokens<'a, S> {
    cursor: Cursor<'a>,
    slots: S,
    top: usize,
    frame: Frame,
    depth: u16,
    state: State,
    profile: Profile,
    limits: Limits,
    /// The class of the classifier: only a secret reader reads a secret string.
    #[cfg(feature = "base64")]
    timing: Timing,
}

/// The tokens of a document over the slots that the caller lends.
type Lent<'a, 's> = Tokens<'a, &'s mut [Slot]>;

/// The reader of one document, which [`read`](super::read) lends to its closure.
///
/// [`Reader::value`] gives the next value, to read it with a type. The walk checks each rule of the
/// profile on each byte that it passes, and each limit. After an error, each call gives that error.
#[derive(Debug)]
pub struct Reader<'a, 's>(pub(super) Lent<'a, 's>);

impl<'a, 's> Reader<'a, 's> {
    /// The next value, to read once with a type.
    #[inline(always)]
    pub fn value(&mut self) -> Value<'_, 'a, 's> {
        Value(&mut self.0)
    }
}

#[inline(always)]
#[expect(
    clippy::cast_possible_truncation,
    reason = "each offset, length, and slot index is at most u32::MAX"
)]
pub(super) const fn index(value: usize) -> u32 {
    value as u32
}

#[cold]
pub(super) fn unexpected(input: &[u8], at: usize) -> Error {
    let Some(&byte) = input.get(at) else {
        return Error::new(ErrorKind::End, input.len());
    };
    let window = &input[at..input.len().min(at + 4)];
    let invalid = byte >= 0x80 && core::str::from_utf8(window).is_err_and(|error| error.valid_up_to() == 0);
    Error::new(if invalid { ErrorKind::Utf8 } else { ErrorKind::Syntax }, at)
}

macro_rules! refuse {
    ($reader:ident, $error:expr) => {
        return Err($reader.fail($error))
    };
}

macro_rules! input {
    ($reader:ident, $result:expr) => {
        match $result {
            Ok(value) => value,
            Err(error) => refuse!($reader, error),
        }
    };
}

macro_rules! peek {
    ($reader:ident) => {
        match $reader.cursor.peek() {
            Ok(Some(at)) => at,
            Ok(None) => refuse!($reader, Error::new(ErrorKind::End, $reader.cursor.input().len())),
            Err(invalid) => refuse!($reader, Error::new(ErrorKind::Utf8, invalid.offset)),
        }
    };
}

impl<'a, S: AsMut<[Slot]>> Tokens<'a, S> {
    /// Starts a document.
    ///
    /// # Errors
    ///
    /// [`Limit::InputBytes`] for an oversized input.
    #[inline]
    pub fn new(input: &'a [u8], limits: &Limits, profile: Profile, slots: S) -> Result<Self, Error> {
        let input_bytes_max = limits.input_bytes_max as usize;
        if input.len() > input_bytes_max {
            return Err(Error::new(ErrorKind::Limit(Limit::InputBytes), input_bytes_max));
        }
        Ok(Self::start(input, Backend::chosen(), *limits, profile, slots))
    }

    /// The offset of the next token, and the token. `None` after the end of the document.
    ///
    /// # Errors
    ///
    /// The refusal of the input. Each later call gives the same error.
    #[inline]
    #[expect(
        clippy::should_implement_trait,
        reason = "a refusal ends the walk, which an `Iterator` of results cannot express"
    )]
    pub fn next(&mut self) -> Result<Option<(usize, Token<'a>)>, Error> {
        self.token()
    }

    /// Starts a document whose length the caller checked. Each open container and each key takes a byte of the input,
    /// so the index of a slot fits a `u32`.
    #[inline(always)]
    pub(super) fn start(input: &'a [u8], backend: Backend, limits: Limits, profile: Profile, slots: S) -> Self {
        Self {
            cursor: Cursor::new(input, backend),
            #[cfg(feature = "base64")]
            timing: backend.1,
            slots,
            top: 0,
            frame: Frame::ROOT,
            depth: 0,
            state: State::Value,
            profile,
            limits,
        }
    }

    #[inline(always)]
    fn token(&mut self) -> Result<Option<(usize, Token<'a>)>, Error> {
        let (at, token) = match self.item()? {
            Item::Value(at, kind) => (at, self.take(at, kind)),
            Item::Key(at) => (at, self.key(at).map(Token::Key)),
            Item::Close(at) => (at, self.close()),
            Item::End => return Ok(None),
        };
        self.check(token).map(|token| Some((at, token)))
    }

    #[inline(always)]
    pub(super) fn visit(&mut self, emit: impl FnMut(Token<'a>) -> Result<(), Error>) -> Result<(), Error> {
        self.run::<false>(emit)
    }

    // Duplicating the token loop slowed typed decoders by 2–15%.
    #[inline(always)]
    pub(super) fn finish(&mut self) -> Result<(), Error> {
        while self.token()?.is_some() {}
        Ok(())
    }

    #[inline(always)]
    fn run<const NUMBER_RUN: bool>(
        &mut self,
        mut emit: impl FnMut(Token<'a>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let input = self.cursor.input();
        'value: loop {
            let at = peek!(self);
            match input[at] {
                b'"' => {
                    input!(self, self.element(at));
                    emit(Token::Str(input!(self, self.string(at))))?;
                }
                b'-' | b'0'..=b'9' if NUMBER_RUN => {
                    let mut at = at;
                    loop {
                        input!(self, self.element(at));
                        let number = input!(self, self.number(at));
                        let end = at + number.as_str().len();
                        emit(Token::Number(number))?;
                        if self.frame.container != Container::Array {
                            break;
                        }
                        match self.number_run(end, &mut emit)? {
                            Run::Number(next) => at = next,
                            Run::After => break,
                            Run::Value => continue 'value,
                        }
                    }
                }
                b'-' | b'0'..=b'9' => {
                    input!(self, self.element(at));
                    emit(Token::Number(input!(self, self.number(at))))?;
                }
                b't' | b'f' => {
                    input!(self, self.element(at));
                    emit(Token::Bool(input!(self, self.literal(at))))?;
                }
                b'n' => {
                    input!(self, self.element(at));
                    input!(self, self.literal(at));
                    emit(Token::Null)?;
                }
                b'[' => {
                    input!(self, self.element(at));
                    input!(self, self.open(at, Container::Array));
                    emit(Token::ArrayStart)?;
                    let first = peek!(self);
                    if input[first] != b']' {
                        continue 'value;
                    }
                    emit(input!(self, self.close()))?;
                }
                b'{' => {
                    input!(self, self.element(at));
                    input!(self, self.open(at, Container::Object));
                    emit(Token::ObjectStart)?;
                    let first = peek!(self);
                    match input[first] {
                        b'}' => emit(input!(self, self.close()))?,
                        b'"' => {
                            emit(Token::Key(input!(self, self.key(first))))?;
                            continue 'value;
                        }
                        _ => refuse!(self, unexpected(input, first)),
                    }
                }
                _ => refuse!(self, unexpected(input, at)),
            }
            loop {
                let at = match self.cursor.peek() {
                    Ok(Some(at)) => at,
                    Ok(None) if self.frame.container == Container::Root => {
                        self.state = State::Done;
                        return Ok(());
                    }
                    Ok(None) => refuse!(self, Error::new(ErrorKind::End, input.len())),
                    Err(invalid) => refuse!(self, Error::new(ErrorKind::Utf8, invalid.offset)),
                };
                match (self.frame.container, input[at]) {
                    (Container::Array, b',') => {
                        self.cursor.take();
                        continue 'value;
                    }
                    (Container::Object, b',') => {
                        self.cursor.take();
                        let at = peek!(self);
                        if input[at] != b'"' {
                            refuse!(self, unexpected(input, at));
                        }
                        emit(Token::Key(input!(self, self.key(at))))?;
                        continue 'value;
                    }
                    (Container::Array, b']') | (Container::Object, b'}') => emit(input!(self, self.close()))?,
                    _ => refuse!(self, unexpected(input, at)),
                }
            }
        }
    }

    #[inline(always)]
    fn fail(&mut self, error: Error) -> Error {
        if let State::Failed(first) = self.state {
            return first;
        }
        let error = earlier_duplicate(self.slots.as_mut(), self.frame, self.top, self.cursor.input(), error);
        self.state = State::Failed(error);
        error
    }

    #[inline(always)]
    fn check<T>(&mut self, result: Result<T, Error>) -> Result<T, Error> {
        match result {
            Ok(value) => Ok(value),
            Err(error) => Err(self.fail(error)),
        }
    }

    #[inline(always)]
    fn number_run(
        &mut self,
        mut end: usize,
        emit: &mut impl FnMut(Token<'a>) -> Result<(), Error>,
    ) -> Result<Run, Error> {
        let input = self.cursor.input();
        loop {
            if self.frame.container != Container::Array {
                self.cursor.resume(end);
                return Ok(Run::After);
            }
            let mut value = match input.get(end) {
                Some(b',') => end + 1,
                Some(b']') => {
                    emit(input!(self, self.close()))?;
                    end += 1;
                    continue;
                }
                _ => {
                    self.cursor.resume(end);
                    return Ok(Run::After);
                }
            };
            let mut opened = false;
            loop {
                match input.get(value) {
                    Some(b'-' | b'0'..=b'9') => return Ok(Run::Number(value)),
                    Some(b'[') => {
                        input!(self, self.element(value));
                        input!(self, self.open(value, Container::Array));
                        emit(Token::ArrayStart)?;
                        value += 1;
                        opened = true;
                    }
                    Some(b']') if opened => {
                        end = value;
                        break;
                    }
                    _ => {
                        self.cursor.resume(value);
                        if opened && input[peek!(self)] == b']' {
                            emit(input!(self, self.close()))?;
                            return Ok(Run::After);
                        }
                        return Ok(Run::Value);
                    }
                }
            }
        }
    }

    #[inline(always)]
    fn item(&mut self) -> Result<Item, Error> {
        let Some(at) = self.peek()? else {
            return self.end();
        };
        let input = self.cursor.input();
        let byte = input[at];
        let container = self.frame.container;
        let item = match self.state {
            State::Value => kind(byte).map(|kind| Item::Value(at, kind)),
            State::First => match (container, byte) {
                (Container::Array, b']') | (Container::Object, b'}') => Some(Item::Close(at)),
                (Container::Object, b'"') => Some(Item::Key(at)),
                (Container::Object | Container::Root, _) => None,
                (Container::Array, _) => kind(byte).map(|kind| Item::Value(at, kind)),
            },
            State::Key => (byte == b'"').then_some(Item::Key(at)),
            State::After => match (container, byte) {
                (Container::Object, b',') => {
                    self.cursor.take();
                    self.state = State::Key;
                    let Some(at) = self.peek()? else {
                        return self.end();
                    };
                    return if input[at] == b'"' {
                        Ok(Item::Key(at))
                    } else {
                        Err(self.fail(unexpected(input, at)))
                    };
                }
                (Container::Array, b',') => {
                    self.cursor.take();
                    self.state = State::Value;
                    let Some(at) = self.peek()? else {
                        return self.end();
                    };
                    return match kind(input[at]) {
                        Some(kind) => Ok(Item::Value(at, kind)),
                        None => Err(self.fail(unexpected(input, at))),
                    };
                }
                (Container::Array, b']') | (Container::Object, b'}') => Some(Item::Close(at)),
                _ => None,
            },
            State::Done => Some(Item::End),
            State::Failed(error) => return Err(error),
        };
        match item {
            Some(item) => Ok(item),
            None => Err(self.fail(unexpected(input, at))),
        }
    }

    #[inline(always)]
    fn peek(&mut self) -> Result<Option<usize>, Error> {
        match self.cursor.peek() {
            Ok(at) => Ok(at),
            Err(invalid) => Err(self.fail(Error::new(ErrorKind::Utf8, invalid.offset))),
        }
    }

    #[inline(always)]
    fn end(&mut self) -> Result<Item, Error> {
        match self.state {
            State::Failed(error) => Err(error),
            State::Done => Ok(Item::End),
            State::After if self.frame.container == Container::Root => {
                self.state = State::Done;
                Ok(Item::End)
            }
            _ => Err(self.fail(Error::new(ErrorKind::End, self.cursor.input().len()))),
        }
    }

    #[inline(always)]
    fn next_value(&mut self) -> Result<(usize, Kind), Error> {
        match self.item()? {
            Item::Value(at, kind) => Ok((at, kind)),
            Item::Key(at) | Item::Close(at) => Err(Error::new(ErrorKind::Type, at)),
            Item::End => Err(Error::new(ErrorKind::Type, self.cursor.input().len())),
        }
    }

    #[inline(always)]
    fn expect(&mut self, expected: Kind) -> Result<usize, Error> {
        if self.state == State::Value
            && let Some(at) = self.peek()?
            && kind(self.cursor.input()[at]) == Some(expected)
        {
            return Ok(at);
        }
        match self.next_value()? {
            (at, found) if found == expected => Ok(at),
            (at, _) => Err(Error::new(ErrorKind::Type, at)),
        }
    }

    #[inline(always)]
    fn element(&mut self, at: usize) -> Result<(), Error> {
        if self.frame.container == Container::Array {
            if self.frame.count >= self.limits.elements_max {
                return Err(Error::new(ErrorKind::Limit(Limit::Elements), at));
            }
            self.frame.count += 1;
        }
        Ok(())
    }

    #[inline(always)]
    fn take(&mut self, at: usize, kind: Kind) -> Result<Token<'a>, Error> {
        self.element(at)?;
        let token = match kind {
            Kind::Object => {
                self.open(at, Container::Object)?;
                return Ok(Token::ObjectStart);
            }
            Kind::Array => {
                self.open(at, Container::Array)?;
                return Ok(Token::ArrayStart);
            }
            Kind::String => Token::Str(self.string(at)?),
            Kind::Number => Token::Number(self.number(at)?),
            Kind::Bool => Token::Bool(self.literal(at)?),
            Kind::Null => {
                self.literal(at)?;
                Token::Null
            }
        };
        self.state = State::After;
        Ok(token)
    }

    #[inline(always)]
    fn open(&mut self, at: usize, container: Container) -> Result<(), Error> {
        if self.depth >= self.limits.depth_max {
            return Err(Error::new(ErrorKind::Limit(Limit::Depth), at));
        }
        let Some(slot) = self.slots.as_mut().get_mut(self.top) else {
            return Err(Error::new(ErrorKind::Scratch, at));
        };
        *slot = self.frame.save();
        self.top += 1;
        self.depth += 1;
        self.frame = Frame {
            container,
            count: 0,
            base: index(self.top),
            keys: 0,
        };
        self.state = State::First;
        self.cursor.take();
        Ok(())
    }

    #[inline(always)]
    fn close(&mut self) -> Result<Token<'a>, Error> {
        // Pop before the destructive duplicate check. On error, only ancestors still need a check.
        let frame = self.frame;
        let slots = self.slots.as_mut();
        let base = frame.base as usize;
        let top = self.top;
        self.top = base - 1;
        self.frame = Frame::load(slots[self.top]);
        self.depth -= 1;
        let token = if frame.container == Container::Object {
            if frame.count > LINEAR_KEYS_MAX
                && let Some(duplicate) = scratch::first_duplicate(&mut slots[base..top], self.cursor.input())
            {
                return Err(Error::new(ErrorKind::Duplicate, duplicate));
            }
            Token::ObjectEnd
        } else {
            Token::ArrayEnd
        };
        self.state = State::After;
        self.cursor.take();
        Ok(token)
    }

    #[inline(always)]
    fn key(&mut self, at: usize) -> Result<Str<'a>, Error> {
        if self.frame.count >= self.limits.members_max {
            return Err(Error::new(ErrorKind::Limit(Limit::Members), at));
        }
        let unique = self.profile != Profile::RepeatedKeys;
        if unique && self.top >= self.slots.as_mut().len() {
            return Err(Error::new(ErrorKind::Scratch, at));
        }
        let key = self.string(at)?;
        self.frame.count += 1;
        let input = self.cursor.input();
        if unique {
            let new = Key::new(index(at), key);
            self.slots.as_mut()[self.top] = new.save();
            if self.frame.count <= LINEAR_KEYS_MAX {
                let bit = new.bit();
                let keys = self.frame.keys;
                self.frame.keys |= bit;
                let base = self.frame.base as usize;
                if keys & bit != 0 && new.in_keys(&self.slots.as_mut()[base..self.top], input) {
                    return Err(Error::new(ErrorKind::Duplicate, at));
                }
            }
            self.top += 1;
        }
        match self.cursor.next() {
            Ok(Some(colon)) if input[colon] == b':' => {}
            Ok(Some(other)) => return Err(unexpected(input, other)),
            Ok(None) => return Err(Error::new(ErrorKind::End, input.len())),
            Err(invalid) => return Err(Error::new(ErrorKind::Utf8, invalid.offset)),
        }
        self.state = State::Value;
        Ok(key)
    }

    #[inline(always)]
    fn string(&mut self, open: usize) -> Result<Str<'a>, Error> {
        self.cursor.take();
        let input = self.cursor.input();
        let start = open + 1;
        let max = self.limits.string_bytes_max as usize;
        let ijson = self.profile == Profile::IJson;
        if let Ok(Some(at)) = self.cursor.peek()
            && input[at] == b'"'
            && at - start <= max
            && (!ijson || string::first_noncharacter(&input[start..at]).is_none())
        {
            self.cursor.take();
            return Ok(Str::new(text(input, start, at), at - start));
        }
        let (cursor, string) = escaped(self.cursor, start, start.saturating_add(max), ijson);
        self.cursor = cursor;
        string
    }

    /// The base64url string from `open` into `out` with the secret kernels. Only the end of the
    /// string, its length, and a refusal depend on its bytes.
    #[cfg(feature = "base64")]
    fn base64url_secret<'o>(
        &mut self,
        open: usize,
        dit: &crate::Dit,
        out: &'o mut [u8],
    ) -> Result<&'o mut [u8], Error> {
        use crate::base64::{self, Profile};

        self.cursor.take();
        let input = self.cursor.input();
        let start = open + 1;
        let limit = start.saturating_add(self.limits.string_bytes_max as usize);
        let past = |error: Error| {
            if error.offset() > limit {
                Error::new(ErrorKind::Limit(Limit::StringBytes), limit)
            } else {
                error
            }
        };
        let (end, stop) = match self.cursor.peek() {
            Ok(Some(at)) if input[at] == b'"' => (at, None),
            Ok(Some(at)) => (at, Some(Error::new(ErrorKind::Encoding, at))),
            Ok(None) => (input.len(), Some(Error::new(ErrorKind::End, input.len()))),
            Err(invalid) => (invalid.offset, Some(Error::new(ErrorKind::Utf8, invalid.offset))),
        };
        if let Some(stop) = stop {
            let first = start + Profile::Url.first_invalid(&input[start..end]);
            let error = if first < end {
                Error::new(ErrorKind::Encoding, first)
            } else {
                stop
            };
            return Err(past(error));
        }
        if end > limit {
            return Err(Error::new(ErrorKind::Limit(Limit::StringBytes), limit));
        }
        let bytes = Profile::Url
            .decode_secret(dit, &input[start..end], out)
            .map_err(|error| match error.kind() {
                base64::ErrorKind::Output => Error::new(ErrorKind::Output, error.offset()),
                _ => Error::new(ErrorKind::Encoding, start + error.offset()),
            })?;
        self.cursor.take();
        Ok(bytes)
    }

    #[inline(always)]
    fn number(&mut self, at: usize) -> Result<Number<'a>, Error> {
        self.cursor.take();
        let input = self.cursor.input();
        let number = number::scan(input, at, self.limits.number_digits_max)?;
        if self.profile == Profile::IJson && !number::binary64_holds(&number) {
            return Err(Error::new(ErrorKind::Number, at));
        }
        Ok(number)
    }

    #[inline(always)]
    fn literal(&mut self, at: usize) -> Result<bool, Error> {
        self.cursor.take();
        let input = self.cursor.input();
        let word = input.get(at..).and_then(<[u8]>::first_chunk::<4>);
        let (end, value) = match word {
            Some(b"true") => (at + 4, true),
            Some(b"null") => (at + 4, false),
            Some(b"fals") if input.get(at + 4) == Some(&b'e') => (at + 5, false),
            _ => return Err(literal_error(input, at)),
        };
        match input.get(end) {
            None | Some(b' ' | b'\t' | b'\n' | b'\r' | b',' | b':' | b'[' | b']' | b'{' | b'}' | b'"') => Ok(value),
            Some(_) => Err(unexpected(input, end)),
        }
    }
}

const NUMBER_RUN_BYTES_MIN: usize = 4096;

#[inline(always)]
pub(super) fn numbers_dense(input: &[u8]) -> bool {
    input.len() >= NUMBER_RUN_BYTES_MIN
        && input[input.len() / 2..][..64].iter().all(|byte| {
            matches!(
                byte,
                b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E' | b',' | b'[' | b']'
            )
        })
}

// Inlining the number loop slowed other documents by 2–9% on the Xeon.
#[inline(never)]
pub(super) fn visit_numbers<'a>(
    input: &'a [u8],
    backend: Backend,
    limits: Limits,
    profile: Profile,
    scratch: &mut [Slot],
    emit: impl FnMut(Token<'a>) -> Result<(), Error>,
) -> Result<(), Error> {
    Tokens::start(input, backend, limits, profile, scratch).run::<true>(emit)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Run {
    Number(usize),
    After,
    Value,
}

#[cold]
fn literal_error(input: &[u8], at: usize) -> Error {
    let text: &[u8] = match input[at] {
        b't' => b"true",
        b'f' => b"false",
        _ => b"null",
    };
    let rest = &input[at..];
    let mismatch = text.iter().zip(rest).position(|(expected, byte)| expected != byte);
    unexpected(
        input,
        mismatch.map_or_else(|| (at + text.len()).min(input.len()), |index| at + index),
    )
}

#[inline(never)]
fn escaped(mut cursor: Cursor<'_>, start: usize, limit: usize, ijson: bool) -> (Cursor<'_>, Result<Str<'_>, Error>) {
    let string = escaped_string(&mut cursor, start, limit, ijson);
    (cursor, string)
}

#[inline(always)]
fn escaped_string<'a>(cursor: &mut Cursor<'a>, start: usize, limit: usize, ijson: bool) -> Result<Str<'a>, Error> {
    let input = cursor.input();
    let past = |error: Error| {
        if error.offset() > limit {
            Error::new(ErrorKind::Limit(Limit::StringBytes), limit)
        } else {
            error
        }
    };
    let mut shrink = 0;
    let mut from = start;
    let mut high: Option<(usize, u32)> = None;
    loop {
        let (at, end) = match cursor.next() {
            Ok(Some(at)) => (at, None),
            Ok(None) => (input.len(), Some(Error::new(ErrorKind::End, input.len()))),
            Err(invalid) => (invalid.offset, Some(Error::new(ErrorKind::Utf8, invalid.offset))),
        };
        if let Some((surrogate, _)) = high
            && (at != surrogate + 6 || end.is_some() || input[at] != b'\\')
        {
            return Err(past(Error::new(ErrorKind::Surrogate, surrogate)));
        }
        if ijson && let Some(offset) = string::first_noncharacter(&input[from..at]) {
            return Err(past(Error::new(ErrorKind::Noncharacter, from + offset)));
        }
        if let Some(end) = end {
            return Err(past(end));
        }
        let byte = input[at];
        if at > limit || at == limit && byte == b'\\' {
            return Err(Error::new(ErrorKind::Limit(Limit::StringBytes), limit));
        }
        match byte {
            b'"' => return Ok(Str::new(text(input, start, at), at - start - shrink)),
            b'\\' => {}
            _ => return Err(Error::new(ErrorKind::Syntax, at)),
        }
        let escape = at;
        match input.get(escape + 1) {
            Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') if high.is_none() => {
                shrink += 1;
                from = escape + 2;
            }
            // `\u00` and two hex digits, the common escape of a control byte: a value under U+0100
            // is no surrogate and no noncharacter. A byte that is not a hex digit takes the path
            // below, which gives its error.
            Some(b'u')
                if high.is_none()
                    && let Some([b'0', b'0', first, second]) =
                        input.get(escape + 2..).and_then(<[u8]>::first_chunk)
                    && let Ok(value) = string::hex4(&[b'0', b'0', *first, *second]) =>
            {
                shrink += if value < 0x80 { 5 } else { 4 };
                from = escape + 6;
            }
            Some(b'u') => {
                let value = string::hex4(&input[escape + 2..]).map_err(|index| {
                    past(high.map_or_else(
                        || unexpected(input, escape + 2 + index),
                        |(surrogate, _)| Error::new(ErrorKind::Surrogate, surrogate),
                    ))
                })?;
                match (high, value) {
                    (Some((surrogate, first)), 0xdc00..0xe000) => {
                        let value = 0x1_0000 + ((first - 0xd800) << 10) + (value - 0xdc00);
                        if ijson && string::noncharacter(value) {
                            return Err(past(Error::new(ErrorKind::Noncharacter, surrogate)));
                        }
                        high = None;
                        shrink += 8;
                    }
                    (Some((surrogate, _)), _) => {
                        return Err(past(Error::new(ErrorKind::Surrogate, surrogate)));
                    }
                    (None, 0xdc00..0xe000) => return Err(past(Error::new(ErrorKind::Surrogate, escape))),
                    (None, 0xd800..0xdc00) => high = Some((escape, value)),
                    (None, _) => {
                        if ijson && string::noncharacter(value) {
                            return Err(past(Error::new(ErrorKind::Noncharacter, escape)));
                        }
                        shrink += 6 - string::utf8_len(u64::from(value));
                    }
                }
                from = escape + 6;
            }
            _ => {
                let error = high.map_or_else(
                    || unexpected(input, escape + 1),
                    |(surrogate, _)| Error::new(ErrorKind::Surrogate, surrogate),
                );
                return Err(past(error));
            }
        }
    }
}

#[inline(always)]
#[expect(
    unsafe_code,
    reason = "the cursor checked the UTF-8 of each string, and a number has only ASCII bytes"
)]
pub(super) fn text(input: &[u8], start: usize, end: usize) -> &str {
    let bytes = &input[start..end];
    // SAFETY: each caller passes a string or a number. For a string, the cursor gave the token
    // at `end`, so each byte before it is UTF-8, to the last start of a character. The byte at
    // `end` and the byte before `start` are ASCII quotes, so `bytes` starts and ends at a
    // character. Each byte of a number passed its grammar, which has only ASCII bytes.
    unsafe { core::str::from_utf8_unchecked(bytes) }
}

#[cold]
fn earlier_duplicate(slots: &mut [Slot], mut frame: Frame, mut top: usize, input: &[u8], error: Error) -> Error {
    let mut first = error;
    loop {
        let base = frame.base as usize;
        if frame.container == Container::Object
            && frame.count > LINEAR_KEYS_MAX
            && let Some(duplicate) = scratch::first_duplicate(&mut slots[base..top], input)
            && duplicate < first.offset()
        {
            first = Error::new(ErrorKind::Duplicate, duplicate);
        }
        if frame.container == Container::Root {
            return first;
        }
        top = base - 1;
        frame = Frame::load(slots[top]);
    }
}

#[inline(always)]
const fn kind(byte: u8) -> Option<Kind> {
    Some(match byte {
        b'{' => Kind::Object,
        b'[' => Kind::Array,
        b'"' => Kind::String,
        b'-' | b'0'..=b'9' => Kind::Number,
        b't' | b'f' => Kind::Bool,
        b'n' => Kind::Null,
        _ => return None,
    })
}

macro_rules! scalar {
    ($reader:expr, $kind:expr, $take:ident) => {{
        let reader = $reader;
        let at = reader.expect($kind)?;
        let result = match reader.element(at) {
            Ok(()) => reader.$take(at),
            Err(error) => Err(error),
        };
        if result.is_ok() {
            reader.state = State::After;
        }
        reader.check(result)
    }};
}

/// The next value of a [`Reader`], to read once with a type: the strict walk.
///
/// Each method takes the value. If the value has another type, the method gives
/// [`ErrorKind::Type`] at its offset and takes nothing. [`Value::members`] and [`Value::elements`]
/// open a container, to walk it one item at a time. The walk skips what the loop does not read,
/// with each check of the profile.
#[derive(Debug)]
pub struct Value<'r, 'a, 's>(&'r mut Lent<'a, 's>);

impl<'r, 'a, 's> Value<'r, 'a, 's> {
    /// The type of the value. It takes nothing.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] if no value comes next, or the refusal of the input before the value.
    #[inline(always)]
    pub fn kind(&mut self) -> Result<Kind, Error> {
        self.0.next_value().map(|(_, kind)| kind)
    }

    /// Takes a string.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] if the value is not a string, or the refusal of the input.
    #[inline(always)]
    pub fn str(self) -> Result<Str<'a>, Error> {
        scalar!(self.0, Kind::String, string)
    }

    /// Takes a base64url string and decodes it into `out` with the secret kernels, in a reader of
    /// [`read_secret`](super::read_secret). The document outside the string is public, and so are
    /// the length and the end of the string. Its bytes are secret. The text has no escape and no
    /// padding. After a symbol or trailing-bit error, the method clears the result region of `out`.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] if the value is not a string, [`ErrorKind::PublicReader`] in a reader of
    /// [`read`](super::read), [`ErrorKind::Encoding`] if the string is not base64url text,
    /// [`ErrorKind::Output`] with the decoded length if `out` is shorter, or the refusal of the
    /// input.
    ///
    /// ```
    /// use rscodec::{
    ///     json::{self, Limits, Profile, Slot},
    ///     with_dit,
    /// };
    ///
    /// # fn main() -> Result<(), Box<dyn core::error::Error>> {
    ///     let response = br#"{"type":"webauthn.create","challenge":"Zm9vYmFy"}"#;
    ///     let limits = Limits {
    ///         input_bytes_max: 4096,
    ///         depth_max: 1,
    ///         string_bytes_max: 512,
    ///         members_max: 8,
    ///         elements_max: 0,
    ///         number_digits_max: 0,
    ///     };
    ///     let mut scratch = [Slot::EMPTY; 9];
    ///     let mut challenge = [0; 64];
    ///     let len = with_dit(|dit| {
    ///         json::read_secret(dit, response, &limits, Profile::IJson, &mut scratch, |reader| {
    ///             let mut members = reader.value().members()?;
    ///             let mut len = None;
    ///             while let Some((key, value)) = members.next()? {
    ///                 if key == "challenge" {
    ///                     len = Some(value.base64url_secret(dit, &mut challenge)?.len());
    ///                 } else {
    ///                     value.skip()?;
    ///                 }
    ///             }
    ///             Ok(len)
    ///         })
    ///     })??;
    ///     assert_eq!(len.map(|len| &challenge[..len]), Some(&b"foobar"[..]));
    /// #     Ok(())
    /// # }
    /// ```
    #[cfg(feature = "base64")]
    #[inline]
    pub fn base64url_secret<'o>(self, dit: &crate::Dit, out: &'o mut [u8]) -> Result<&'o mut [u8], Error> {
        let reader = self.0;
        let at = reader.expect(Kind::String)?;
        let result = match reader.element(at) {
            Ok(()) if reader.timing == Timing::Secret => reader.base64url_secret(at, dit, out),
            Ok(()) => Err(Error::new(ErrorKind::PublicReader, at)),
            Err(error) => Err(error),
        };
        if result.is_ok() {
            reader.state = State::After;
        }
        reader.check(result)
    }

    /// Takes a number.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] if the value is not a number, or the refusal of the input.
    #[inline(always)]
    pub fn number(self) -> Result<Number<'a>, Error> {
        scalar!(self.0, Kind::Number, number)
    }

    /// Takes `true` or `false`.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] if the value is not `true` or `false`, or the refusal of the input.
    #[inline(always)]
    pub fn bool(self) -> Result<bool, Error> {
        scalar!(self.0, Kind::Bool, literal)
    }

    /// Takes `null`.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] if the value is not `null`, or the refusal of the input.
    #[inline(always)]
    pub fn null(self) -> Result<(), Error> {
        scalar!(self.0, Kind::Null, literal).map(drop)
    }

    /// Takes the value, of any type, with each check of the profile.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] if no value comes next, or the refusal of the input.
    #[inline(always)]
    pub fn skip(self) -> Result<(), Error> {
        let reader = self.0;
        let depth = reader.depth;
        let (at, kind) = reader.next_value()?;
        let token = reader.take(at, kind);
        reader.check(token)?;
        while reader.depth > depth {
            reader.token()?;
        }
        Ok(())
    }

    /// Takes the `{` of an object, to walk its members with [`Members::next`].
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] if the value is not an object, or the refusal of the input.
    #[inline(always)]
    pub fn members(self) -> Result<Members<'r, 'a, 's>, Error> {
        self.open(Kind::Object).map(|reader| Members(Walk::new(reader)))
    }

    /// Takes the `[` of an array, to walk its elements with [`Elements::next`].
    ///
    /// # Errors
    ///
    /// [`ErrorKind::Type`] if the value is not an array, or the refusal of the input.
    #[inline(always)]
    pub fn elements(self) -> Result<Elements<'r, 'a, 's>, Error> {
        self.open(Kind::Array).map(|reader| Elements(Walk::new(reader)))
    }

    #[inline(always)]
    fn open(self, kind: Kind) -> Result<&'r mut Lent<'a, 's>, Error> {
        let reader = self.0;
        let at = reader.expect(kind)?;
        let token = reader.take(at, kind);
        reader.check(token)?;
        Ok(reader)
    }
}

#[derive(Debug)]
struct Walk<'r, 'a, 's> {
    reader: &'r mut Lent<'a, 's>,
    depth: u16,
}

impl<'a, 's> Walk<'_, 'a, 's> {
    #[inline(always)]
    fn new<'r>(reader: &'r mut Lent<'a, 's>) -> Walk<'r, 'a, 's> {
        let depth = reader.depth;
        Walk { reader, depth }
    }

    #[inline(always)]
    fn next(&mut self) -> Result<Option<(&mut Lent<'a, 's>, Option<Token<'a>>)>, Error> {
        let reader = &mut *self.reader;
        loop {
            if reader.depth < self.depth {
                return Ok(None);
            }
            let item = reader.depth == self.depth && reader.state != State::Value;
            if item && reader.frame.container == Container::Array {
                return Ok(Some((reader, None)));
            }
            let token = reader.token()?;
            if item {
                return Ok(Some((reader, token.map(|(_, token)| token))));
            }
        }
    }
}

/// The members of an object, which [`Value::members`] opens.
#[derive(Debug)]
pub struct Members<'r, 'a, 's>(Walk<'r, 'a, 's>);

impl<'a, 's> Members<'_, 'a, 's> {
    /// The key and the value of the next member, or `None` after the `}`. The value is for this
    /// pass of the loop. The next call skips what the loop did not read of it. The walk refuses a
    /// key that equals an earlier key of the object, after unescape, except with
    /// [`Profile::RepeatedKeys`].
    ///
    /// # Errors
    ///
    /// The refusal of the input, also in what the call skips.
    #[inline(always)]
    #[expect(
        clippy::should_implement_trait,
        reason = "each value borrows the walk until the next call, which `Iterator` cannot express"
    )]
    pub fn next(&mut self) -> Result<Option<(Str<'a>, Value<'_, 'a, 's>)>, Error> {
        Ok(match self.0.next()? {
            Some((reader, Some(Token::Key(key)))) => Some((key, Value(reader))),
            _ => None,
        })
    }
}

/// The elements of an array, which [`Value::elements`] opens.
#[derive(Debug)]
pub struct Elements<'r, 'a, 's>(Walk<'r, 'a, 's>);

impl<'a, 's> Elements<'_, 'a, 's> {
    /// The next element, or `None` after the `]`. The value is for this pass of the loop. The next
    /// call skips what the loop did not read of it.
    ///
    /// # Errors
    ///
    /// The refusal of the input, also in what the call skips.
    #[inline(always)]
    #[expect(
        clippy::should_implement_trait,
        reason = "each value borrows the walk until the next call, which `Iterator` cannot express"
    )]
    pub fn next(&mut self) -> Result<Option<Value<'_, 'a, 's>>, Error> {
        let Some((reader, _)) = self.0.next()? else {
            return Ok(None);
        };
        if let Item::Value(..) = reader.item()? {
            reader.state = State::Value;
            return Ok(Some(Value(reader)));
        }
        let token = reader.close();
        reader.check(token).map(|_| None)
    }
}
