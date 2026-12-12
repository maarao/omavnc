//! Rectangle decoders for our fixed pixel format (32 bpp little-endian,
//! R<<16 | G<<8 | B), and framebuffer blitting.

use std::io::{self, Cursor as IoCursor, Read};

use flate2::{Decompress, FlushDecompress, Status};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::proto::{ReadExt, violation};
use crate::{Cursor, Framebuffer};

const OPAQUE: u32 = 0xFF00_0000;

/// A decoded rectangle, ready to blit.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Rect {
    Pixels(Vec<u32>),
    Fill(u32),
}

/// Our wire pixel (B, G, R, X) to 0xFFRRGGBB. Also decodes a ZRLE CPIXEL,
/// which is the same minus the unused top byte.
fn pixel32(b: &[u8]) -> u32 {
    OPAQUE | u32::from_le_bytes([b[0], b[1], b[2], 0])
}

/// Tight TPIXEL: always R, G, B.
fn tpixel(b: &[u8]) -> u32 {
    OPAQUE | (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32
}

fn area(w: u16, h: u16) -> usize {
    w as usize * h as usize
}

pub(crate) fn decode_raw<R: Read>(r: &mut R, w: u16, h: u16) -> io::Result<Vec<u32>> {
    let data = r.read_vec(area(w, h) * 4)?;
    Ok(data.as_chunks::<4>().0.iter().map(|p| pixel32(p)).collect())
}

/// Inflate `input` on a persistent zlib stream, consuming all of it. At
/// least `expect` bytes must come out, and no more than `limit`.
fn inflate(
    stream: &mut Decompress,
    input: &[u8],
    expect: usize,
    limit: usize,
) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(expect + 64);
    let mut pos = 0;
    loop {
        if out.capacity() - out.len() < 4096 {
            out.reserve(out.capacity().max(4096));
        }
        let (in0, out0) = (stream.total_in(), out.len());
        let status = stream
            .decompress_vec(&input[pos..], &mut out, FlushDecompress::Sync)
            .map_err(|e| violation(format!("zlib: {e}")))?;
        pos += (stream.total_in() - in0) as usize;
        let progressed = stream.total_in() != in0 || out.len() != out0;
        if out.len() > limit {
            return Err(violation("zlib data inflates too far"));
        }
        if status == Status::StreamEnd
            || !progressed
            || (pos == input.len() && out.capacity() > out.len())
        {
            break;
        }
    }
    if out.len() < expect {
        return Err(violation(format!(
            "zlib data too short ({} of {expect} bytes)",
            out.len()
        )));
    }
    Ok(out)
}

pub(crate) struct Decoders {
    zrle: Decompress,
    tight: [Decompress; 4],
}

impl Default for Decoders {
    fn default() -> Self {
        Self {
            zrle: Decompress::new(true),
            tight: std::array::from_fn(|_| Decompress::new(true)),
        }
    }
}

impl Decoders {
    pub(crate) fn zrle<R: Read>(&mut self, r: &mut R, w: u16, h: u16) -> io::Result<Vec<u32>> {
        let len = r.read_u32()? as usize;
        let data = r.read_vec(len)?;
        // Worst case is plain RLE: 4 bytes a pixel, plus tile headers.
        let limit = area(w, h) * 4 + (1 << 20);
        let raw = inflate(&mut self.zrle, &data, 0, limit)?;
        decode_zrle_tiles(&raw, w as usize, h as usize)
    }

