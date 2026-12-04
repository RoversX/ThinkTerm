//! The SSH wire format's pieces (RFC 4251 §5): what keys, signatures and
//! agent messages are made of.

use anyhow::{bail, Context, Result};

/// Reads SSH wire values off the front of a buffer.
pub(crate) struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { rest: bytes }
    }

    pub fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }

    pub fn u8(&mut self) -> Result<u8> {
        let (&first, rest) = self.rest.split_first().context("truncated: a byte")?;
        self.rest = rest;
        Ok(first)
    }

    pub fn u32(&mut self) -> Result<u32> {
        if self.rest.len() < 4 {
            bail!("truncated: a 32-bit number");
        }
        let (four, rest) = self.rest.split_at(4);
        self.rest = rest;
        Ok(u32::from_be_bytes([four[0], four[1], four[2], four[3]]))
    }

    pub fn bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        if self.rest.len() < len {
            bail!("truncated: {len} bytes");
        }
        let (value, rest) = self.rest.split_at(len);
        self.rest = rest;
        Ok(value)
    }

    pub fn string(&mut self) -> Result<&'a [u8]> {
        let len = self.u32()? as usize;
        self.bytes(len)
    }

    pub fn text(&mut self) -> Result<&'a str> {
        std::str::from_utf8(self.string()?).context("not UTF-8")
    }
}

/// Builds SSH wire values.
#[derive(Default)]
pub(crate) struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn u8(&mut self, value: u8) -> &mut Self {
        self.bytes.push(value);
        self
    }

    pub fn u32(&mut self, value: u32) -> &mut Self {
        self.bytes.extend_from_slice(&value.to_be_bytes());
        self
    }

    pub fn raw(&mut self, value: &[u8]) -> &mut Self {
        self.bytes.extend_from_slice(value);
        self
    }

    pub fn string(&mut self, value: impl AsRef<[u8]>) -> &mut Self {
        let value = value.as_ref();
        self.u32(value.len() as u32);
        self.bytes.extend_from_slice(value);
        self
    }

    /// `value`, a non-negative big-endian number, as an mpint: no leading
    /// zeros, and one zero byte ahead of a first byte with its top bit set.
    pub fn mpint(&mut self, value: &[u8]) -> &mut Self {
        let start = value.iter().position(|&b| b != 0).unwrap_or(value.len());
        let digits = &value[start..];
        if digits.first().is_some_and(|&b| b & 0x80 != 0) {
            self.u32(digits.len() as u32 + 1);
            self.bytes.push(0);
        } else {
            self.u32(digits.len() as u32);
        }
        self.bytes.extend_from_slice(digits);
        self
    }

    pub fn finish(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_and_numbers_round_trip() {
        let bytes = Writer::new()
            .u8(7)
            .u32(0x01020304)
            .string("ssh:")
            .string([1u8, 2, 3])
            .finish();
        let mut reader = Reader::new(&bytes);
        assert_eq!(reader.u8().unwrap(), 7);
        assert_eq!(reader.u32().unwrap(), 0x01020304);
        assert_eq!(reader.text().unwrap(), "ssh:");
        assert_eq!(reader.string().unwrap(), [1, 2, 3]);
        assert!(reader.is_empty());
        assert!(reader.u8().is_err());
    }

    #[test]
    fn mpints_drop_leading_zeros_and_keep_the_sign_bit_clear() {
        assert_eq!(
            Writer::new().mpint(&[0, 0, 0x7f]).finish(),
            [0, 0, 0, 1, 0x7f]
        );
        assert_eq!(
            Writer::new().mpint(&[0x80, 1]).finish(),
            [0, 0, 0, 3, 0, 0x80, 1]
        );
        assert_eq!(Writer::new().mpint(&[0, 0]).finish(), [0, 0, 0, 0]);
    }

    #[test]
    fn a_string_longer_than_what_is_left_is_refused() {
        let mut reader = Reader::new(&[0, 0, 0, 9, 1, 2]);
        assert!(reader.string().is_err());
    }
}
