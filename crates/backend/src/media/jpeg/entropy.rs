//! A check that a JPEG's entropy-coded data reads cleanly: every Huffman
//! code is valid, every restart interval holds exactly its MCUs, restart
//! markers come in order, and a progressive image's scans add up. These are
//! the places where libjpeg reads past damage with a warning, and where
//! decoders differ in what they make of it: the transcoder and zune-jpeg
//! read some damaged files alike and libjpeg (and so most viewers)
//! otherwise. A file that fails this keeps its bytes. It follows libjpeg's
//! `jdhuff.c` and `jdphuff.c`, refusing a little more than libjpeg warns
//! about (see `Bits::end` and `Scan::block`).

use super::{DHT, DRI, SOF0, SOF2, SOS, Segment};

/// Two bytes of coefficient a sample, which is all libjpeg keeps; a value
/// outside them wraps in libjpeg and may be clamped by other decoders.
const COEFFICIENT: std::ops::RangeInclusive<i32> = i16::MIN as i32..=i16::MAX as i32;

/// Checks the entropy-coded data of a JPEG whose segments `super::layout`
/// has read (one 8-bit Huffman-coded frame, nothing after its end).
pub(super) fn check(segments: &[Segment]) -> Result<(), &'static str> {
    let mut tables = Tables::default();
    let mut restart_interval = 0;
    let mut frame = None;
    for segment in segments {
        match segment.code {
            DHT => tables.define(segment.data)?,
            DRI => {
                let [a, b] = *segment.data else { return Err("a damaged restart interval") };
                restart_interval = usize::from(u16::from_be_bytes([a, b]));
            }
            SOS => {
                let frame = frame.as_mut().ok_or("a scan before its frame")?;
                let scan = Scan::new(frame, segment.data)?;
                scan.read(frame, &tables, restart_interval, segment.entropy)?;
            }
            SOF0..=SOF2 => frame = Some(Frame::new(segment.data, segment.code == SOF2)?),
            _ => return Err("a segment the check doesn't know"),
        }
    }
    let frame = frame.ok_or("no frame")?;
    // A component missing its data is gray in libjpeg; others may differ.
    if frame.components.iter().any(|c| c.coefficient_bits[0] < 0) {
        return Err("a component without image data");
    }
    // A progressive image whose coefficients aren't all sent to their last
    // bit is smoothed by libjpeg (`smoothing_ok` in jdcoefct.c) and not by
    // zune-jpeg; rewritten, it would be complete, and libjpeg wouldn't.
    if frame.progressive && frame.components.iter().any(|c| c.coefficient_bits.iter().any(|b| *b != 0)) {
        return Err("an unfinished progressive image");
    }
    Ok(())
}

struct Frame {
    progressive: bool,
    components: Vec<Component>,
    /// MCUs across and down, in an interleaved scan.
    mcus_across: usize,
    mcus_down: usize,
}

struct Component {
    id: u8,
    h: usize,
    v: usize,
    /// Blocks across and down holding image data: a non-interleaved scan's
    /// MCUs.
    blocks_across: usize,
    blocks_down: usize,
    /// Blocks across, padded to whole MCUs.
    stride: usize,
    /// For each coefficient (in zigzag order), the bit position its last
    /// scan stopped at, or -1 before any (libjpeg's `coef_bits`).
    coefficient_bits: [i8; 64],
    /// In a progressive image, which coefficients of each block are nonzero
    /// (bit `k` for zigzag position `k`), which decides how a refinement
    /// scan reads.
    nonzero: Vec<u64>,
}