    pub(crate) fn tight<R: Read>(&mut self, r: &mut R, w: u16, h: u16) -> io::Result<Rect> {
        let (w, h) = (w as usize, h as usize);
        let ctl = r.read_u8()?;
        for (i, stream) in self.tight.iter_mut().enumerate() {
            if ctl & (1 << i) != 0 {
                *stream = Decompress::new(true);
            }
        }
        match ctl >> 4 {
            0x8 => Ok(Rect::Fill(tpixel(&r.read_fixed::<3>()?))),
            0x9 => {
                let len = compact_len(r)?;
                let data = r.read_vec(len)?;
                decode_jpeg(&data, w, h).map(Rect::Pixels)
            }
            c if c & 0x8 == 0 => {
                let stream = (c & 0x3) as usize;
                let filter = if c & 0x4 != 0 { r.read_u8()? } else { 0 };
                let pixels = match filter {
                    0 => {
                        let data = self.tight_data(r, stream, w * 3 * h)?;
                        data.as_chunks::<3>()
                            .0
                            .iter()
                            .take(w * h)
                            .map(|p| tpixel(p))
                            .collect()
                    }
                    1 => {
                        let n = r.read_u8()? as usize + 1;
                        let palette: Vec<u32> = r
                            .read_vec(n * 3)?
                            .as_chunks::<3>()
                            .0
                            .iter()
                            .map(|p| tpixel(p))
                            .collect();
                        if n == 2 {
                            let row = w.div_ceil(8);
                            let data = self.tight_data(r, stream, row * h)?;
                            let mut px = Vec::with_capacity(w * h);
                            for y in 0..h {
                                for x in 0..w {
                                    let bit = data[y * row + x / 8] >> (7 - x % 8) & 1;
                                    px.push(palette[bit as usize]);
                                }
                            }
                            px
                        } else {
                            let data = self.tight_data(r, stream, w * h)?;
                            data[..w * h]
                                .iter()
                                .map(|&i| {
                                    palette.get(i as usize).copied().ok_or_else(|| {
                                        violation("Tight palette index out of range")
                                    })
                                })
                                .collect::<io::Result<_>>()?
                        }
                    }
                    2 => {
                        let data = self.tight_data(r, stream, w * 3 * h)?;
                        gradient(&data, w, h)
                    }
                    f => return Err(violation(format!("unknown Tight filter {f}"))),
                };
                Ok(Rect::Pixels(pixels))
            }
            c => Err(violation(format!("unsupported Tight compression {c:#x}"))),
        }
    }

    /// Basic-compression payload: raw when under 12 bytes, else compact
    /// length plus zlib data on the given stream.
    fn tight_data<R: Read>(
        &mut self,
        r: &mut R,
        stream: usize,
        size: usize,
    ) -> io::Result<Vec<u8>> {
        if size < 12 {
            return r.read_vec(size);
        }
        let len = compact_len(r)?;
        let data = r.read_vec(len)?;
        inflate(&mut self.tight[stream], &data, size, size + (1 << 20))
    }
}

fn compact_len<R: Read>(r: &mut R) -> io::Result<usize> {
    let mut len = 0usize;
    for i in 0..3 {
        let b = r.read_u8()?;
        if i == 2 {
            len |= (b as usize) << 14;
            break;
        }
        len |= ((b & 0x7f) as usize) << (7 * i);
        if b & 0x80 == 0 {
            break;
        }
    }
    Ok(len)
}

fn gradient(data: &[u8], w: usize, h: usize) -> Vec<u32> {
    let mut prev = vec![0u8; w * 3];
    let mut cur = vec![0u8; w * 3];
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            for c in 0..3 {
                let up = prev[x * 3 + c] as i32;
                let (left, upleft) = if x > 0 {
                    (cur[(x - 1) * 3 + c] as i32, prev[(x - 1) * 3 + c] as i32)
                } else {
                    (0, 0)
                };
                let pred = (left + up - upleft).clamp(0, 255) as u8;
                cur[x * 3 + c] = pred.wrapping_add(data[(y * w + x) * 3 + c]);
            }
            out.push(tpixel(&cur[x * 3..x * 3 + 3]));
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    out
}

fn decode_jpeg(data: &[u8], w: usize, h: usize) -> io::Result<Vec<u32>> {
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(data), options);
    let rgb = dec
        .decode()
        .map_err(|e| violation(format!("Tight JPEG: {e:?}")))?;
    let info = dec
        .info()
        .ok_or_else(|| violation("Tight JPEG: no header"))?;
    if (info.width as usize, info.height as usize) != (w, h) || rgb.len() < w * h * 3 {
        return Err(violation(format!(
            "Tight JPEG is {}x{}, rectangle is {w}x{h}",
            info.width, info.height
        )));
    }
    Ok(rgb
        .as_chunks::<3>()
        .0
        .iter()
        .take(w * h)
        .map(|p| tpixel(p))
        .collect())
}

