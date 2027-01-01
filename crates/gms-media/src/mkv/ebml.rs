// SPDX-License-Identifier: AGPL-3.0-or-later

//! Bounded EBML reads (RFC 8794 §§4–7, updated by RFC 9559 §4).

use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
use std::ops::Range;

pub(super) fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, reason)
}

pub(super) struct Element {
    pub id: u32,
    pub offset: u64,
    pub data: Range<u64>,
    pub unknown_size: bool,
}

impl Element {
    pub fn len(&self) -> u64 {
        self.data.end - self.data.start
    }
}

pub(super) struct Reader<'a, R> {
    input: &'a mut R,
    position: u64,
    remaining: u64,
    elements: usize,
    pub max_size_width: u32,
}

impl<'a, R: Read + Seek> Reader<'a, R> {
    pub fn new(input: &'a mut R, budget: u64) -> Self {
        Self::with_limits(input, budget.min(16 * 1024 * 1024), 262_144)
    }

    pub(super) fn with_limits(input: &'a mut R, remaining: u64, elements: usize) -> Self {
        Self {
            input,
            position: 0,
            remaining,
            elements,
            max_size_width: 8,
        }
    }

    pub(super) fn read(&mut self, bytes: &mut [u8]) -> io::Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(bytes.len() as u64)
            .ok_or_else(|| invalid("Matroska read budget exhausted"))?;
        self.input.read_exact(bytes)?;
        self.position += bytes.len() as u64;
        Ok(())
    }

    pub(super) fn vint(&mut self, end: u64, max_width: u32) -> io::Result<(u64, u64)> {
        if self.position >= end {
            return Err(invalid("missing EBML VINT"));
        }
        let mut first = [0];
        self.read(&mut first)?;
        let width = first[0].leading_zeros() + 1;
        if width > max_width || u64::from(width - 1) > end - self.position {
            return Err(invalid("invalid EBML VINT width"));
        }
        let mut bytes = [0; 8];
        let start = 8 - width as usize;
        bytes[start] = first[0];
        self.read(&mut bytes[start + 1..])?;
        Ok((u64::from_be_bytes(bytes), 1 << (7 * width)))
    }

    /// The caller can skip any payload just by requesting the next sibling.
    pub fn next(&mut self, parent: &mut Range<u64>) -> io::Result<Option<Element>> {
        self.next_allow_unknown(parent, None)
    }

    pub fn next_allow_unknown(
        &mut self,
        parent: &mut Range<u64>,
        allowed: Option<u32>,
    ) -> io::Result<Option<Element>> {
        if parent.is_empty() {
            return Ok(None);
        }
        self.elements = self
            .elements
            .checked_sub(1)
            .ok_or_else(|| invalid("too many EBML elements"))?;
        let offset = parent.start;
        if parent.start != self.position {
            self.position = self.input.seek(SeekFrom::Start(parent.start))?;
        }
        let (id, marker) = self.vint(parent.end, 4)?;
        let value = id - marker;
        // The single-byte ID 0x80 (ChapterDisplay) is legal under RFC 9559.
        if value == marker - 1 || value < (marker >> 7) - 1 {
            return Err(invalid("invalid EBML element ID"));
        }
        let (size, marker) = self.vint(parent.end, self.max_size_width)?;
        let size = size - marker;
        let unknown_size = size == marker - 1;
        let id = id as u32;
        if unknown_size {
            if allowed != Some(id) {
                return Err(invalid("unexpected unknown-sized EBML element"));
            }
            parent.start = parent.end;
        } else if size > parent.end - self.position {
            return Err(invalid("EBML element extends beyond parent"));
        } else {
            parent.start = self.position + size;
        }
        Ok(Some(Element {
            id,
            offset,
            data: self.position..parent.start,
            unknown_size,
        }))
    }

    pub fn uint(&mut self, field: &Element) -> io::Result<u64> {
        let size = field.len();
        if size > 8 {
            return Err(invalid("invalid EBML integer width"));
        }
        let mut bytes = [0; 8];
        self.read(&mut bytes[8 - size as usize..])?;
        Ok(u64::from_be_bytes(bytes))
    }

    pub fn flag(&mut self, field: &Element) -> io::Result<bool> {
        match self.uint(field)? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(invalid("invalid Matroska flag")),
        }
    }

    pub fn number<T: TryFrom<u64>>(&mut self, field: &Element) -> io::Result<T> {
        self.uint(field)?
            .try_into()
            .map_err(|_| invalid("Matroska value out of range"))
    }

    pub fn float(&mut self, field: &Element) -> io::Result<f64> {
        let value = match field.len() {
            0 => 0.0,
            4 => f64::from(f32::from_bits(self.number(field)?)),
            8 => f64::from_bits(self.uint(field)?),
            _ => return Err(invalid("invalid EBML float width")),
        };
        if !value.is_finite() {
            return Err(invalid("non-finite EBML float"));
        }
        Ok(value)
    }

    pub fn prefix<const N: usize>(&mut self, field: &Element) -> io::Result<[u8; N]> {
        if field.len() < N as u64 {
            return Err(invalid("missing Matroska binary data"));
        }
        let mut bytes = [0; N];
        self.read(&mut bytes)?;
        Ok(bytes)
    }

    pub fn ascii(&mut self, field: &Element) -> io::Result<String> {
        let value = self.text(field)?;
        if !value.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
            return Err(invalid("non-printable EBML ASCII string"));
        }
        Ok(value)
    }

    pub fn text(&mut self, field: &Element) -> io::Result<String> {
        let size = field.len();
        if size > 4096 {
            return Err(invalid("Matroska text field too long"));
        }
        let mut bytes = vec![0; size as usize];
        self.read(&mut bytes)?;
        if let Some(end) = bytes.iter().position(|&b| b == 0) {
            bytes.truncate(end);
        }
        String::from_utf8(bytes).map_err(|_| invalid("invalid Matroska UTF-8"))
    }
}
