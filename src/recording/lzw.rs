// four times the codes a table can hold, so a lookup rarely probes twice
const SLOT_BITS: u32 = 14;
const SLOTS: usize = 1 << SLOT_BITS;
const MAX_WIDTH: u32 = 12;

/// GIF's LZW, laid out the way `Encoder::write_lzw_pre_encoded_frame` takes it
pub(super) struct Lzw {
    // the string's prefix code and last index, then its own code. 0 is free, as
    // no string longer than one index gets code 0
    slots: Box<[u32]>,
}

impl Lzw {
    pub(super) fn new() -> Self {
        Self {
            slots: vec![0; SLOTS].into_boxed_slice(),
        }
    }

    /// replaces what `out` holds
    pub(super) fn compress(&mut self, indexes: &[u8], out: &mut Vec<u8>) {
        let highest = indexes.iter().fold(0, |highest, &index| index.max(highest));
        let min_width = (u32::from(highest) + 1).max(4).next_power_of_two().ilog2();
        out.clear();
        out.push(min_width as u8);

        let (mut pending, mut bits) = (0u64, 0);
        let mut emit = |code: u32, width: u32| {
            pending |= u64::from(code) << bits;
            bits += width;
            if bits >= 32 {
                out.extend_from_slice(&(pending as u32).to_le_bytes());
                pending >>= 32;
                bits -= 32;
            }
        };

        let clear = 1 << min_width;
        let mut width = min_width + 1;
        emit(clear, width);
        let mut indexes = indexes.iter().map(|&index| u32::from(index));
        if let Some(first) = indexes.next() {
            self.slots.fill(0);
            let mut next = clear + 2;
            let mut prefix = first;
            for index in indexes {
                let string = prefix << 8 | index;
                let mut slot = (string.wrapping_mul(0x9E37_79B1) >> (32 - SLOT_BITS)) as usize;
                while self.slots[slot] != 0 && self.slots[slot] >> MAX_WIDTH != string {
                    slot = (slot + 1) % SLOTS;
                }
                if self.slots[slot] != 0 {
                    prefix = self.slots[slot] % (1 << MAX_WIDTH);
                    continue;
                }
                emit(prefix, width);
                prefix = index;
                if next == 1 << MAX_WIDTH {
                    emit(clear, width);
                    self.slots.fill(0);
                    next = clear + 2;
                    width = min_width + 1;
                } else {
                    self.slots[slot] = string << MAX_WIDTH | next;
                    next += 1;
                    if next > 1 << width {
                        width += 1;
                    }
                }
            }
            emit(prefix, width);
            // the decoder adds one more string before it reads the end code
            if next == 1 << width && width < MAX_WIDTH {
                width += 1;
            }
        }
        emit(clear + 1, width);
        out.extend_from_slice(&pending.to_le_bytes()[..bits.div_ceil(8) as usize]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;

    fn decoded(compressed: &[u8], width: usize) -> Vec<u8> {
        let mut file = Vec::new();
        let mut encoder = gif::Encoder::new(&mut file, width as u16, 1, &[0; 768]).unwrap();
        encoder
            .write_lzw_pre_encoded_frame(&gif::Frame {
                width: width as u16,
                height: 1,
                buffer: Cow::Borrowed(compressed),
                ..Default::default()
            })
            .unwrap();
        drop(encoder);
        let mut options = gif::DecodeOptions::new();
        options.set_color_output(gif::ColorOutput::Indexed);
        options.check_lzw_end_code(true);
        let mut decoder = options.read_info(file.as_slice()).unwrap();
        decoder.read_next_frame().unwrap().unwrap().buffer.to_vec()
    }

    #[test]
    fn decoders_read_back_the_same_indexes() {
        let noise: Vec<u8> = (0..20_000u32)
            .scan(1u32, |state, _| {
                *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                Some((*state >> 24) as u8)
            })
            .collect();
        let mut lzw = Lzw::new();
        let mut out = Vec::new();
        let mut check = |indexes: &[u8]| {
            lzw.compress(indexes, &mut out);
            assert!(
                decoded(&out, indexes.len()) == indexes,
                "{} indexes",
                indexes.len()
            );
        };
        for colors in [1u16, 2, 4, 5, 16, 128, 129, 255, 256] {
            let indexes: Vec<u8> = noise
                .iter()
                .map(|&v| (u16::from(v) % colors) as u8)
                .collect();
            // codes widen, and the table fills up and restarts, right at the end
            for len in (1..400).chain(3_700..4_200) {
                check(&indexes[..len]);
            }
            check(&indexes);
            check(&indexes.iter().flat_map(|&v| [v; 3]).collect::<Vec<_>>());
        }
    }
}
