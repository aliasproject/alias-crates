//! Screenshots: the renderer's pixels as RGBA, secrets painted over, and a
//! PNG writer with uncompressed deflate (no compression crate: the image
//! goes over a local socket, where size barely matters).

use crate::geometry::Rect;

/// A colour as 0xRRGGBB.
pub type Rgb = u32;

/// The renderer's ARGB8888 (B, G, R, A in memory; everything it draws is
/// opaque) as RGBA.
pub fn bgra_to_rgba(px: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(px.len());
    for p in px.as_chunks::<4>().0 {
        out.extend_from_slice(&[p[2], p[1], p[0], 0xff]);
    }
    out
}

/// Paints each rectangle (buffer pixels) over in `fill`, so a password
/// field's text never leaves in a screenshot. Works on the renderer's
/// buffer, before conversion.
pub fn redact(bgra: &mut [u8], width: usize, height: usize, rects: &[Rect], fill: Rgb) {
    let p = [fill as u8, (fill >> 8) as u8, (fill >> 16) as u8, 0xff];
    for r in rects {
        let r = r.round_out();
        let x0 = (r.x.max(0.0) as usize).min(width);
        let x1 = (r.right().max(0.0) as usize).min(width);
        let y0 = (r.y.max(0.0) as usize).min(height);
        let y1 = (r.bottom().max(0.0) as usize).min(height);
        for y in y0..y1 {
            for x in x0..x1 {
                let i = (y * width + x) * 4;
                bgra[i..i + 4].copy_from_slice(&p);
            }
        }
    }
}

fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    for (n, e) in t.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *e = c;
    }
    t
}

fn crc(t: &[u32; 256], parts: &[&[u8]]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for p in parts {
        for &b in *p {
            c = t[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
        }
    }
    c ^ 0xffff_ffff
}

fn chunk(out: &mut Vec<u8>, t: &[u32; 256], kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc(t, &[kind, data]).to_be_bytes());
}

/// The largest stored deflate block.
const BLOCK: usize = 65_535;

/// A zlib stream of stored deflate blocks, written straight into the PNG
/// as the scanlines come, so nothing but the PNG itself is allocated.
struct Stored<'a> {
    out: &'a mut Vec<u8>,
    /// Where the open block's 5-byte header is.
    header: usize,
    /// Bytes in the open block.
    len: usize,
    /// Adler-32, with bytes since its last reduction.
    a: u32,
    b: u32,
    since: usize,
}

impl Stored<'_> {
    fn open(out: &mut Vec<u8>) -> Stored<'_> {
        out.extend_from_slice(&[0x78, 0x01]);
        let header = out.len();
        out.extend_from_slice(&[0; 5]);
        Stored {
            out,
            header,
            len: 0,
            a: 1,
            b: 0,
            since: 0,
        }
    }

    fn close_block(&mut self, last: bool) {
        let len = self.len as u16;
        let h = &mut self.out[self.header..self.header + 5];
        h[0] = u8::from(last);
        h[1..3].copy_from_slice(&len.to_le_bytes());
        h[3..5].copy_from_slice(&(!len).to_le_bytes());
    }

    fn feed(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            if self.len == BLOCK {
                self.close_block(false);
                self.header = self.out.len();
                self.out.extend_from_slice(&[0; 5]);
                self.len = 0;
            }
            let take = (BLOCK - self.len).min(bytes.len());
            for &v in &bytes[..take] {
                self.a += v as u32;
                self.b += self.a;
                self.since += 1;
                // The most bytes before b can overflow.
                if self.since == 5552 {
                    self.a %= 65_521;
                    self.b %= 65_521;
                    self.since = 0;
                }
            }
            self.out.extend_from_slice(&bytes[..take]);
            self.len += take;
            bytes = &bytes[take..];
        }
    }

    fn finish(mut self) {
        self.close_block(true);
        let adler = ((self.b % 65_521) << 16) | (self.a % 65_521);
        self.out.extend_from_slice(&adler.to_be_bytes());
    }
}

