//! Bounded PNG decoder for image insertion in the PDFium auxiliary process.
//!
//! Supports non-interlaced 8-bit RGB and RGBA PNG images up to the shared
//! image limits (16 MiB compressed, 16384 px side, 40 M pixels). The decoder
//! allocates bounded buffers from validated dimensions, checks every chunk
//! CRC, verifies the zlib Adler-32 checksum and rejects truncated or invalid
//! streams. It intentionally does not support palettes, 16-bit samples, gray
//! images or Adam7 interlacing.

use crate::engine::{MAX_IMAGE_BYTES, MAX_IMAGE_PIXELS, MAX_IMAGE_SIDE};

const SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
const MAX_DECODED_BYTES: u64 = MAX_IMAGE_PIXELS * 4;
const MAX_RAW_SCANLINE_BYTES: u64 = MAX_DECODED_BYTES + MAX_IMAGE_SIDE as u64;

pub struct PngImage {
    pub width: u32,
    pub height: u32,
    /// Non-premultiplied RGBA rows, top to bottom, stride = width * 4.
    pub pixels: Vec<u8>,
}

struct Header {
    width: u32,
    height: u32,
    channels: usize,
}

fn be_u32(data: &[u8], offset: usize) -> Option<u32> {
    let bytes = data.get(offset..offset + 4)?;
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn parse_header(data: &[u8]) -> Result<Header, String> {
    if data.len() < 8 + 25 + 12 || data.len() > MAX_IMAGE_BYTES {
        return Err("PNG size is outside limits".into());
    }
    if data[..8] != SIGNATURE {
        return Err("invalid PNG signature".into());
    }
    let length = be_u32(data, 8).ok_or("truncated PNG header")? as usize;
    if length != 13 || data.get(12..16) != Some(b"IHDR".as_slice()) {
        return Err("invalid PNG IHDR".into());
    }
    verify_crc(data, 12, 13)?;
    let width = be_u32(data, 16).ok_or("truncated PNG dimensions")?;
    let height = be_u32(data, 20).ok_or("truncated PNG dimensions")?;
    let bit_depth = data[24];
    let color_type = data[25];
    let compression = data[26];
    let filter = data[27];
    let interlace = data[28];
    if width == 0
        || height == 0
        || width > MAX_IMAGE_SIDE
        || height > MAX_IMAGE_SIDE
        || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS
    {
        return Err("PNG dimensions are outside limits".into());
    }
    if bit_depth != 8 || compression != 0 || filter != 0 || interlace != 0 {
        return Err("unsupported PNG encoding".into());
    }
    let channels = match color_type {
        2 => 3,
        6 => 4,
        _ => return Err("unsupported PNG color type".into()),
    };
    Ok(Header {
        width,
        height,
        channels,
    })
}

/// Reads validated PNG dimensions without decompressing pixel data.
pub fn dimensions(data: &[u8]) -> Option<(u32, u32)> {
    parse_header(data)
        .ok()
        .map(|header| (header.width, header.height))
}

pub fn decode_rgba(data: &[u8]) -> Result<PngImage, String> {
    let header = parse_header(data)?;
    let channels = header.channels;
    let width = header.width as usize;
    let height = header.height as usize;
    let row_bytes = width
        .checked_mul(channels)
        .ok_or("PNG row size overflows")?;
    let raw_size = height
        .checked_mul(row_bytes + 1)
        .ok_or("PNG scanline size overflows")? as u64;
    let rgba_size = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or("PNG decoded size overflows")?;
    if raw_size > MAX_RAW_SCANLINE_BYTES || rgba_size as u64 > MAX_DECODED_BYTES {
        return Err("PNG decoded size exceeds memory limit".into());
    }

    let mut compressed = Vec::new();
    let mut offset = 8usize;
    let mut seen_idat = false;
    let mut seen_end = false;
    while offset + 12 <= data.len() {
        let length = be_u32(data, offset).ok_or("truncated PNG chunk")? as usize;
        let kind = data
            .get(offset + 4..offset + 8)
            .ok_or("truncated PNG chunk type")?;
        let body_start = offset + 8;
        let body_end = body_start
            .checked_add(length)
            .ok_or("PNG chunk length overflows")?;
        let crc_end = body_end
            .checked_add(4)
            .ok_or("PNG chunk length overflows")?;
        if crc_end > data.len() {
            return Err("truncated PNG chunk".into());
        }
        verify_crc(data, offset + 4, length)?;
        match kind {
            b"IHDR" if offset != 8 => return Err("duplicate PNG IHDR".into()),
            b"IHDR" => {}
            b"IDAT" => {
                seen_idat = true;
                if compressed.len() + length > MAX_IMAGE_BYTES {
                    return Err("PNG compressed data exceeds limit".into());
                }
                compressed.extend_from_slice(&data[body_start..body_end]);
            }
            b"IEND" => {
                if length != 0 {
                    return Err("invalid PNG IEND".into());
                }
                seen_end = true;
                break;
            }
            _ => {
                // Unknown critical chunks (uppercase first byte) cannot be ignored.
                // PLTE is rejected here too because indexed color is unsupported.
                if kind[0].is_ascii_uppercase() {
                    return Err("unsupported critical PNG chunk".into());
                }
            }
        }
        offset = crc_end;
    }
    if !seen_idat || !seen_end {
        return Err("PNG is missing image data".into());
    }
    let raw = inflate_zlib(&compressed, raw_size as usize)?;
    unfilter(raw, &header)
}

fn verify_crc(data: &[u8], start: usize, length: usize) -> Result<(), String> {
    let expected = be_u32(data, start + 4 + length).ok_or("truncated PNG CRC")?;
    if crc32(&data[start..start + 4 + length]) != expected {
        return Err("PNG CRC mismatch".into());
    }
    Ok(())
}

fn apply_filter(
    line: &mut [u8],
    previous: &[u8],
    filter: u8,
    channels: usize,
) -> Result<(), String> {
    match filter {
        0 => {}
        1 => {
            for index in channels..line.len() {
                line[index] = line[index].wrapping_add(line[index - channels]);
            }
        }
        2 => {
            for index in 0..line.len() {
                line[index] = line[index].wrapping_add(previous[index]);
            }
        }
        3 => {
            for index in 0..line.len() {
                let left = if index >= channels {
                    u16::from(line[index - channels])
                } else {
                    0
                };
                let up = u16::from(previous[index]);
                line[index] = line[index].wrapping_add(((left + up) / 2) as u8);
            }
        }
        4 => {
            for index in 0..line.len() {
                let left = if index >= channels {
                    i32::from(line[index - channels])
                } else {
                    0
                };
                let up = i32::from(previous[index]);
                let upper_left = if index >= channels {
                    i32::from(previous[index - channels])
                } else {
                    0
                };
                line[index] = line[index].wrapping_add(paeth(left, up, upper_left) as u8);
            }
        }
        _ => return Err("invalid PNG filter type".into()),
    }
    Ok(())
}

fn unfilter(mut raw: Vec<u8>, header: &Header) -> Result<PngImage, String> {
    let width = header.width as usize;
    let height = header.height as usize;
    let channels = header.channels;
    let row_bytes = width * channels;
    if raw.len() != height * (row_bytes + 1) {
        return Err("PNG scanline size mismatch".into());
    }
    if channels == 4 {
        // RGBA scanlines are reconstructed in place: each row is moved over the
        // already unfiltered rows and modified against the previous row. This
        // avoids keeping a second 160 MB buffer alive at 40 M pixels.
        for row in 0..height {
            let source = row * (row_bytes + 1);
            let filter = raw[source];
            let target = row * row_bytes;
            raw.copy_within(source + 1..source + 1 + row_bytes, target);
            if row == 0 {
                let zeros = vec![0u8; row_bytes];
                let line = &mut raw[target..target + row_bytes];
                apply_filter(line, &zeros, filter, channels)?;
            } else {
                let (before, rest) = raw.split_at_mut(target);
                let previous = &before[target - row_bytes..target];
                apply_filter(&mut rest[..row_bytes], previous, filter, channels)?;
            }
        }
        raw.truncate(width * height * 4);
        return Ok(PngImage {
            width: header.width,
            height: header.height,
            pixels: raw,
        });
    }
    // RGB expands to RGBA row by row; the raw buffer stays smaller than output.
    let mut pixels = vec![0u8; width * height * 4];
    let mut previous = vec![0u8; row_bytes];
    let mut current = vec![0u8; row_bytes];
    for row in 0..height {
        let base = row * (row_bytes + 1);
        current.copy_from_slice(&raw[base + 1..base + 1 + row_bytes]);
        apply_filter(&mut current, &previous, raw[base], channels)?;
        let output = &mut pixels[row * width * 4..(row + 1) * width * 4];
        for (pixel, rgb) in current.as_chunks::<3>().0.iter().enumerate() {
            let target = &mut output[pixel * 4..pixel * 4 + 4];
            target[..3].copy_from_slice(rgb);
            target[3] = 255;
        }
        std::mem::swap(&mut previous, &mut current);
    }
    Ok(PngImage {
        width: header.width,
        height: header.height,
        pixels,
    })
}

fn paeth(left: i32, up: i32, upper_left: i32) -> i32 {
    let estimate = left + up - upper_left;
    let left_distance = (estimate - left).abs();
    let up_distance = (estimate - up).abs();
    let upper_left_distance = (estimate - upper_left).abs();
    if left_distance <= up_distance && left_distance <= upper_left_distance {
        left
    } else if up_distance <= upper_left_distance {
        up
    } else {
        upper_left
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    position: usize,
    buffer: u32,
    bits: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            position: 0,
            buffer: 0,
            bits: 0,
        }
    }

    fn read_bits(&mut self, count: u8) -> Result<u32, String> {
        let mut value = 0u32;
        for shift in 0..count {
            if self.bits == 0 {
                let byte = *self
                    .data
                    .get(self.position)
                    .ok_or("truncated deflate stream")?;
                self.position += 1;
                self.buffer = u32::from(byte);
                self.bits = 8;
            }
            value |= (self.buffer & 1) << shift;
            self.buffer >>= 1;
            self.bits -= 1;
        }
        Ok(value)
    }

    fn align_byte(&mut self) {
        self.bits = 0;
        self.buffer = 0;
    }

    fn read_aligned_u8(&mut self) -> Result<u8, String> {
        self.align_byte();
        let byte = *self
            .data
            .get(self.position)
            .ok_or("truncated zlib trailer")?;
        self.position += 1;
        Ok(byte)
    }
}

struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Self, String> {
        let mut counts = [0u16; 16];
        for &length in lengths {
            if length > 15 {
                return Err("invalid Huffman code length".into());
            }
            if length > 0 {
                counts[length as usize] += 1;
            }
        }
        let mut offsets = [0usize; 16];
        let mut total = 0usize;
        for (length, count) in counts.iter().enumerate().skip(1) {
            offsets[length] = total;
            total += *count as usize;
        }
        let mut symbols = vec![0u16; total];
        let mut next = offsets;
        for (symbol, &length) in lengths.iter().enumerate() {
            if length > 0 {
                let slot = &mut next[length as usize];
                if *slot >= symbols.len() {
                    return Err("invalid Huffman table".into());
                }
                symbols[*slot] = symbol as u16;
                *slot += 1;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, reader: &mut BitReader<'_>) -> Result<u16, String> {
        let mut code = 0u32;
        let mut first = 0u32;
        let mut index = 0usize;
        for length in 1..=15 {
            code |= reader.read_bits(1)?;
            let count = u32::from(self.counts[length]);
            if code >= first && code - first < count {
                let symbol = *self
                    .symbols
                    .get(index + (code - first) as usize)
                    .ok_or("invalid Huffman symbol")?;
                return Ok(symbol);
            }
            index += count as usize;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("invalid Huffman code".into())
    }
}

fn fixed_tables() -> Result<(Huffman, Huffman), String> {
    let mut literal = vec![0u8; 288];
    for length in &mut literal[..144] {
        *length = 8;
    }
    for length in &mut literal[144..256] {
        *length = 9;
    }
    for length in &mut literal[256..280] {
        *length = 7;
    }
    for length in &mut literal[280..288] {
        *length = 8;
    }
    let distance = vec![5u8; 32];
    Ok((Huffman::new(&literal)?, Huffman::new(&distance)?))
}

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DISTANCE_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DISTANCE_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

fn inflate_zlib(data: &[u8], expected: usize) -> Result<Vec<u8>, String> {
    if data.len() < 6 {
        return Err("truncated zlib stream".into());
    }
    let cmf = data[0];
    let flg = data[1];
    if cmf & 0x0F != 8 || cmf >> 4 > 7 || (u16::from(cmf) * 256 + u16::from(flg)) % 31 != 0 {
        return Err("invalid zlib header".into());
    }
    if flg & 0x20 != 0 {
        return Err("zlib preset dictionary is not supported".into());
    }
    let mut reader = BitReader::new(&data[2..]);
    let mut output = Vec::with_capacity(expected);
    loop {
        let last = reader.read_bits(1)? != 0;
        let kind = reader.read_bits(2)?;
        match kind {
            0 => {
                reader.align_byte();
                let low = reader.read_aligned_u8()?;
                let high = reader.read_aligned_u8()?;
                let length16 = u16::from_le_bytes([low, high]);
                let length = length16 as usize;
                let nlow = reader.read_aligned_u8()?;
                let nhigh = reader.read_aligned_u8()?;
                let complement = u16::from_le_bytes([nlow, nhigh]);
                if length16 ^ 0xFFFF != complement {
                    return Err("invalid stored block length".into());
                }
                if output.len() + length > expected {
                    return Err("deflate output exceeds PNG scanlines".into());
                }
                for _ in 0..length {
                    output.push(reader.read_aligned_u8()?);
                }
            }
            1 | 2 => {
                let (literal, distance) = if kind == 1 {
                    fixed_tables()?
                } else {
                    dynamic_tables(&mut reader)?
                };
                loop {
                    let symbol = literal.decode(&mut reader)?;
                    match symbol {
                        0..=255 => {
                            if output.len() >= expected {
                                return Err("deflate output exceeds PNG scanlines".into());
                            }
                            output.push(symbol as u8);
                        }
                        256 => break,
                        257..=285 => {
                            let index = (symbol - 257) as usize;
                            let length = usize::from(LENGTH_BASE[index])
                                + reader.read_bits(LENGTH_EXTRA[index])? as usize;
                            let code = distance.decode(&mut reader)?;
                            if code > 29 {
                                return Err("invalid deflate distance code".into());
                            }
                            let distance_index = code as usize;
                            let back = usize::from(DISTANCE_BASE[distance_index])
                                + reader.read_bits(DISTANCE_EXTRA[distance_index])? as usize;
                            if back == 0 || back > output.len() {
                                return Err("deflate distance is out of range".into());
                            }
                            if output.len() + length > expected {
                                return Err("deflate output exceeds PNG scanlines".into());
                            }
                            for _ in 0..length {
                                let byte = output[output.len() - back];
                                output.push(byte);
                            }
                        }
                        _ => return Err("invalid deflate literal".into()),
                    }
                }
            }
            _ => return Err("invalid deflate block type".into()),
        }
        if last {
            break;
        }
    }
    let adler = [
        reader.read_aligned_u8()?,
        reader.read_aligned_u8()?,
        reader.read_aligned_u8()?,
        reader.read_aligned_u8()?,
    ];
    let expected_adler = u32::from_be_bytes(adler);
    if adler32(&output) != expected_adler {
        return Err("PNG zlib checksum mismatch".into());
    }
    if output.len() != expected {
        return Err("PNG scanline size mismatch".into());
    }
    Ok(output)
}

fn dynamic_tables(reader: &mut BitReader<'_>) -> Result<(Huffman, Huffman), String> {
    let literal_count = reader.read_bits(5)? as usize + 257;
    let distance_count = reader.read_bits(5)? as usize + 1;
    let code_count = reader.read_bits(4)? as usize + 4;
    if literal_count > 286 || distance_count > 32 {
        return Err("invalid dynamic Huffman counts".into());
    }
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let mut code_lengths = [0u8; 19];
    for &index in ORDER.iter().take(code_count) {
        code_lengths[index] = reader.read_bits(3)? as u8;
    }
    let code_table = Huffman::new(&code_lengths)?;
    let total = literal_count + distance_count;
    let mut lengths = Vec::with_capacity(total);
    while lengths.len() < total {
        let symbol = code_table.decode(reader)?;
        match symbol {
            0..=15 => lengths.push(symbol as u8),
            16 => {
                let previous = *lengths.last().ok_or("invalid Huffman repeat")?;
                let repeat = reader.read_bits(2)? as usize + 3;
                if lengths.len() + repeat > total {
                    return Err("Huffman repeat overflows table".into());
                }
                lengths.extend(std::iter::repeat_n(previous, repeat));
            }
            17 => {
                let repeat = reader.read_bits(3)? as usize + 3;
                if lengths.len() + repeat > total {
                    return Err("Huffman repeat overflows table".into());
                }
                lengths.extend(std::iter::repeat_n(0, repeat));
            }
            18 => {
                let repeat = reader.read_bits(7)? as usize + 11;
                if lengths.len() + repeat > total {
                    return Err("Huffman repeat overflows table".into());
                }
                lengths.extend(std::iter::repeat_n(0, repeat));
            }
            _ => return Err("invalid code length symbol".into()),
        }
    }
    let literal = Huffman::new(&lengths[..literal_count])?;
    let distance = Huffman::new(&lengths[literal_count..])?;
    Ok((literal, distance))
}

const fn crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut index = 0;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 != 0 {
                (value >> 1) ^ 0xEDB8_8320
            } else {
                value >> 1
            };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}

const CRC_TABLE: [u32; 256] = crc_table();

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc = CRC_TABLE[((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut a = 1u32;
    let mut b = 0u32;
    for chunk in data.chunks(5552) {
        for &byte in chunk {
            a += u32::from(byte);
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    (b << 16) | a
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dimensions_reads_rgb_and_rgba_fixtures() {
        let rgba = std::fs::read("tests/fixtures/sample-image.png").unwrap();
        assert_eq!(dimensions(&rgba), Some((160, 100)));
        let decoded = decode_rgba(&rgba).unwrap();
        assert_eq!((decoded.width, decoded.height), (160, 100));
        assert_eq!(decoded.pixels.len(), 160 * 100 * 4);
        assert!(
            decoded
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] < 255)
        );
        let rgb = std::fs::read("tests/fixtures/sample-rgb.png").unwrap();
        assert_eq!(dimensions(&rgb), Some((64, 48)));
        let decoded = decode_rgba(&rgb).unwrap();
        assert!(
            decoded
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[3] == 255)
        );
    }

    #[test]
    fn rejects_truncated_corrupt_and_unsupported_png() {
        let rgba = std::fs::read("tests/fixtures/sample-image.png").unwrap();
        assert!(decode_rgba(&rgba[..rgba.len() - 5]).is_err());
        let mut corrupt = rgba.clone();
        let last = corrupt.len() - 20;
        corrupt[last] ^= 0x55;
        assert!(decode_rgba(&corrupt).is_err());
        let mut signature = rgba.clone();
        signature[0] = 0;
        assert!(dimensions(&signature).is_none());
        let mut interlace = rgba.clone();
        interlace[28] = 1;
        assert!(dimensions(&interlace).is_none());
    }

    fn chunk(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut crc_data = Vec::new();
        crc_data.extend_from_slice(kind);
        crc_data.extend_from_slice(body);
        let mut out = Vec::new();
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(&crc_data);
        out.extend_from_slice(&crc32(&crc_data).to_be_bytes());
        out
    }

    fn stored_zlib(payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 0x01, 0x01];
        let length = payload.len() as u16;
        out.extend_from_slice(&length.to_le_bytes());
        out.extend_from_slice(&(!length).to_le_bytes());
        out.extend_from_slice(payload);
        out.extend_from_slice(&adler32(payload).to_be_bytes());
        out
    }

    fn expect_error(data: &[u8]) -> String {
        match decode_rgba(data) {
            Ok(_) => panic!("expected PNG decode to fail"),
            Err(error) => error,
        }
    }

    fn rgb_png(width: u32, height: u32, extra: &[u8], idat: &[u8]) -> Vec<u8> {
        let mut out = SIGNATURE.to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        out.extend_from_slice(&chunk(b"IHDR", &ihdr));
        out.extend_from_slice(extra);
        out.extend_from_slice(&chunk(b"IDAT", idat));
        out.extend_from_slice(&chunk(b"IEND", &[]));
        out
    }

    #[test]
    fn decodes_ancillary_chunks_and_rejects_unknown_critical_chunks() {
        let png = rgb_png(
            1,
            1,
            &chunk(b"tEXt", b"Key\0Value"),
            &stored_zlib(&[0, 1, 2, 3]),
        );
        let decoded = decode_rgba(&png).unwrap();
        assert_eq!(decoded.pixels, vec![1, 2, 3, 255]);
        let png = rgb_png(1, 1, &chunk(b"ABCD", &[]), &stored_zlib(&[0, 1, 2, 3]));
        let error = expect_error(&png);
        assert!(error.contains("critical"), "{error}");
    }

    #[test]
    fn rejects_bombs_oversized_dimensions_and_invalid_iend() {
        // A stored deflate block with more bytes than the scanlines need.
        let bomb = rgb_png(1, 1, &[], &stored_zlib(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]));
        let error = expect_error(&bomb);
        assert!(error.contains("exceeds"), "{error}");
        let huge = rgb_png(20_000, 10, &[], &stored_zlib(&[0]));
        let error = expect_error(&huge);
        assert!(error.contains("dimensions"), "{error}");
        let mut bad_end = rgb_png(1, 1, &[], &stored_zlib(&[0, 1, 2, 3]));
        // Replace the final 12-byte IEND with one that carries a body byte.
        bad_end.truncate(bad_end.len() - 12);
        bad_end.extend_from_slice(&chunk(b"IEND", &[0]));
        let error = expect_error(&bad_end);
        assert!(error.contains("IEND"), "{error}");
    }
}