fn decode_zrle_tiles(raw: &[u8], w: usize, h: usize) -> io::Result<Vec<u32>> {
    let mut r = IoCursor::new(raw);
    let mut out = vec![OPAQUE; w * h];
    for ty in (0..h).step_by(64) {
        for tx in (0..w).step_by(64) {
            let (tw, th) = ((w - tx).min(64), (h - ty).min(64));
            let tile = zrle_tile(&mut r, tw, th)?;
            for row in 0..th {
                let dst = (ty + row) * w + tx;
                out[dst..dst + tw].copy_from_slice(&tile[row * tw..(row + 1) * tw]);
            }
        }
    }
    Ok(out)
}

fn read_cpixel<R: Read>(r: &mut R) -> io::Result<u32> {
    Ok(pixel32(&r.read_fixed::<3>()?))
}

fn run_length<R: Read>(r: &mut R) -> io::Result<usize> {
    let mut len = 1;
    loop {
        let b = r.read_u8()?;
        len += b as usize;
        if b != 255 {
            return Ok(len);
        }
    }
}

fn zrle_tile<R: Read>(r: &mut R, tw: usize, th: usize) -> io::Result<Vec<u32>> {
    let n = tw * th;
    let sub = r.read_u8()?;
    let mut px = Vec::with_capacity(n);
    match sub {
        0 => {
            for _ in 0..n {
                px.push(read_cpixel(r)?);
            }
        }
        1 => px.resize(n, read_cpixel(r)?),
        2..=16 => {
            let palette: Vec<u32> = (0..sub)
                .map(|_| read_cpixel(r))
                .collect::<io::Result<_>>()?;
            let bits = match sub {
                2 => 1,
                3..=4 => 2,
                _ => 4,
            };
            let row = (tw * bits).div_ceil(8);
            let data = r.read_vec(row * th)?;
            for y in 0..th {
                for x in 0..tw {
                    let bit = x * bits;
                    let idx = data[y * row + bit / 8] >> (8 - bits - bit % 8) & ((1 << bits) - 1);
                    px.push(
                        *palette
                            .get(idx as usize)
                            .ok_or_else(|| violation("ZRLE palette index out of range"))?,
                    );
                }
            }
        }
        128 => {
            while px.len() < n {
                let p = read_cpixel(r)?;
                let len = run_length(r)?;
                if px.len() + len > n {
                    return Err(violation("ZRLE run overflows tile"));
                }
                px.resize(px.len() + len, p);
            }
        }
        130..=255 => {
            let palette: Vec<u32> = (0..sub - 128)
                .map(|_| read_cpixel(r))
                .collect::<io::Result<_>>()?;
            while px.len() < n {
                let b = r.read_u8()?;
                let p = *palette
                    .get((b & 0x7f) as usize)
                    .ok_or_else(|| violation("ZRLE palette index out of range"))?;
                let len = if b & 0x80 != 0 { run_length(r)? } else { 1 };
                if px.len() + len > n {
                    return Err(violation("ZRLE run overflows tile"));
                }
                px.resize(px.len() + len, p);
            }
        }
        s => return Err(violation(format!("invalid ZRLE subencoding {s}"))),
    }
    Ok(px)
}

/// Cursor pseudo-encoding: pixels then a 1-bpp mask, to straight RGBA.
pub(crate) fn decode_cursor<R: Read>(
    r: &mut R,
    hotspot_x: u16,
    hotspot_y: u16,
    w: u16,
    h: u16,
) -> io::Result<Cursor> {
    let (wu, hu) = (w as usize, h as usize);
    let pixels = r.read_vec(wu * hu * 4)?;
    let row = wu.div_ceil(8);
    let mask = r.read_vec(row * hu)?;
    let mut rgba = Vec::with_capacity(wu * hu * 4);
    for y in 0..hu {
        for x in 0..wu {
            let p = &pixels[(y * wu + x) * 4..][..4];
            if mask[y * row + x / 8] >> (7 - x % 8) & 1 != 0 {
                rgba.extend_from_slice(&[p[2], p[1], p[0], 0xFF]);
            } else {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            }
        }
    }
    Ok(Cursor {
        width: w as u32,
        height: h as u32,
        hotspot_x: hotspot_x as u32,
        hotspot_y: hotspot_y as u32,
        rgba,
    })
}

