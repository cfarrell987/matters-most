//! Decoding image bytes into display-sized RGBA, frugally:
//!
//! - Non-interlaced PNG streams row by row into an area-averaged output, so
//!   only the output and a few rows are ever held.
//! - JPEG decodes at the smallest DCT scale that still covers the box, then
//!   is area-averaged into it.
//! - Anything else (interlaced PNG, GIF, WebP) is decoded in full under an
//!   allocation limit, then reduced with an integer thumbnail.
//!
//! Every path checks the pixel count from the header before decoding.

use std::io::Cursor;

use image::{DynamicImage, ImageReader, Limits, imageops};
use jpeg_decoder::{CodingProcess, PixelFormat};

use super::Image;

/// Largest width or height the full decode accepts.
const MAX_SIDE: u32 = 16_384;

/// `DecodeLimits::progressive_ceiling` by default: 1.5 GiB.
const PROGRESSIVE_CEILING: u64 = 1536 * 1024 * 1024;

/// Caps on what one decode may cost.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DecodeLimits {
    /// Most source pixels (width x height), checked from the header.
    pub(crate) max_pixels: u64,
    /// Most bytes the full-decode path may allocate.
    pub(crate) fallback_alloc: u64,
    /// An explicit cap on a progressive JPEG sent to the full decode: its
    /// DCT coefficients (2 bytes per sample) plus its output (1 byte per
    /// sample), from the header. zune-jpeg zero-fills the coefficient planes
    /// from the headers alone, outside `fallback_alloc` (which `image`
    /// applies to the output buffer only), so without it a tiny file could
    /// commit over 1.5 GB.
    pub(crate) progressive_ceiling: u64,
}

impl DecodeLimits {
    pub(crate) const DEFAULT: DecodeLimits = DecodeLimits {
        max_pixels: 16_384 * 16_384,
        fallback_alloc: 512 * 1024 * 1024,
        progressive_ceiling: PROGRESSIVE_CEILING,
    };
}

/// Decodes the first frame of `bytes` (format guessed from the content) and
/// downscales it to fit within `max_w` × `max_h`, keeping the aspect ratio.
pub fn decode(bytes: &[u8], max_w: u32, max_h: u32) -> Result<Image, String> {
    decode_with(bytes, max_w, max_h, DecodeLimits::DEFAULT)
}

/// `decode` under explicit `limits`.
pub(crate) fn decode_with(
    bytes: &[u8],
    max_w: u32,
    max_h: u32,
    limits: DecodeLimits,
) -> Result<Image, String> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        png(bytes, max_w, max_h, limits)
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        jpeg(bytes, max_w, max_h, limits)
    } else {
        full(bytes, max_w, max_h, limits)
    }
}

fn check_pixels(width: u32, height: u32, limits: DecodeLimits) -> Result<(), String> {
    if u64::from(width) * u64::from(height) > limits.max_pixels {
        return Err(format!("{width}x{height} image exceeds the pixel limit"));
    }
    Ok(())
}

/// The size `width` x `height` takes when fitted into `max_w` x `max_h`,
/// keeping the aspect ratio; never larger than it is.
fn fit(width: u32, height: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if width <= max_w && height <= max_h {
        return (width, height);
    }
    let scale = f64::min(
        f64::from(max_w) / f64::from(width),
        f64::from(max_h) / f64::from(height),
    );
    let w = ((f64::from(width) * scale).round() as u32).clamp(1, max_w);
    let h = ((f64::from(height) * scale).round() as u32).clamp(1, max_h);
    (w, h)
}

/// Streams a non-interlaced PNG; an interlaced one takes the full decode.
fn png(bytes: &[u8], max_w: u32, max_h: u32, limits: DecodeLimits) -> Result<Image, String> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let header = decoder.read_header_info().map_err(|e| e.to_string())?;
    let (width, height) = (header.width, header.height);
    check_pixels(width, height, limits)?;
    if header.interlaced {
        return full(bytes, max_w, max_h, limits);
    }
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let (color, _) = reader.output_color_type();
    let (out_w, out_h) = fit(width, height, max_w, max_h);
    let mut average = AreaAverage::new((width, height), (out_w, out_h));
    let mut rgba = vec![0u8; width as usize * 4];
    while !average.is_full() {
        let row = reader
            .next_row()
            .map_err(|e| e.to_string())?
            .ok_or("PNG image data ended early")?;
        to_rgba(color, row.data(), &mut rgba)?;
        average.push(&rgba);
    }
    average.finish()
}