/// An 8-bit RGBA PNG of `rgba` (rows packed, top first). The image data is
/// stored, not compressed, and written straight into the PNG: making one
/// holds `rgba` and the PNG, nothing more.
pub fn png(rgba: &[u8], width: usize, height: usize) -> Vec<u8> {
    let t = crc_table();
    let row = width * 4;
    let raw = (row + 1) * height;
    let blocks = raw.div_ceil(BLOCK).max(1);
    let mut out = Vec::with_capacity(8 + 25 + 12 + 2 + raw + 5 * blocks + 4 + 12);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(height as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, &t, b"IHDR", &ihdr);
    // IDAT: its length is filled in once the data is written.
    let idat = out.len();
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(b"IDAT");
    let mut z = Stored::open(&mut out);
    // Scanlines, each led by filter type 0.
    for y in 0..height {
        z.feed(&[0]);
        z.feed(&rgba[y * row..(y + 1) * row]);
    }
    z.finish();
    let data_len = (out.len() - idat - 8) as u32;
    out[idat..idat + 4].copy_from_slice(&data_len.to_be_bytes());
    let crc = crc(&t, &[&out[idat + 4..]]);
    out.extend_from_slice(&crc.to_be_bytes());
    chunk(&mut out, &t, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_and_redacts() {
        // Two pixels: blue-ish then red-ish, in B, G, R, A.
        let mut px = vec![0x30, 0x20, 0x10, 0xff, 0x01, 0x02, 0x03, 0xff];
        redact(&mut px, 2, 1, &[Rect::new(1.0, 0.0, 1.0, 1.0)], 0xaabbcc);
        assert_eq!(
            bgra_to_rgba(&px),
            vec![0x10, 0x20, 0x30, 0xff, 0xaa, 0xbb, 0xcc, 0xff]
        );
        // Rectangles past the edges are clipped, not a panic.
        redact(&mut px, 2, 1, &[Rect::new(-5.0, -5.0, 50.0, 50.0)], 0);
    }

    /// The stored blocks and checksums are right: decode them back.
    #[test]
    fn png_holds_the_pixels() {
        let (w, h) = (130usize, 140usize);
        let rgba: Vec<u8> = (0..w * h * 4).map(|i| (i * 7 % 251) as u8).collect();
        let png = png(&rgba, w, h);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let t = crc_table();
        // Walk the chunks, checking each CRC, and gather IDAT.
        let mut i = 8;
        let mut idat = Vec::new();
        while i < png.len() {
            let len = u32::from_be_bytes(png[i..i + 4].try_into().unwrap()) as usize;
            let kind = &png[i + 4..i + 8];
            let data = &png[i + 8..i + 8 + len];
            let c = u32::from_be_bytes(png[i + 8 + len..i + 12 + len].try_into().unwrap());
            assert_eq!(c, crc(&t, &[kind, data]));
            if kind == b"IDAT" {
                idat.extend_from_slice(data);
            }
            i += 12 + len;
        }
        // Inflate stored blocks.
        let mut raw = Vec::new();
        let mut j = 2;
        loop {
            let last = idat[j] & 1;
            assert_eq!(idat[j] >> 1, 0, "stored");
            let len = u16::from_le_bytes([idat[j + 1], idat[j + 2]]) as usize;
            let nlen = u16::from_le_bytes([idat[j + 3], idat[j + 4]]);
            assert_eq!(!nlen as usize, len);
            raw.extend_from_slice(&idat[j + 5..j + 5 + len]);
            j += 5 + len;
            if last == 1 {
                break;
            }
        }
        let (mut a, mut b) = (1u32, 0u32);
        for &v in &raw {
            a = (a + v as u32) % 65_521;
            b = (b + a) % 65_521;
        }
        assert_eq!(idat[j..], ((b << 16) | a).to_be_bytes(), "Adler-32");
        // Built in place: one allocation, the PNG's own.
        assert_eq!(png.len(), png.capacity());
        assert_eq!(
            super::png(&[], 0, 0).len(),
            super::png(&[], 0, 0).capacity()
        );
        let mut back = Vec::new();
        for y in 0..h {
            let row = &raw[y * (w * 4 + 1)..(y + 1) * (w * 4 + 1)];
            assert_eq!(row[0], 0);
            back.extend_from_slice(&row[1..]);
        }
        assert_eq!(back, rgba);
    }
}