/// Clip a rectangle to the framebuffer: (x, y, w, h) in bounds, or None.
fn clip(fb: &Framebuffer, x: u16, y: u16, w: u16, h: u16) -> Option<(usize, usize, usize, usize)> {
    let (fw, fh) = (fb.width as usize, fb.height as usize);
    let (x, y) = (x as usize, y as usize);
    if x >= fw || y >= fh {
        return None;
    }
    let cw = (w as usize).min(fw - x);
    let ch = (h as usize).min(fh - y);
    (cw > 0 && ch > 0).then_some((x, y, cw, ch))
}

pub(crate) fn blit(fb: &mut Framebuffer, x: u16, y: u16, w: u16, h: u16, rect: &Rect) {
    let Some((cx, cy, cw, ch)) = clip(fb, x, y, w, h) else {
        return;
    };
    let fw = fb.width as usize;
    for row in 0..ch {
        let dst = &mut fb.pixels[(cy + row) * fw + cx..][..cw];
        match rect {
            Rect::Fill(c) => dst.fill(*c),
            Rect::Pixels(src) => dst.copy_from_slice(&src[row * w as usize..][..cw]),
        }
    }
}

pub(crate) fn copy_rect(fb: &mut Framebuffer, sx: u16, sy: u16, x: u16, y: u16, w: u16, h: u16) {
    // Clip both source and destination.
    let Some((_, _, sw, sh)) = clip(fb, sx, sy, w, h) else {
        return;
    };
    let Some((dx, dy, dw, dh)) = clip(fb, x, y, w, h) else {
        return;
    };
    let (cw, ch) = (sw.min(dw), sh.min(dh));
    let (sx, sy) = (sx as usize, sy as usize);
    let fw = fb.width as usize;
    // Copy rows in an order that's safe for overlapping areas.
    let rows: Box<dyn Iterator<Item = usize>> = if dy > sy {
        Box::new((0..ch).rev())
    } else {
        Box::new(0..ch)
    };
    for row in rows {
        let src = (sy + row) * fw + sx;
        fb.pixels.copy_within(src..src + cw, (dy + row) * fw + dx);
    }
}