/// Expands one 8-bit row of `color` into `out` as RGBA.
fn to_rgba(color: png::ColorType, row: &[u8], out: &mut [u8]) -> Result<(), String> {
    use png::ColorType;
    let pixels = out.chunks_exact_mut(4);
    match color {
        ColorType::Grayscale => {
            for (px, &l) in pixels.zip(row) {
                px.copy_from_slice(&[l, l, l, 255]);
            }
        }
        ColorType::GrayscaleAlpha => {
            for (px, la) in pixels.zip(row.chunks_exact(2)) {
                px.copy_from_slice(&[la[0], la[0], la[0], la[1]]);
            }
        }
        ColorType::Rgb => {
            for (px, rgb) in pixels.zip(row.chunks_exact(3)) {
                px.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
        ColorType::Rgba => out.copy_from_slice(&row[..out.len()]),
        ColorType::Indexed => return Err("PNG palette was not expanded".into()),
    }
    Ok(())
}

/// Decodes a JPEG at a reduced DCT scale, then area-averages it into the
/// box. What jpeg-decoder cannot read within bounded memory (16-bit,
/// lossless, large progressive) or rejects takes the full decode, whose
/// allocation limit then decides, so `image` gets its chance too.
fn jpeg(bytes: &[u8], max_w: u32, max_h: u32, limits: DecodeLimits) -> Result<Image, String> {
    let mut decoder = jpeg_decoder::Decoder::new(bytes);
    let Some(info) = decoder.read_info().ok().and_then(|()| decoder.info()) else {
        // `image` may still read it; the ceiling holds on that path too.
        if let Some((width, height, components, true)) = frame_header(bytes) {
            check_progressive(width, height, components, limits)?;
        }
        return full(bytes, max_w, max_h, limits);
    };
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    check_pixels(width, height, limits)?;
    let channels: usize = match info.pixel_format {
        PixelFormat::L8 => 1,
        PixelFormat::RGB24 => 3,
        PixelFormat::CMYK32 => 4,
        PixelFormat::L16 => return full(bytes, max_w, max_h, limits),
    };
    // jpeg-decoder decodes lossless JPEGs into full-size u16 planes, whatever
    // the scale and unchecked by any limit.
    if info.coding_process == CodingProcess::Lossless {
        return full(bytes, max_w, max_h, limits);
    }
    // A progressive JPEG keeps every DCT coefficient (2 bytes per sample) at
    // full size, whatever the scale. Past this bound (exact without chroma
    // subsampling, an overestimate with it) the full decode decides, unless
    // its coefficients and output together pass the progressive ceiling.
    let samples = u64::from(width) * u64::from(height) * channels as u64;
    if info.coding_process == CodingProcess::DctProgressive && samples * 2 > limits.fallback_alloc {
        check_progressive(width, height, channels as u64, limits)?;
        return full(bytes, max_w, max_h, limits);
    }
    let (out_w, out_h) = fit(width, height, max_w, max_h);
    let ((sw, sh), pixels) = match decode_scaled(&mut decoder, out_w, out_h) {
        Ok(decoded) => decoded,
        Err(error) => {
            tracing::debug!(%error, "jpeg-decoder failed; trying a full decode");
            return full(bytes, max_w, max_h, limits);
        }
    };
    let stride = sw as usize * channels;
    if pixels.len() < stride * sh as usize {
        return Err("JPEG decoded to too few pixels".into());
    }
    let mut average = AreaAverage::new((sw, sh), (out_w, out_h));
    let mut rgba = vec![0u8; sw as usize * 4];
    for row in pixels.chunks_exact(stride).take(sh as usize) {
        let out = rgba.chunks_exact_mut(4).zip(row.chunks_exact(channels));
        for (px, sample) in out {
            let [r, g, b] = match *sample {
                [l] => [l, l, l],
                [r, g, b] => [r, g, b],
                _ => cmyk_to_rgb(sample),
            };
            px.copy_from_slice(&[r, g, b, 255]);
        }
        average.push(&rgba);
    }
    average.finish()
}

/// Refuses a progressive JPEG whose coefficients (2 bytes per sample) and
/// output (1 byte per sample) together pass `limits.progressive_ceiling`.
fn check_progressive(
    width: u32,
    height: u32,
    channels: u64,
    limits: DecodeLimits,
) -> Result<(), String> {
    let samples = u64::from(width) * u64::from(height) * channels;
    if samples * 3 > limits.progressive_ceiling {
        return Err(format!(
            "{width}x{height} progressive JPEG exceeds the decode memory ceiling"
        ));
    }
    Ok(())
}

/// Decodes at the smallest DCT scale covering `out_w` x `out_h` on both
/// sides (never smaller than it); returns the decoded size and its pixels.
fn decode_scaled(
    decoder: &mut jpeg_decoder::Decoder<&[u8]>,
    out_w: u32,
    out_h: u32,
) -> Result<((u32, u32), Vec<u8>), jpeg_decoder::Error> {
    let want = |n: u32| u16::try_from(n).unwrap_or(u16::MAX);
    // `scale` stops at the first scale covering either side.
    let (mut w, mut h) = decoder.scale(want(out_w), want(out_h))?;
    if u32::from(h) < out_h {
        (w, h) = decoder.scale(u16::MAX, want(out_h))?;
    } else if u32::from(w) < out_w {
        (w, h) = decoder.scale(want(out_w), u16::MAX)?;
    }
    if u32::from(w) < out_w || u32::from(h) < out_h {
        // Full size: no side requested is reachable at a reduced scale.
        (w, h) = decoder.scale(u16::MAX, u16::MAX)?;
    }
    Ok(((u32::from(w), u32::from(h)), decoder.decode()?))
}

/// The first frame header found by walking the markers: width, height,
/// component count and whether it is progressive. `None` if there is none
/// before the first scan or the data runs out.
fn frame_header(bytes: &[u8]) -> Option<(u32, u32, u64, bool)> {
    let mut i = 2;
    loop {
        if *bytes.get(i)? != 0xFF {
            return None;
        }
        let marker = *bytes.get(i + 1)?;
        i += 2;
        match marker {
            // Fill byte: the marker code follows.
            0xFF => i -= 1,
            // Standalone markers carry no length.
            0x01 | 0xD0..=0xD8 => {}
            // Start of scan or end of image before any frame header.
            0xD9 | 0xDA => return None,
            // SOF0-SOF15, except DHT (C4), JPG (C8) and DAC (CC).
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                // Length (2), precision (1), height (2), width (2), count (1).
                let header = bytes.get(i..i + 8)?;
                let height = u16::from_be_bytes([header[3], header[4]]);
                let width = u16::from_be_bytes([header[5], header[6]]);
                let progressive = matches!(marker, 0xC2 | 0xC6 | 0xCA | 0xCE);
                return Some((
                    u32::from(width),
                    u32::from(height),
                    u64::from(header[7]),
                    progressive,
                ));
            }
            _ => {
                let length = u16::from_be_bytes([*bytes.get(i)?, *bytes.get(i + 1)?]);
                i += usize::from(length.max(2));
            }
        }
    }
}

/// CMYK (0 = no ink) to RGB, as `image` converted jpeg-decoder's output.
fn cmyk_to_rgb(cmyk: &[u8]) -> [u8; 3] {
    let k = 255 - u16::from(cmyk[3]);
    let channel = |c: u8| ((255 - u16::from(c)) * k / 255) as u8;
    [channel(cmyk[0]), channel(cmyk[1]), channel(cmyk[2])]
}

/// Decodes the first frame in full under `limits.fallback_alloc`, then
/// reduces it with an integer thumbnail.
fn full(bytes: &[u8], max_w: u32, max_h: u32, limits: DecodeLimits) -> Result<Image, String> {
    let reader = || {
        ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| e.to_string())
    };
    let (width, height) = reader()?.into_dimensions().map_err(|e| e.to_string())?;
    check_pixels(width, height, limits)?;
    let mut reader = reader()?;
    let mut caps = Limits::default();
    caps.max_image_width = Some(MAX_SIDE);
    caps.max_image_height = Some(MAX_SIDE);
    caps.max_alloc = Some(limits.fallback_alloc);
    reader.limits(caps);
    let img: DynamicImage = reader.decode().map_err(|e| e.to_string())?;
    let (out_w, out_h) = fit(width, height, max_w, max_h);
    let rgba = if (out_w, out_h) == (width, height) {
        img.into_rgba8()
    } else {
        imageops::thumbnail(&img, out_w, out_h)
    };
    Ok(Image {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw().into(),
    })
}