impl Frame {
    fn new(data: &[u8], progressive: bool) -> Result<Self, &'static str> {
        let [_, h0, h1, w0, w1, n, ref rest @ ..] = *data else { return Err("a damaged frame") };
        let (width, height) = (usize::from(u16::from_be_bytes([w0, w1])), usize::from(u16::from_be_bytes([h0, h1])));
        if rest.len() != 3 * usize::from(n) {
            return Err("a damaged frame");
        }
        let mut ids = Vec::new();
        let mut sampling = Vec::new();
        for c in rest.chunks_exact(3) {
            let (h, v) = (usize::from(c[1] >> 4), usize::from(c[1] & 15));
            if !(1..=4).contains(&h) || !(1..=4).contains(&v) || ids.contains(&c[0]) {
                return Err("a damaged frame");
            }
            ids.push(c[0]);
            sampling.push((h, v));
        }
        let h_max = sampling.iter().map(|s| s.0).max().ok_or("a damaged frame")?;
        let v_max = sampling.iter().map(|s| s.1).max().ok_or("a damaged frame")?;
        let (mcus_across, mcus_down) = (width.div_ceil(8 * h_max), height.div_ceil(8 * v_max));
        let components = ids
            .into_iter()
            .zip(sampling)
            .map(|(id, (h, v))| {
                let stride = mcus_across * h;
                Component {
                    id,
                    h,
                    v,
                    blocks_across: (width * h).div_ceil(h_max).div_ceil(8),
                    blocks_down: (height * v).div_ceil(v_max).div_ceil(8),
                    stride,
                    coefficient_bits: [-1; 64],
                    nonzero: if progressive { vec![0; stride * mcus_down * v] } else { Vec::new() },
                }
            })
            .collect();
        Ok(Self { progressive, components, mcus_across, mcus_down })
    }
}

#[derive(Default)]
struct Tables {
    dc: [Option<Huffman>; 4],
    ac: [Option<Huffman>; 4],
}

impl Tables {
    fn define(&mut self, mut data: &[u8]) -> Result<(), &'static str> {
        while let [class_id, ref rest @ ..] = *data {
            let counts: [u8; 16] = rest.get(..16).ok_or("a damaged Huffman table")?.try_into().unwrap();
            let total = counts.iter().map(|c| usize::from(*c)).sum::<usize>();
            let symbols = rest.get(16..16 + total).ok_or("a damaged Huffman table")?;
            let table = Huffman::new(&counts, symbols)?;
            let id = usize::from(class_id & 15);
            match class_id >> 4 {
                // A DC difference is at most 15 bits (jdhuff.c refuses more).
                0 if id < 4 && symbols.iter().all(|s| *s <= 15) => self.dc[id] = Some(table),
                1 if id < 4 => self.ac[id] = Some(table),
                _ => return Err("a damaged Huffman table"),
            }
            data = &rest[16 + total..];
        }
        Ok(())
    }
}

/// A Huffman table as libjpeg's `jpeg_make_d_derived_tbl` derives it.
struct Huffman {
    /// For each code length, the largest code of that length, or -1.
    max_code: [i32; 17],
    /// For each code length, what to add to a code to index `symbols`.
    offset: [i32; 17],
    symbols: Vec<u8>,
}

impl Huffman {
    fn new(counts: &[u8; 16], symbols: &[u8]) -> Result<Self, &'static str> {
        if symbols.len() > 256 {
            return Err("a damaged Huffman table");
        }
        let (mut max_code, mut offset) = ([-1; 17], [0; 17]);
        let (mut code, mut index) = (0i32, 0i32);
        for length in 1..=16 {
            let count = i32::from(counts[length - 1]);
            offset[length] = index - code;
            if count > 0 {
                code += count;
                index += count;
                max_code[length] = code - 1;
            }
            // No code may be all ones.
            if code >= 1 << length {
                return Err("a damaged Huffman table");
            }
            code <<= 1;
        }
        Ok(Self { max_code, offset, symbols: symbols.to_vec() })
    }

    fn decode(&self, bits: &mut Bits) -> Result<u8, &'static str> {
        let mut code = 0;
        for length in 1..=16 {
            code = (code << 1) | bits.read(1)? as i32;
            if code <= self.max_code[length] {
                return Ok(self.symbols[(code + self.offset[length]) as usize]);
            }
        }
        Err("a bad Huffman code")
    }
}

/// The bits of a scan's entropy-coded data, up to its next marker.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    byte: u32,
    left: u32,
}