pub(crate) fn read_copyrect<R: Read>(r: &mut R) -> io::Result<(u16, u16)> {
    Ok((r.read_u16()?, r.read_u16()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compress, Compression, FlushCompress};

    fn fb(w: u32, h: u32) -> Framebuffer {
        Framebuffer {
            width: w,
            height: h,
            pixels: vec![OPAQUE; (w * h) as usize],
            generation: 0,
        }
    }

    /// Compress with a sync flush, as VNC servers do on a persistent stream.
    fn deflate(c: &mut Compress, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() + 1024);
        c.compress_vec(data, &mut out, FlushCompress::Sync).unwrap();
        out
    }

    fn compact(len: usize) -> Vec<u8> {
        let mut v = vec![(len & 0x7f) as u8];
        if len > 0x7f {
            v[0] |= 0x80;
            v.push((len >> 7 & 0x7f) as u8);
            if len > 0x3fff {
                v[1] |= 0x80;
                v.push((len >> 14) as u8);
            }
        }
        v
    }

    #[test]
    fn raw() {
        let data = [0x33, 0x22, 0x11, 0x00, 0xff, 0xee, 0xdd, 0x99];
        let px = decode_raw(&mut &data[..], 2, 1).unwrap();
        assert_eq!(px, vec![0xFF112233, 0xFFDDEEFF]);
        let mut f = fb(3, 2);
        blit(&mut f, 1, 1, 2, 1, &Rect::Pixels(px));
        assert_eq!(
            f.pixels,
            vec![OPAQUE, OPAQUE, OPAQUE, OPAQUE, 0xFF112233, 0xFFDDEEFF]
        );
        // Truncated data is an error.
        assert!(decode_raw(&mut &data[..5], 2, 1).is_err());
    }

    #[test]
    fn blit_clips() {
        let mut f = fb(2, 2);
        blit(&mut f, 1, 1, 2, 2, &Rect::Fill(5));
        assert_eq!(f.pixels, vec![OPAQUE, OPAQUE, OPAQUE, 5]);
        blit(&mut f, 9, 9, 2, 2, &Rect::Fill(6));
    }

    #[test]
    fn copyrect() {
        let mut f = fb(4, 1);
        f.pixels = vec![1, 2, 3, 4];
        let (sx, sy) = read_copyrect(&mut &[0u8, 0, 0, 0][..]).unwrap();
        copy_rect(&mut f, sx, sy, 1, 0, 3, 1);
        assert_eq!(f.pixels, vec![1, 1, 2, 3]);
        let mut f = fb(2, 3);
        f.pixels = vec![1, 2, 3, 4, 5, 6];
        copy_rect(&mut f, 0, 0, 0, 1, 2, 2); // overlapping, downward
        assert_eq!(f.pixels, vec![1, 2, 1, 2, 3, 4]);
        copy_rect(&mut f, 0, 1, 0, 0, 2, 2); // overlapping, upward
        assert_eq!(f.pixels, vec![1, 2, 3, 4, 3, 4]);
    }

    fn zrle_payload(c: &mut Compress, tiles: &[u8]) -> Vec<u8> {
        let z = deflate(c, tiles);
        let mut v = (z.len() as u32).to_be_bytes().to_vec();
        v.extend_from_slice(&z);
        v
    }

    #[test]
    fn zrle_subencodings() {
        // 66x2 rect: two tiles, 64x2 and 2x2.
        let red = [0x00, 0x00, 0xff]; // CPIXEL B, G, R
        let blue = [0xff, 0x00, 0x00];
        let green = [0x00, 0xff, 0x00];
        let (r_, g_, b_) = (0xFFFF0000u32, 0xFF00FF00u32, 0xFF0000FFu32);

        let mut c = Compress::new(Compression::default(), true);
        let mut d = Decoders::default();

        // Solid tile then raw tile.
        let mut t = vec![1];
        t.extend_from_slice(&red);
        t.push(0);
        for p in [blue, green, green, blue] {
            t.extend_from_slice(&p);
        }
        let px = d.zrle(&mut &zrle_payload(&mut c, &t)[..], 66, 2).unwrap();
        assert_eq!(px[0], r_);
        assert_eq!(px[63], r_);
        assert_eq!(&px[64..66], &[b_, g_]);
        assert_eq!(&px[66 + 64..], &[g_, b_]);

        // Packed palette (2 colours, 1 bit) and plain RLE, on the same stream.
        let mut t = vec![2];
        t.extend_from_slice(&red);
        t.extend_from_slice(&blue);
        t.extend_from_slice(&[0b1010_0000, 0b0100_0000]); // 3x2 tile, rows padded
        let px = d.zrle(&mut &zrle_payload(&mut c, &t)[..], 3, 2).unwrap();
        assert_eq!(px, vec![b_, r_, b_, r_, b_, r_]);

        // Packed palette with 4 bits (5 colours).
        let mut t = vec![5];
        for p in [red, blue, green, red, red] {
            t.extend_from_slice(&p);
        }
        t.extend_from_slice(&[0x12, 0x00]); // 3x1: indices 1, 2, 0
        let px = d.zrle(&mut &zrle_payload(&mut c, &t)[..], 3, 1).unwrap();
        assert_eq!(px, vec![b_, g_, r_]);

        // Plain RLE in a 16x19 (304-pixel) tile: 300 green, then 4 red.
        let mut t = vec![128];
        t.extend_from_slice(&green);
        t.extend_from_slice(&[255, 44]); // 1 + 255 + 44 = 300
        t.extend_from_slice(&red);
        t.push(3);
        let px = d.zrle(&mut &zrle_payload(&mut c, &t)[..], 16, 19).unwrap();
        assert!(px[..300].iter().all(|&p| p == g_));
        assert!(px[300..].iter().all(|&p| p == r_));

        // Palette RLE: run of index 1 (len 3), single index 0.
        let mut t = vec![130];
        t.extend_from_slice(&red);
        t.extend_from_slice(&blue);
        t.extend_from_slice(&[0x81, 2, 0x00]);
        let px = d.zrle(&mut &zrle_payload(&mut c, &t)[..], 2, 2).unwrap();
        assert_eq!(px, vec![b_, b_, b_, r_]);

        // Bad subencoding.
        let bad = zrle_payload(&mut c, &[17]);
        assert!(d.zrle(&mut &bad[..], 1, 1).is_err());
    }

    #[test]
    fn tight_fill() {
        let mut d = Decoders::default();
        let data = [0x80, 0x12, 0x34, 0x56];
        assert_eq!(
            d.tight(&mut &data[..], 10, 10).unwrap(),
            Rect::Fill(0xFF123456)
        );
    }

    #[test]
    fn tight_copy_filter() {
        let mut d = Decoders::default();
        // Small (< 12 bytes): 2 pixels uncompressed, no filter id.
        let data = [0x00, 1, 2, 3, 4, 5, 6];
        assert_eq!(
            d.tight(&mut &data[..], 2, 1).unwrap(),
            Rect::Pixels(vec![0xFF010203, 0xFF040506])
        );

        // Compressed on stream 2 with explicit copy filter, twice to check
        // the stream persists, then reset it.
        let mut c = Compress::new(Compression::default(), true);
        let pixels: Vec<u8> = (0..60u8).collect(); // 20 pixels
        let expect: Vec<u32> = pixels.chunks(3).map(tpixel).collect();
        for _ in 0..2 {
            let z = deflate(&mut c, &pixels);
            let mut msg = vec![0x60, 0x00];
            msg.extend(compact(z.len()));
            msg.extend(&z);
            assert_eq!(
                d.tight(&mut &msg[..], 5, 4).unwrap(),
                Rect::Pixels(expect.clone())
            );
        }
        let mut c = Compress::new(Compression::default(), true);
        let z = deflate(&mut c, &pixels);
        let mut msg = vec![0x24];
        msg.extend(compact(z.len()));
        msg.extend(&z);
        assert_eq!(d.tight(&mut &msg[..], 5, 4).unwrap(), Rect::Pixels(expect));
    }

    #[test]
    fn tight_compact_lengths() {
        for len in [0, 1, 127, 128, 16383, 16384, 4_000_000] {
            assert_eq!(compact_len(&mut &compact(len)[..]).unwrap(), len);
        }
    }

    #[test]
    fn tight_palette_filter() {
        let mut d = Decoders::default();
        // Two colours, 1 bpp, 10x2 (2 bytes per row = 4 bytes, uncompressed).
        let mut msg = vec![0x40, 1, 1];
        msg.extend_from_slice(&[0xff, 0, 0, 0, 0, 0xff]);
        msg.extend_from_slice(&[0b1000_0000, 0b0100_0000, 0b0000_0000, 0b0000_0000]);
        let Rect::Pixels(px) = d.tight(&mut &msg[..], 10, 2).unwrap() else {
            panic!()
        };
        let (r_, b_) = (0xFFFF0000, 0xFF0000FF);
        assert_eq!(px[0], b_);
        assert_eq!(px[9], b_);
        assert!(px[1..9].iter().all(|&p| p == r_));
        assert!(px[10..].iter().all(|&p| p == r_));

        // Three colours, 8 bpp, 4x4 = 16 bytes: compressed on stream 1.
        let mut c = Compress::new(Compression::default(), true);
        let idx: Vec<u8> = (0..16).map(|i| (i % 3) as u8).collect();
        let z = deflate(&mut c, &idx);
        let mut msg = vec![0x50, 1, 2];
        msg.extend_from_slice(&[1, 0, 0, 0, 2, 0, 0, 0, 3]);
        msg.extend(compact(z.len()));
        msg.extend(&z);
        let Rect::Pixels(px) = d.tight(&mut &msg[..], 4, 4).unwrap() else {
            panic!()
        };
        let pal = [0xFF010000, 0xFF000200, 0xFF000003];
        assert_eq!(px, idx.iter().map(|&i| pal[i as usize]).collect::<Vec<_>>());
    }

    #[test]
    fn tight_gradient_filter() {
        // Encode a 3x2 image with the gradient predictor.
        let img: [[u8; 3]; 6] = [
            [10, 20, 30],
            [15, 25, 35],
            [200, 100, 50],
            [12, 22, 32],
            [250, 5, 100],
            [0, 0, 0],
        ];
        let (w, h) = (3usize, 2usize);
        let mut enc = Vec::new();
        let at = |x: usize, y: usize, c: usize| i32::from(img[y * w + x][c]);
        for y in 0..h {
            for x in 0..w {
                for (c, &value) in img[y * w + x].iter().enumerate() {
                    let up = if y > 0 { at(x, y - 1, c) } else { 0 };
                    let left = if x > 0 { at(x - 1, y, c) } else { 0 };
                    let ul = if x > 0 && y > 0 {
                        at(x - 1, y - 1, c)
                    } else {
                        0
                    };
                    let pred = (left + up - ul).clamp(0, 255) as u8;
                    enc.push(value.wrapping_sub(pred));
                }
            }
        }
        let mut c = Compress::new(Compression::default(), true);
        let z = deflate(&mut c, &enc);
        let mut msg = vec![0x40, 2];
        msg.extend(compact(z.len()));
        msg.extend(&z);
        let mut d = Decoders::default();
        let Rect::Pixels(px) = d.tight(&mut &msg[..], 3, 2).unwrap() else {
            panic!()
        };
        assert_eq!(px, img.iter().map(|p| tpixel(p)).collect::<Vec<_>>());
    }

    #[test]
    fn tight_jpeg() {
        let (w, h) = (16u16, 8u16);
        let mut rgb = Vec::new();
        for i in 0..(w * h) {
            rgb.extend_from_slice(if i % 16 < 8 {
                &[255, 0, 0]
            } else {
                &[0, 0, 255]
            });
        }
        let mut jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg, 100)
            .encode(&rgb, w, h, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        let mut msg = vec![0x90];
        msg.extend(compact(jpeg.len()));
        msg.extend(&jpeg);
        let mut d = Decoders::default();
        let Rect::Pixels(px) = d.tight(&mut &msg[..], w, h).unwrap() else {
            panic!()
        };
        let near = |p: u32, q: u32| {
            (0..3).all(|s| ((p >> (s * 8)) as u8).abs_diff((q >> (s * 8)) as u8) < 24)
        };
        assert!(near(px[2], 0xFFFF0000), "{:08x}", px[2]);
        assert!(near(px[13], 0xFF0000FF), "{:08x}", px[13]);
        assert!(px.iter().all(|p| p >> 24 == 0xFF));
        // Size mismatch is a protocol error.
        assert!(Decoders::default().tight(&mut &msg[..], 8, 8).is_err());
    }

    #[test]
    fn tight_rejects_unknown() {
        assert!(Decoders::default().tight(&mut &[0xA0u8][..], 1, 1).is_err());
        assert!(
            Decoders::default()
                .tight(&mut &[0x40u8, 7][..], 1, 1)
                .is_err()
        );
    }

    #[test]
    fn cursor_mask() {
        // 3x2 cursor: pixel bytes B, G, R, X.
        let mut data = Vec::new();
        for i in 0..6u8 {
            data.extend_from_slice(&[i, 10 + i, 20 + i, 0]);
        }
        data.extend_from_slice(&[0b1010_0000, 0b0110_0000]);
        let c = decode_cursor(&mut &data[..], 1, 2, 3, 2).unwrap();
        assert_eq!((c.width, c.height, c.hotspot_x, c.hotspot_y), (3, 2, 1, 2));
        assert_eq!(&c.rgba[0..4], &[20, 10, 0, 255]);
        assert_eq!(&c.rgba[4..8], &[0, 0, 0, 0]);
        assert_eq!(&c.rgba[8..12], &[22, 12, 2, 255]);
        assert_eq!(&c.rgba[12..16], &[0, 0, 0, 0]);
        assert_eq!(&c.rgba[16..20], &[24, 14, 4, 255]);
        assert_eq!(&c.rgba[20..24], &[25, 15, 5, 255]);

        let empty = decode_cursor(&mut &[][..], 0, 0, 0, 0).unwrap();
        assert!(empty.rgba.is_empty() && empty.width == 0);
    }
}