/// Downscales straight RGBA rows by exact area averaging: each output pixel
/// is the mean of the source area it covers, partial pixels weighted by
/// their overlap, alpha averaged like the colours (as `imageops::thumbnail`
/// does). Holds the output and two rows of `out_w` sums.
///
/// Positions are measured in units of 1/(in x out): source pixel `x` spans
/// `[x * out, (x + 1) * out)` and output pixel `o` spans `[o * in, (o + 1) *
/// in)`, so every overlap is an integer weight.
struct AreaAverage {
    input: (u32, u32),
    output: (u32, u32),
    /// The current source row reduced horizontally: weighted sums per
    /// output channel.
    reduced: Vec<u64>,
    /// Weighted sums of the output row being built.
    sums: Vec<u64>,
    out: Vec<u8>,
    /// Source rows taken so far.
    rows: u32,
}

impl AreaAverage {
    fn new(input: (u32, u32), output: (u32, u32)) -> AreaAverage {
        let scaled = input != output;
        let sums = if scaled { output.0 as usize * 4 } else { 0 };
        AreaAverage {
            input,
            output,
            reduced: vec![0; sums],
            sums: vec![0; sums],
            out: Vec::with_capacity(output.0 as usize * output.1 as usize * 4),
            rows: 0,
        }
    }