impl Bits<'_> {
    fn read(&mut self, count: u32) -> Result<u32, &'static str> {
        let mut value = 0;
        for _ in 0..count {
            if self.left == 0 {
                self.byte = u32::from(*self.data.get(self.at).ok_or("cut short")?);
                self.at += 1;
                if self.byte == 0xFF {
                    // 0xFF 0x00 is a 0xFF in the data; anything else is a
                    // marker, and libjpeg would fill in the rest with zeros.
                    if self.data.get(self.at) != Some(&0x00) {
                        return Err("cut short");
                    }
                    self.at += 1;
                }
                self.left = 8;
            }
            self.left -= 1;
            value = (value << 1) | ((self.byte >> self.left) & 1);
        }
        Ok(value)
    }

    /// The end of a restart interval or scan: what's left of the current
    /// byte is padding, and a marker must come next; a whole byte more is
    /// what libjpeg warns about as extraneous data. (At the end of the last
    /// scan libjpeg's bit buffer has already taken up to 7 bytes, so it
    /// warns only past those, and it ignores a restart marker after the last
    /// MCU; both are refused here.)
    fn end(&mut self) -> Result<(), &'static str> {
        self.left = 0;
        match self.data.get(self.at..) {
            Some([0xFF, 0x01..=0xFF, ..]) | Some([]) => Ok(()),
            _ => Err("extraneous data"),
        }
    }

    /// The restart marker that should come next, numbered from 0 to 7.
    fn restart(&mut self, number: usize) -> Result<(), &'static str> {
        self.end()?;
        if self.data.get(self.at..self.at + 2) != Some(&[0xFF, 0xD0 + (number % 8) as u8]) {
            return Err("a missing or misnumbered restart marker");
        }
        self.at += 2;
        Ok(())
    }
}

/// `value`, `size` bits read as a JPEG codes a difference or coefficient
/// (`HUFF_EXTEND`).
fn extend(value: u32, size: u8) -> i32 {
    let value = value as i32;
    if size == 0 || value >= 1 << (size - 1) { value } else { value - (1 << size) + 1 }
}

struct Scan {
    /// Indexes into the frame's components, in scan order.
    components: Vec<(usize, usize, usize)>,
    start: usize,
    end: usize,
    high: u8,
    low: u8,
}

