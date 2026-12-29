//! A cursor over map files. Map files are **little-endian**, the opposite of the
//! wire, and strings are newline-terminated (`docs/terrain-format.md`).

use std::fmt;

#[derive(Debug)]
pub enum Error {
    /// The file ended inside a field.
    UnexpectedEnd,
    BadMagic,
    UnsupportedVersion(i32),
    /// A field held a value the format does not allow.
    Invalid(&'static str),
    /// The header did not end with exactly 1,024 bytes of zombie intensity.
    BadTrailer(usize),
    Io(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEnd => write!(formatter, "file ended inside a field"),
            Self::BadMagic => write!(formatter, "bad magic"),
            Self::UnsupportedVersion(version) => write!(formatter, "unsupported version {version}"),
            Self::Invalid(what) => write!(formatter, "invalid {what}"),
            Self::BadTrailer(left) => {
                write!(formatter, "{left} bytes left where 1024 were expected")
            }
            Self::Io(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) struct Reader<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    pub(crate) fn at(data: &'a [u8], position: usize) -> Self {
        Self { data, position }
    }

    pub(crate) fn position(&self) -> usize {
        self.position
    }

    pub(crate) fn seek(&mut self, position: usize) {
        self.position = position;
    }

    pub(crate) fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.position)
    }

    pub(crate) fn bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self
            .position
            .checked_add(count)
            .ok_or(Error::UnexpectedEnd)?;
        let slice = self
            .data
            .get(self.position..end)
            .ok_or(Error::UnexpectedEnd)?;
        self.position = end;
        Ok(slice)
    }

    pub(crate) fn skip(&mut self, count: usize) -> Result<()> {
        self.bytes(count).map(|_| ())
    }

    pub(crate) fn i32(&mut self) -> Result<i32> {
        let bytes = self.bytes(4)?;
        Ok(i32::from_le_bytes(bytes.try_into().expect("4 bytes")))
    }

    /// A non-negative count that must also fit in what is left of the file, so
    /// a corrupt count cannot ask for gigabytes.
    pub(crate) fn count(&mut self, what: &'static str) -> Result<usize> {
        let value = self.i32()?;
        usize::try_from(value)
            .ok()
            .filter(|count| *count <= self.remaining())
            .ok_or(Error::Invalid(what))
    }

    /// Bytes up to a `\n`, with a trailing `\r` dropped and the result trimmed.
    pub(crate) fn line(&mut self) -> Result<String> {
        let rest = self.data.get(self.position..).ok_or(Error::UnexpectedEnd)?;
        let end = rest
            .iter()
            .position(|byte| *byte == b'\n')
            .ok_or(Error::UnexpectedEnd)?;
        let mut line = &rest[..end];
        if line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1];
        }
        self.position += end + 1;
        Ok(String::from_utf8_lossy(line).trim().to_owned())
    }
}