    fn is_full(&self) -> bool {
        self.rows >= self.input.1
    }

    /// Takes the next source row: `input.0` RGBA pixels.
    fn push(&mut self, row: &[u8]) {
        let ((in_w, in_h), (out_w, out_h)) = (self.input, self.output);
        let row = &row[..in_w as usize * 4];
        if self.is_full() {
            return;
        }
        self.rows += 1;
        if self.input == self.output {
            self.out.extend_from_slice(row);
            return;
        }
        // Horizontal: each source pixel adds into the one or two output
        // pixels it overlaps.
        self.reduced.fill(0);
        let (step, span) = (u64::from(out_w), u64::from(in_w));
        let (mut o, mut edge, mut start) = (0, span, 0);
        for px in row.chunks_exact(4) {
            let end = start + step;
            add(
                &mut self.reduced[o * 4..o * 4 + 4],
                px,
                end.min(edge) - start,
            );
            if end >= edge {
                o += 1;
                if end > edge {
                    add(&mut self.reduced[o * 4..o * 4 + 4], px, end - edge);
                }
                edge += span;
            }
            start = end;
        }
        // Vertical: the row adds into the one or two output rows it overlaps.
        let (step, span) = (u64::from(out_h), u64::from(in_h));
        let start = u64::from(self.rows - 1) * step;
        let end = start + step;
        let edge = (self.out.len() as u64 / (u64::from(out_w) * 4) + 1) * span;
        accumulate(&mut self.sums, &self.reduced, end.min(edge) - start);
        if end >= edge {
            let total = u64::from(in_w) * u64::from(in_h);
            self.out.extend(
                self.sums
                    .iter()
                    .map(|&sum| ((sum + total / 2) / total) as u8),
            );
            self.sums.fill(0);
            if end > edge {
                accumulate(&mut self.sums, &self.reduced, end - edge);
            }
        }
    }

    fn finish(self) -> Result<Image, String> {
        let (w, h) = self.output;
        if self.out.len() != w as usize * h as usize * 4 {
            return Err("image data ended early".into());
        }
        Ok(Image {
            width: w,
            height: h,
            rgba: self.out.into(),
        })
    }
}

fn add(sums: &mut [u64], px: &[u8], weight: u64) {
    for (sum, &c) in sums.iter_mut().zip(px) {
        *sum += u64::from(c) * weight;
    }
}

