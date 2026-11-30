//! A byte buffer that is written into at a position, and decimal numbers
//! for it: for the loops that write millions of short pieces, such as point
//! coordinates in .glif files and in the outline hashes, and the values of
//! TrueType instructions. Appending a piece to a `Vec` or a `String` checks
//! the capacity and calls `memcpy` for each; here room is made once for many
//! pieces, which are then stored in place.

/// Bytes with room after them. The room is kept (and stays initialized)
/// when the buffer is cleared, so a buffer that is reused from one glyph to
/// the next is not prepared again for each.
#[derive(Default)]
pub(crate) struct Buf {
    /// The content, then the room.
    bytes: Vec<u8>,
    len: usize,
}

impl Buf {
    /// An empty buffer with room for `size` bytes.
    pub(crate) fn with_room(size: usize) -> Self {
        Buf {
            bytes: vec![0; size],
            len: 0,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.len = 0;
    }

    pub(crate) fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    /// The content alone.
    pub(crate) fn into_vec(mut self) -> Vec<u8> {
        self.bytes.truncate(self.len);
        self.bytes
    }

    /// Room for `size` more bytes, to write from its start; [`Buf::wrote`]
    /// then tells how many were written.
    #[inline]
    pub(crate) fn room(&mut self, size: usize) -> &mut [u8] {
        let end = self.len + size;
        if self.bytes.len() < end {
            self.bytes.resize(end.max(2 * self.bytes.len()), 0);
        }
        &mut self.bytes[self.len..end]
    }

    /// Make the first `size` bytes of the room part of the content.
    #[inline]
    pub(crate) fn wrote(&mut self, size: usize) {
        self.len += size;
        debug_assert!(self.len <= self.bytes.len());
    }

    #[inline]
    pub(crate) fn push(&mut self, byte: u8) {
        self.room(1)[0] = byte;
        self.len += 1;
    }

    #[inline]
    pub(crate) fn extend(&mut self, bytes: &[u8]) {
        self.room(bytes.len()).copy_from_slice(bytes);
        self.len += bytes.len();
    }
}

impl crate::plist::Sink for Buf {
    #[inline]
    fn text(&mut self, text: &str) {
        self.extend(text.as_bytes());
    }
}

/// The decimal digits of 0 to 9999 (without leading zeros, padded with
/// zeros to four bytes) and how many there are.
static SHORT_DECIMALS: [([u8; 4], u8); 10000] = {
    let mut table = [([0; 4], 0); 10000];
    let mut value = 0;
    while value < 10000 {
        let len = match value {
            0..10 => 1,
            10..100 => 2,
            100..1000 => 3,
            _ => 4,
        };
        let mut rest = value;
        let mut at = len;
        while at > 0 {
            at -= 1;
            table[value].0[at] = b'0' + (rest % 10) as u8;
            rest /= 10;
        }
        table[value].1 = len as u8;
        value += 1;
    }
    table
};

/// Write a number in decimal at `at`, returning where it ends. `out` must
/// have room for the longest number, 11 bytes.
#[inline]
pub(crate) fn write_int(out: &mut [u8], mut at: usize, value: i32) -> usize {
    if value < 0 {
        out[at] = b'-';
        at += 1;
    }
    let value = value.unsigned_abs();
    // font units are small: copy the digits from the table
    if let Some((digits, len)) = SHORT_DECIMALS.get(value as usize) {
        out[at..at + 4].copy_from_slice(digits);
        return at + *len as usize;
    }
    let end = at + value.ilog10() as usize + 1;
    let mut rest = value;
    for digit in out[at..end].iter_mut().rev() {
        *digit = b'0' + (rest % 10) as u8;
        rest /= 10;
    }
    end
}

/// The longest number [`write_int`] writes.
pub(crate) const LONGEST_INT: usize = 11;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_int_matches_display() {
        let values = (-11000..11000).chain([i32::MIN, i32::MAX, 99_999, 100_000, -65_536]);
        for value in values {
            let mut out = [b'#'; 16];
            let end = write_int(&mut out, 2, value);
            assert_eq!(&out[2..end], value.to_string().as_bytes());
        }
    }
}