impl Scan {
    fn new(frame: &mut Frame, data: &[u8]) -> Result<Self, &'static str> {
        let [n, ref rest @ ..] = *data else { return Err("a damaged scan") };
        let n = usize::from(n);
        let ([start, end, approximation], selectors) = (
            rest.get(2 * n..).and_then(|r| <[u8; 3]>::try_from(r).ok()).ok_or("a damaged scan")?,
            &rest[..2 * n],
        );
        let (start, end, high, low) = (usize::from(start), usize::from(end), approximation >> 4, approximation & 15);
        let mut components: Vec<(usize, usize, usize)> = Vec::new();
        for selector in selectors.chunks_exact(2) {
            let index = frame.components.iter().position(|c| c.id == selector[0]).ok_or("a scan of no component")?;
            // In frame order, each once.
            if components.last().is_some_and(|(last, ..)| *last >= index) {
                return Err("a damaged scan");
            }
            components.push((index, usize::from(selector[1] >> 4), usize::from(selector[1] & 15)));
        }
        if !(1..=4).contains(&n) || (n > 1 && components.iter().map(|(i, ..)| frame.components[*i].h * frame.components[*i].v).sum::<usize>() > 10) {
            return Err("a damaged scan");
        }
        if frame.progressive {
            // `start_pass_phuff_decoder`: these are errors in libjpeg, and
            // the rest warnings.
            let bad = if start == 0 { end != 0 } else { end < start || end > 63 || n != 1 };
            if bad || (high != 0 && low + 1 != high) || low > 13 {
                return Err("bad progressive scan parameters");
            }
            for (index, ..) in &components {
                let bits = &mut frame.components[*index].coefficient_bits;
                if start != 0 && bits[0] < 0 {
                    return Err("an AC scan before its DC");
                }
                // A first scan only of what had none (libjpeg lets a first
                // scan repeat), a refinement only of where the last stopped.
                for k in start..=end {
                    if (high == 0 && bits[k] >= 0) || (high != 0 && i32::from(bits[k]) != i32::from(high)) {
                        return Err("a bogus progression");
                    }
                    bits[k] = low as i8;
                }
            }
        } else {
            if (start, end, high, low) != (0, 63, 0, 0) {
                return Err("bad sequential scan parameters");
            }
            for (index, ..) in &components {
                let bits = &mut frame.components[*index].coefficient_bits;
                if bits[0] >= 0 {
                    return Err("a component in two scans");
                }
                *bits = [0; 64];
            }
        }
        Ok(Self { components, start, end, high, low })
    }

    fn read(&self, frame: &mut Frame, tables: &Tables, restart_interval: usize, data: &[u8]) -> Result<(), &'static str> {
        // The tables this scan uses, each defined: a sequential scan's both,
        // a first DC scan's DC table, an AC scan's AC table.
        let progressive = frame.progressive;
        let dc_needed = self.start == 0 && (!progressive || self.high == 0);
        let ac_needed = !progressive || self.start > 0;
        let mut huffman = Vec::new();
        for (_, dc, ac) in &self.components {
            let dc = if dc_needed { Some(tables.dc.get(*dc).and_then(Option::as_ref).ok_or("an undefined Huffman table")?) } else { None };
            let ac = if ac_needed { Some(tables.ac.get(*ac).and_then(Option::as_ref).ok_or("an undefined Huffman table")?) } else { None };
            huffman.push((dc, ac));
        }
        let interleaved = self.components.len() > 1;
        let (across, down) = if interleaved {
            (frame.mcus_across, frame.mcus_down)
        } else {
            let c = &frame.components[self.components[0].0];
            (c.blocks_across, c.blocks_down)
        };
        let mut bits = Bits { data, at: 0, byte: 0, left: 0 };
        let mut state = State { dc: [0; 4], eob_run: 0 };
        let mut restarts = 0;
        for mcu in 0..across * down {
            if restart_interval > 0 && mcu > 0 && mcu % restart_interval == 0 {
                bits.restart(restarts)?;
                restarts += 1;
                state = State { dc: [0; 4], eob_run: 0 };
            }
            let (x, y) = (mcu % across, mcu / across);
            for (slot, (index, ..)) in self.components.iter().enumerate() {
                let component = &mut frame.components[*index];
                let (h, v) = if interleaved { (component.h, component.v) } else { (1, 1) };
                for j in 0..v {
                    for i in 0..h {
                        let block = (y * v + j) * component.stride + x * h + i;
                        let nonzero = component.nonzero.get_mut(block);
                        self.block(progressive, &huffman[slot], &mut bits, &mut state, slot, nonzero)?;
                    }
                }
            }
        }
        bits.end()?;
        if bits.at != data.len() {
            return Err("extraneous data");
        }
        Ok(())
    }

    /// One block's coefficients. libjpeg stores a coefficient whose run
    /// carries it past the end of the band at the band's end, silently;
    /// that's refused here, as are first values that don't fit in 16 bits
    /// (a refinement can still wrap one, in libjpeg and the transcoder alike).
    fn block(
        &self,
        progressive: bool,
        (dc, ac): &(Option<&Huffman>, Option<&Huffman>),
        bits: &mut Bits,
        state: &mut State,
        slot: usize,
        nonzero: Option<&mut u64>,
    ) -> Result<(), &'static str> {
        let low = u32::from(self.low);
        if !progressive {
            // `decode_mcu_slow`.
            let (dc, ac) = (dc.ok_or("no DC table")?, ac.ok_or("no AC table")?);
            let size = dc.decode(bits)?;
            state.dc[slot] += extend(bits.read(u32::from(size))?, size);
            if !COEFFICIENT.contains(&state.dc[slot]) {
                return Err("a coefficient out of range");
            }
            let mut k = 1;
            while k < 64 {
                let symbol = ac.decode(bits)?;
                let (run, size) = (usize::from(symbol >> 4), symbol & 15);
                if size != 0 {
                    k += run;
                    if k > 63 {
                        return Err("a coefficient past the block's end");
                    }
                    bits.read(u32::from(size))?;
                } else if run == 15 {
                    k += 15;
                } else {
                    break;
                }
                k += 1;
            }
            return Ok(());
        }
        let nonzero = nonzero.ok_or("a block outside the image")?;
        match (self.start, self.high) {
            // `decode_mcu_DC_first`.
            (0, 0) => {
                let size = dc.ok_or("no DC table")?.decode(bits)?;
                state.dc[slot] += extend(bits.read(u32::from(size))?, size);
                // Checked before the shift too, so the sum stays small.
                if !COEFFICIENT.contains(&state.dc[slot]) || !COEFFICIENT.contains(&(state.dc[slot] << low)) {
                    return Err("a coefficient out of range");
                }
            }
            // `decode_mcu_DC_refine`.
            (0, _) => {
                bits.read(1)?;
            }
            // `decode_mcu_AC_first`.
            (_, 0) => {
                if state.eob_run > 0 {
                    state.eob_run -= 1;
                    return Ok(());
                }
                let ac = ac.ok_or("no AC table")?;
                let mut k = self.start;
                while k <= self.end {
                    let symbol = ac.decode(bits)?;
                    let (run, size) = (usize::from(symbol >> 4), symbol & 15);
                    if size != 0 {
                        k += run;
                        if k > self.end {
                            return Err("a coefficient past the band's end");
                        }
                        let value = extend(bits.read(u32::from(size))?, size);
                        if !COEFFICIENT.contains(&(value << low)) {
                            return Err("a coefficient out of range");
                        }
                        *nonzero |= 1 << k;
                    } else if run == 15 {
                        k += 15;
                    } else {
                        state.eob_run = (1 << run) + bits.read(run as u32)? - 1;
                        break;
                    }
                    k += 1;
                }
            }
            // `decode_mcu_AC_refine`.
            (_, _) => {
                let mut k = self.start;
                if state.eob_run == 0 {
                    let ac = ac.ok_or("no AC table")?;
                    while k <= self.end {
                        let symbol = ac.decode(bits)?;
                        let (mut run, size) = (i32::from(symbol >> 4), symbol & 15);
                        if size != 0 {
                            // A refinement scan's new coefficients are ±1.
                            if size != 1 {
                                return Err("a bad Huffman code");
                            }
                            bits.read(1)?;
                        } else if run != 15 {
                            state.eob_run = (1u32 << run) + bits.read(run as u32)?;
                            break;
                        }
                        // Skip `run` zero coefficients, correcting the
                        // nonzero ones passed on the way.
                        while k <= self.end {
                            if *nonzero & (1 << k) != 0 {
                                bits.read(1)?;
                            } else {
                                if run == 0 {
                                    break;
                                }
                                run -= 1;
                            }
                            k += 1;
                        }
                        if size != 0 {
                            if k > self.end {
                                return Err("a coefficient past the band's end");
                            }
                            *nonzero |= 1 << k;
                        }
                        k += 1;
                    }
                }
                if state.eob_run > 0 {
                    // The rest of the band: only corrections.
                    while k <= self.end {
                        if *nonzero & (1 << k) != 0 {
                            bits.read(1)?;
                        }
                        k += 1;
                    }
                    state.eob_run -= 1;
                }
            }
        }
        Ok(())
    }
}