fn accumulate(sums: &mut [u64], reduced: &[u64], weight: u64) {
    for (sum, &r) in sums.iter_mut().zip(reduced) {
        *sum += r * weight;
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use image::{ImageFormat, RgbImage, RgbaImage};

    use super::*;

    const SMALL_ALLOC: DecodeLimits = DecodeLimits {
        fallback_alloc: 1024 * 1024,
        ..DecodeLimits::DEFAULT
    };

    const COLOUR: [u8; 4] = [10, 20, 30, 255];

    /// A solid `COLOUR` PNG, not interlaced.
    fn png(width: u32, height: u32) -> Vec<u8> {
        let img = RgbaImage::from_pixel(width, height, image::Rgba(COLOUR));
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }

    /// `raw` as a zlib stream of stored (uncompressed) deflate blocks.
    fn zlib_stored(raw: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 0x01];
        let blocks: Vec<&[u8]> = raw.chunks(65_535).collect();
        for (i, block) in blocks.iter().enumerate() {
            out.push(u8::from(i + 1 == blocks.len()));
            let len = block.len() as u16;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(block);
        }
        let (mut a, mut b) = (1u32, 0u32);
        for &byte in raw {
            a = (a + u32::from(byte)) % 65_521;
            b = (b + a) % 65_521;
        }
        out.extend_from_slice(&((b << 16) | a).to_be_bytes());
        out
    }

    /// A solid `COLOUR` RGBA PNG, Adam7 interlaced, built by hand (the png
    /// crate's encoder does not interlace).
    fn adam7_png(width: u32, height: u32) -> Vec<u8> {
        const PASSES: [(u32, u32, usize, usize); 7] = [
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ];
        let mut raw = Vec::new();
        for (x0, y0, dx, dy) in PASSES {
            let columns = (x0..width).step_by(dx).count();
            if columns == 0 {
                continue;
            }
            // Filter type 0, then the pass's pixels.
            let mut line = vec![0];
            line.extend(COLOUR.repeat(columns));
            for _ in (y0..height).step_by(dy) {
                raw.extend_from_slice(&line);
            }
        }
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 1]);
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        chunk(&mut out, b"IHDR", &ihdr);
        chunk(&mut out, b"IDAT", &zlib_stored(&raw));
        chunk(&mut out, b"IEND", &[]);
        out
    }

    /// A 1x1 PNG whose header claims `w` x `h` (RGBA, interlaced or not).
    fn png_claiming(w: u32, h: u32, interlaced: bool) -> Vec<u8> {
        let mut bytes = png(1, 1);
        // Signature (8), IHDR length (4), "IHDR" (4), then width, height,
        // depth, colour type, compression, filter and interlace method.
        bytes[16..20].copy_from_slice(&w.to_be_bytes());
        bytes[20..24].copy_from_slice(&h.to_be_bytes());
        bytes[28] = u8::from(interlaced);
        let crc = crc32(&bytes[12..29]);
        bytes[29..33].copy_from_slice(&crc.to_be_bytes());
        bytes
    }

    /// SOI and a baseline SOF0 claiming `w` x `h` grayscale, then nothing.
    fn jpeg_claiming(w: u16, h: u16) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08];
        out.extend_from_slice(&h.to_be_bytes());
        out.extend_from_slice(&w.to_be_bytes());
        out.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]);
        out
    }

    /// A lossless (SOF3) JPEG bomb: a header claiming `w` x `h` RGB, a DHT,
    /// an SOS and EOI, with no entropy-coded data. jpeg-decoder would
    /// zero-fill full-size planes for it.
    fn lossless_jpeg_claiming(w: u16, h: u16) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xC3, 0x00, 0x11, 0x08];
        out.extend_from_slice(&h.to_be_bytes());
        out.extend_from_slice(&w.to_be_bytes());
        out.extend_from_slice(&[0x03, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0]);
        // DHT: DC table 0 with one 1-bit code for category 0.
        out.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, 0x00, 1]);
        out.extend_from_slice(&[0; 15]);
        out.push(0);
        // SOS: three components on table 0, predictor 1, no point transform.
        out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x0C, 0x03, 1, 0x00, 2, 0x00, 3, 0x00]);
        out.extend_from_slice(&[1, 0, 0]);
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }

    /// A 64x48 progressive (SOF2) JPEG gradient, made with Pillow.
    const PROGRESSIVE: &[u8] = include_bytes!("testdata/progressive-64x48.jpg");

    fn encode_png(
        (w, h): (u32, u32),
        color: png::ColorType,
        depth: png::BitDepth,
        data: &[u8],
        palette: Option<(&[u8], &[u8])>,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, w, h);
        encoder.set_color(color);
        encoder.set_depth(depth);
        if let Some((plte, trns)) = palette {
            encoder.set_palette(plte.to_vec());
            encoder.set_trns(trns.to_vec());
        }
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(data).unwrap();
        writer.finish().unwrap();
        out
    }

    fn assert_close(ours: &[u8], reference: &[u8], tolerance: u8, what: &str) {
        assert_eq!(ours.len(), reference.len(), "{what}: length");
        for (i, (a, b)) in ours.iter().zip(reference).enumerate() {
            assert!(
                a.abs_diff(*b) <= tolerance,
                "{what}: byte {i} is {a}, reference {b}"
            );
        }
    }

    fn solid(img: &Image) -> bool {
        img.rgba.chunks_exact(4).all(|px| px == COLOUR)
    }

    #[test]
    fn png_streams_without_full_buffer() {
        // A full decode would need 4 MB, past the 1 MiB fallback limit.
        let img = decode_with(&png(1000, 1000), 800, 600, SMALL_ALLOC).unwrap();
        assert_eq!((img.width, img.height), (600, 600));
        assert!(solid(&img));
    }

    #[test]
    fn jpeg_decodes_at_reduced_scale() {
        let img = RgbImage::from_pixel(4000, 3000, image::Rgb([200, 100, 50]));
        let mut bytes = Cursor::new(Vec::new());
        img.write_to(&mut bytes, ImageFormat::Jpeg).unwrap();
        let img = decode_with(bytes.get_ref(), 800, 600, SMALL_ALLOC).unwrap();
        assert_eq!((img.width, img.height), (800, 600));
        assert_eq!(img.rgba.len(), 800 * 600 * 4);
        for px in img.rgba.chunks_exact(4) {
            assert_close(px, &[200, 100, 50, 255], 3, "jpeg colour");
        }
        // Narrow: covering the width at 1/8 leaves the height short, so the
        // scale is chosen again; the output is still exactly `fit`'s size.
        for (w, h) in [(4, 4000), (7, 4003), (4001, 9)] {
            let img = RgbImage::from_pixel(w, h, image::Rgb([200, 100, 50]));
            let mut bytes = Cursor::new(Vec::new());
            img.write_to(&mut bytes, ImageFormat::Jpeg).unwrap();
            let img = decode_with(bytes.get_ref(), 800, 600, SMALL_ALLOC).unwrap();
            assert_eq!((img.width, img.height), fit(w, h, 800, 600), "{w}x{h}");
        }
    }

    #[test]
    fn jpeg_matches_full_decode() {
        let img = RgbImage::from_fn(400, 300, |x, y| {
            image::Rgb([(x / 2) as u8, (y * 255 / 300) as u8, ((x + y) % 256) as u8])
        });
        let mut bytes = Cursor::new(Vec::new());
        img.write_to(&mut bytes, ImageFormat::Jpeg).unwrap();
        let full = image::load_from_memory(bytes.get_ref()).unwrap();
        for (w, h) in [(100, 75), (160, 120), (400, 300)] {
            let ours = decode_with(bytes.get_ref(), w, h, SMALL_ALLOC).unwrap();
            assert_eq!((ours.width, ours.height), (w, h));
            let reference = imageops::thumbnail(&full, w, h);
            // Different IDCTs and scaling: close on average, not exact.
            let diff: u64 = ours
                .rgba
                .iter()
                .zip(reference.as_raw())
                .map(|(a, b)| u64::from(a.abs_diff(*b)))
                .sum();
            let mean = diff as f64 / ours.rgba.len() as f64;
            assert!(mean < 2.0, "{w}x{h}: mean difference {mean}");
        }
    }

    #[test]
    fn lossless_jpeg_takes_full_decode() {
        // Under the pixel cap; jpeg-decoder would commit gigabytes for it.
        let bytes = lossless_jpeg_claiming(16_000, 16_000);
        for limits in [DecodeLimits::DEFAULT, SMALL_ALLOC] {
            let started = Instant::now();
            assert!(decode_with(&bytes, 800, 600, limits).is_err());
            assert!(started.elapsed() < Duration::from_millis(100));
        }
    }

    #[test]
    fn large_progressive_jpeg_takes_full_decode() {
        // 64 x 48 x 3 samples x 2 bytes = 18 KiB of coefficients: over a
        // 16 KiB limit, so the full decode runs, and its 9 KiB of RGB fits.
        let generous = DecodeLimits {
            fallback_alloc: 16 * 1024,
            ..DecodeLimits::DEFAULT
        };
        let img = decode_with(PROGRESSIVE, 32, 24, generous).unwrap();
        assert_eq!((img.width, img.height), (32, 24));
        let full = image::load_from_memory(PROGRESSIVE).unwrap();
        assert_close(
            &img.rgba,
            imageops::thumbnail(&full, 32, 24).as_raw(),
            0,
            "progressive",
        );
        // At the progressive ceiling exactly (18 KiB of coefficients plus
        // 9 KiB of output) the full decode still runs; a byte under, the
        // ceiling refuses it.
        let at_ceiling = DecodeLimits {
            progressive_ceiling: 64 * 48 * 3 * 3,
            ..generous
        };
        let img = decode_with(PROGRESSIVE, 32, 24, at_ceiling).unwrap();
        assert_eq!((img.width, img.height), (32, 24));
        let under = DecodeLimits {
            progressive_ceiling: 64 * 48 * 3 * 3 - 1,
            ..generous
        };
        let err = decode_with(PROGRESSIVE, 32, 24, under).unwrap_err();
        assert!(err.contains("ceiling"), "{err}");
        // Under a 4 KiB limit the full decode refuses it.
        let tiny = DecodeLimits {
            fallback_alloc: 4 * 1024,
            ..DecodeLimits::DEFAULT
        };
        let err = decode_with(PROGRESSIVE, 32, 24, tiny).unwrap_err();
        assert!(err.to_lowercase().contains("limit"), "{err}");
        // Within the bound, jpeg-decoder decodes it at a reduced scale.
        let img = decode_with(PROGRESSIVE, 32, 24, DecodeLimits::DEFAULT).unwrap();
        assert_eq!((img.width, img.height), (32, 24));
    }

    /// SOI and a progressive SOF2 claiming `w` x `h` RGB, then nothing.
    fn progressive_jpeg_claiming(w: u16, h: u16) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xC2, 0x00, 0x11, 0x08];
        out.extend_from_slice(&h.to_be_bytes());
        out.extend_from_slice(&w.to_be_bytes());
        out.extend_from_slice(&[0x03, 1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0]);
        out
    }

    #[test]
    fn progressive_ceiling_refuses_from_header() {
        // Under the pixel cap, but 15000 x 15000 x 3 samples need 1.35 GB of
        // coefficients plus 675 MB of output: past the 1.5 GiB ceiling.
        const _: () = assert!(15_000 * 15_000 <= DecodeLimits::DEFAULT.max_pixels);
        const _: () = assert!(15_000 * 15_000 * 3 * 3 > DecodeLimits::DEFAULT.progressive_ceiling);
        let bytes = progressive_jpeg_claiming(15_000, 15_000);
        let started = Instant::now();
        let err = decode(&bytes, 800, 600).unwrap_err();
        assert!(started.elapsed() < Duration::from_millis(100));
        assert!(err.contains("ceiling"), "{err}");
    }

    #[test]
    fn progressive_ceiling_applies_when_jpeg_decoder_rejects_header() {
        // Quantization table index 4: jpeg-decoder refuses the frame header,
        // so the file would go straight to the full decode.
        let mut bytes = progressive_jpeg_claiming(15_000, 15_000);
        for tq in [14, 17, 20] {
            bytes[tq] = 4;
        }
        let mut decoder = jpeg_decoder::Decoder::new(&bytes[..]);
        assert!(decoder.read_info().is_err());
        let started = Instant::now();
        let err = decode(&bytes, 800, 600).unwrap_err();
        assert!(started.elapsed() < Duration::from_millis(100));
        assert!(err.contains("ceiling"), "{err}");
        // A frame header within the ceiling is left to the full decode.
        assert_eq!(frame_header(&bytes), Some((15_000, 15_000, 3, true)));
        assert_eq!(
            frame_header(&jpeg_claiming(10, 20)),
            Some((10, 20, 1, false))
        );
        assert_eq!(frame_header(&[0xFF, 0xD8, 0xFF]), None);
    }

    #[test]
    fn animated_gif_first_frame() {
        use image::codecs::gif::GifEncoder;
        use image::{Delay, Frame};
        let red = [200, 0, 0, 255];
        let frame = |px: [u8; 4]| {
            let img = RgbaImage::from_pixel(40, 30, image::Rgba(px));
            Frame::from_parts(img, 0, 0, Delay::from_numer_denom_ms(100, 1))
        };
        let mut bytes = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut bytes);
            encoder
                .encode_frames([frame(red), frame([0, 0, 200, 255])])
                .unwrap();
        }
        assert!(bytes.starts_with(b"GIF8"));
        let img = decode(&bytes, 20, 15).unwrap();
        assert_eq!((img.width, img.height), (20, 15));
        assert!(img.rgba.chunks_exact(4).all(|px| px == red), "not frame 1");
    }

    #[test]
    fn cmyk_converts_like_image() {
        assert_eq!(cmyk_to_rgb(&[0, 0, 0, 0]), [255, 255, 255]);
        assert_eq!(cmyk_to_rgb(&[0, 0, 0, 255]), [0, 0, 0]);
        assert_eq!(cmyk_to_rgb(&[255, 0, 0, 0]), [0, 255, 255]);
        assert_eq!(cmyk_to_rgb(&[0, 128, 0, 51]), [204, 101, 204]);
    }

    #[test]
    fn interlaced_png_uses_fallback() {
        let bytes = adam7_png(1000, 1000);
        let img = decode_with(&bytes, 800, 600, DecodeLimits::DEFAULT).unwrap();
        assert_eq!((img.width, img.height), (600, 600));
        assert!(solid(&img));
        let err = decode_with(&bytes, 800, 600, SMALL_ALLOC).unwrap_err();
        assert!(err.to_lowercase().contains("limit"), "{err}");
    }

    #[test]
    fn pixel_cap_rejects_from_header() {
        for (what, bytes) in [
            ("png", png_claiming(60_000, 60_000, false)),
            ("interlaced png", png_claiming(60_000, 60_000, true)),
            ("jpeg", jpeg_claiming(60_000, 60_000)),
        ] {
            let started = Instant::now();
            let err = decode(&bytes, 800, 600).unwrap_err();
            assert!(started.elapsed() < Duration::from_millis(100), "{what}");
            assert!(err.to_lowercase().contains("pixel limit"), "{what}: {err}");
        }
        // Within 16384 on each side is not enough when the area is over.
        let err = decode(&png_claiming(16_384, 16_385, false), 800, 600).unwrap_err();
        assert!(err.to_lowercase().contains("pixel limit"), "{err}");
    }

    #[test]
    fn png_colour_types_match_full_decode() {
        use png::{BitDepth, ColorType};
        let (w, h) = (40u32, 30u32);
        let sample = |x: u32, y: u32, c: u32| ((x * 37 + y * 101 + c * 59) % 256) as u8;
        let samples = |channels: u32| -> Vec<u8> {
            (0..h)
                .flat_map(|y| (0..w).flat_map(move |x| (0..channels).map(move |c| (x, y, c))))
                .map(|(x, y, c)| sample(x, y, c))
                .collect()
        };
        let plte: Vec<u8> = (0..16u8)
            .flat_map(|i| [i * 16, 255 - i * 9, i * 5])
            .collect();
        let trns: Vec<u8> = (0..16u8).map(|i| 255 - i * 13).collect();
        let indices: Vec<u8> = samples(1).iter().map(|v| v % 16).collect();
        let rgba16: Vec<u8> = samples(8);
        let cases = [
            (
                "gray",
                ColorType::Grayscale,
                BitDepth::Eight,
                samples(1),
                None,
            ),
            (
                "gray+alpha",
                ColorType::GrayscaleAlpha,
                BitDepth::Eight,
                samples(2),
                None,
            ),
            (
                "palette+tRNS",
                ColorType::Indexed,
                BitDepth::Eight,
                indices,
                Some((&plte[..], &trns[..])),
            ),
            ("rgb", ColorType::Rgb, BitDepth::Eight, samples(3), None),
            ("rgba", ColorType::Rgba, BitDepth::Eight, samples(4), None),
            ("rgba16", ColorType::Rgba, BitDepth::Sixteen, rgba16, None),
        ];
        for (what, color, depth, data, palette) in cases {
            let bytes = encode_png((w, h), color, depth, &data, palette);
            let full = image::load_from_memory(&bytes).unwrap();

            let ours = decode_with(&bytes, 20, 15, SMALL_ALLOC).unwrap();
            assert_eq!((ours.width, ours.height), (20, 15), "{what}");
            let reference = imageops::thumbnail(&full, 20, 15);
            assert_close(&ours.rgba, reference.as_raw(), 1, what);

            let ours = decode_with(&bytes, 64, 64, SMALL_ALLOC).unwrap();
            assert_eq!((ours.width, ours.height), (w, h), "{what}");
            // 16-bit samples are stripped to their high byte, where `image`
            // rounds (v / 257): at most 1 apart.
            let tolerance = u8::from(depth == BitDepth::Sixteen);
            assert_close(&ours.rgba, full.to_rgba8().as_raw(), tolerance, what);
        }
    }

    #[test]
    fn small_images_are_not_upscaled() {
        let img = decode(&png(64, 48), 800, 600).unwrap();
        assert_eq!((img.width, img.height), (64, 48));
        assert_eq!(img.rgba.len(), 64 * 48 * 4);
        assert!(solid(&img));
    }

    #[test]
    fn decode_downscales_into_box() {
        let img = decode(&png(1600, 1200), 800, 600).unwrap();
        assert_eq!((img.width, img.height), (800, 600));
        assert!(solid(&img));
        // A wide image is bounded by the width.
        let img = decode(&png(2000, 100), 800, 600).unwrap();
        assert_eq!((img.width, img.height), (800, 40));
        // Not a whole-number ratio: still solid, no edge darkening.
        let img = decode(&png(1000, 750), 800, 600).unwrap();
        assert_eq!((img.width, img.height), (800, 600));
        assert!(solid(&img));
    }

    #[test]
    fn decode_rejects_garbage() {
        assert!(decode(b"<html>not an image</html>", 800, 600).is_err());
        assert!(decode(&[], 800, 600).is_err());
        // Real signatures with the rest cut off.
        assert!(decode(&png(10, 10)[..30], 800, 600).is_err());
        assert!(decode(&png(10, 10)[..60], 800, 600).is_err());
        assert!(decode(&jpeg_claiming(10, 10), 800, 600).is_err());
    }

    #[test]
    fn decode_rejects_over_alloc_limit() {
        // Under the pixel cap, but 12000 x 12000 RGBA is past 512 MiB, and
        // interlacing sends it down the full-decode path.
        const _: () = assert!(12_000 * 12_000 * 4 > DecodeLimits::DEFAULT.fallback_alloc);
        const _: () = assert!(12_000 * 12_000 <= DecodeLimits::DEFAULT.max_pixels);
        let err = decode(&png_claiming(12_000, 12_000, true), 800, 600).unwrap_err();
        assert!(err.to_lowercase().contains("limit"), "{err}");
    }
}