/// What carries from one block to the next within a restart interval.
struct State {
    /// The last DC value of each component in the scan.
    dc: [i32; 4],
    /// Blocks left in an end-of-band run.
    eob_run: u32,
}

#[cfg(test)]
mod tests {
    use super::super::layout;
    use super::*;

    fn photo(setup: impl FnOnce(&mut jpeg_encoder::Encoder<&mut Vec<u8>>)) -> Vec<u8> {
        let pixels: Vec<u8> = (0..72 * 40 * 3).map(|i| (i * 7 % 251) as u8).collect();
        let mut out = Vec::new();
        let mut encoder = jpeg_encoder::Encoder::new(&mut out, 90);
        setup(&mut encoder);
        encoder.encode(&pixels, 72, 40, jpeg_encoder::ColorType::Rgb).unwrap();
        out
    }

    fn checked(file: &[u8]) -> Result<(), &'static str> {
        check(&layout(file)?.coding)
    }

    #[test]
    fn clean_photos_pass() {
        assert_eq!(checked(&photo(|_| {})), Ok(()));
        assert_eq!(checked(&photo(|e| e.set_sampling_factor(jpeg_encoder::SamplingFactor::R_4_2_0))), Ok(()));
        assert_eq!(checked(&photo(|e| e.set_restart_interval(2))), Ok(()));
        assert_eq!(checked(&photo(|e| e.set_progressive(true))), Ok(()));
        assert_eq!(
            checked(&photo(|e| {
                e.set_progressive(true);
                e.set_restart_interval(3);
                e.set_sampling_factor(jpeg_encoder::SamplingFactor::R_4_2_0);
            })),
            Ok(())
        );
    }

    #[test]
    fn restart_markers_come_in_order() {
        let file = photo(|e| e.set_restart_interval(2));
        let first = file.windows(2).position(|w| w == [0xFF, 0xD0]).unwrap();
        let mut misnumbered = file.clone();
        misnumbered[first + 1] = 0xD1;
        assert_eq!(checked(&misnumbered), Err("a missing or misnumbered restart marker"));
        let missing = [&file[..first], &file[first + 2..]].concat();
        assert!(checked(&missing).is_err());
    }

    #[test]
    fn progressive_scans_add_up() {
        let file = photo(|e| e.set_progressive(true));
        let coding = layout(&file).unwrap().coding;
        let scans: Vec<_> = coding.iter().enumerate().filter(|(_, s)| s.code == SOS).map(|(i, _)| i).collect();
        // A scan sent twice.
        let mut twice = coding.clone();
        twice.push(coding[*scans.last().unwrap()]);
        assert_eq!(check(&twice), Err("a bogus progression"));
        // The DC scan left out: the AC scans come before any DC.
        let without_dc: Vec<_> = coding.iter().enumerate().filter(|(i, _)| *i != scans[0]).map(|(_, s)| *s).collect();
        assert_eq!(check(&without_dc), Err("an AC scan before its DC"));
        // The last scan left out: some coefficients never sent.
        let unfinished: Vec<_> = coding.iter().enumerate().filter(|(i, _)| i != scans.last().unwrap()).map(|(_, s)| *s).collect();
        assert_eq!(check(&unfinished), Err("an unfinished progressive image"));
    }

    #[test]
    fn huffman_tables_are_checked() {
        // Two codes of one bit: the second is all ones.
        assert!(Huffman::new(&[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[0, 1]).is_err());
        assert!(Huffman::new(&[1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[0, 1]).is_ok());
        // A DC difference of more than 15 bits.
        let mut tables = Tables::default();
        assert!(tables.define(&[[0x00].as_slice(), &[1; 1], &[0; 15], &[16]].concat()).is_err());
        assert!(tables.define(&[[0x10].as_slice(), &[1; 1], &[0; 15], &[16]].concat()).is_ok());
        // A code no table has: all ones, past every length.
        let table = Huffman::new(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[7]).unwrap();
        let mut bits = Bits { data: &[0xFF, 0x00, 0xFF, 0x00], at: 0, byte: 0, left: 0 };
        assert_eq!(table.decode(&mut bits), Err("a bad Huffman code"));
        let mut bits = Bits { data: &[0x00], at: 0, byte: 0, left: 0 };
        assert_eq!(table.decode(&mut bits), Ok(7));
    }
}
