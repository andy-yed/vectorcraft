//! TIFF export (baseline TIFF 6.0): little-endian (`II`) or big-endian (`MM`), strips of about
//! 8 KiB stored as they are, LZW-compressed (weezl, with TIFF's early code-size switch) or
//! PackBits; black and white, grey, RGB or CMYK (separated, ink amounts) samples with an optional
//! unassociated alpha channel, the resolution and an embedded colour profile. [`write`] is the one
//! TIFF writer: raster exports ([`encode`]) and EPS previews both use it.

use std::borrow::Cow;

use vectorcraft_color::cms;

use super::jpeg::{self, ColorModel};
use super::on_white;
use crate::Rendered;

/// The order of the bytes in the file's numbers (the samples are bytes either way).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ByteOrder {
    /// Least significant byte first (`II`).
    #[default]
    Little,
    /// Most significant byte first (`MM`).
    Big,
}

impl ByteOrder {
    pub const ALL: [ByteOrder; 2] = [ByteOrder::Little, ByteOrder::Big];

    pub fn id(self) -> &'static str {
        match self {
            ByteOrder::Little => "little",
            ByteOrder::Big => "big",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ByteOrder::Little => "Little-endian (II)",
            ByteOrder::Big => "Big-endian (MM)",
        }
    }

    /// By id or label, ignoring case; also by the file's marker (`ii`, `mm`) and the platforms the
    /// orders are known by (`ibm`, `mac`).
    pub fn from_id(s: &str) -> Option<Self> {
        let s = s.to_ascii_lowercase();
        match s.as_str() {
            "ii" | "ibm" | "pc" | "intel" => Some(ByteOrder::Little),
            "mm" | "mac" | "motorola" => Some(ByteOrder::Big),
            _ => Self::ALL.into_iter().find(|o| o.id() == s || o.label().eq_ignore_ascii_case(&s)),
        }
    }

    fn u16(self, v: u16) -> [u8; 2] {
        match self {
            ByteOrder::Little => v.to_le_bytes(),
            ByteOrder::Big => v.to_be_bytes(),
        }
    }

    fn u32(self, v: u32) -> [u8; 4] {
        match self {
            ByteOrder::Little => v.to_le_bytes(),
            ByteOrder::Big => v.to_be_bytes(),
        }
    }
}

/// How the strips are compressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
    None,
    Lzw,
    /// Run lengths, each row on its own.
    PackBits,
}

impl Compression {
    fn code(self) -> u16 {
        match self {
            Compression::None => 1,
            Compression::Lzw => 5,
            Compression::PackBits => 32773,
        }
    }
}

/// What the samples mean.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Photometric {
    /// Grey or bilevel, 0 is white (a set bit is black).
    WhiteIsZero,
    /// Grey, 0 is black.
    BlackIsZero,
    Rgb,
    /// Ink amounts, 0 is no ink (CMYK).
    Separated,
}

impl Photometric {
    fn code(self) -> u16 {
        match self {
            Photometric::WhiteIsZero => 0,
            Photometric::BlackIsZero => 1,
            Photometric::Rgb => 2,
            Photometric::Separated => 5,
        }
    }
}

/// The pixels [`write`] stores.
pub struct Image<'a> {
    pub width: u32,
    pub height: u32,
    /// Rows of samples, `bits` per sample, each row starting on a byte.
    pub data: &'a [u8],
    pub photometric: Photometric,
    /// Samples per pixel, the alpha one included.
    pub samples: u16,
    /// Bits per sample: 1 or 8.
    pub bits: u16,
    /// The last sample is unassociated alpha.
    pub alpha: bool,
}

/// The printing plates a separated (DeviceN) TIFF's samples stand for, by name in the channels'
/// order. `null` leaves a separated TIFF the plain CMYK of [`encode_samples`]; some plates mark a
/// DeviceN file (see [`encode_device_n`]) whose channels number the plates, but — like the files
/// Photoshop and Illustrator write — no `InkSet`/`InkNames`/`NumberOfInks` tags are emitted: the
/// plates only carry a conventional name (retained for tooling that reads it) and their count.
pub struct InkPlate<'a> {
    /// A conventional ink name (a process name or a spot swatch name), kept as metadata.
    pub name: &'a str,
    /// The ink's CMYK colour (each 0..255), for the spot plates (the files Photoshop and
    /// Illustrator write carry the swatch colours in the IRB). `None` for the process plates.
    pub cmyk: Option<[u8; 4]>,
}

/// How [`write`] stores the pixels and what else goes in the file.
pub struct Layout<'a> {
    pub byte_order: ByteOrder,
    pub compression: Compression,
    /// Pixels per inch.
    pub ppi: f64,
    /// A colour profile to embed.
    pub icc: Option<&'a [u8]>,
    /// The plates by channel, the number of samples aside. `None`/empty: plain CMYK (`InkSet: 1`).
    pub plates: Option<&'a [InkPlate<'a>]>,
}

/// Uncompressed bytes per strip (the size the TIFF specification recommends).
const STRIP_BYTES: usize = 8 << 10;

/// A field's values.
enum Values {
    Ascii(Vec<u8>),
    Short(Vec<u16>),
    Long(Vec<u32>),
    Rational(u32, u32),
    Undefined(Vec<u8>),
}

impl Values {
    /// Field type and count.
    fn kind(&self) -> (u16, usize) {
        match self {
            Values::Ascii(v) => (2, v.len()),
            Values::Short(v) => (3, v.len()),
            Values::Long(v) => (4, v.len()),
            Values::Rational(..) => (5, 1),
            Values::Undefined(v) => (7, v.len()),
        }
    }

    /// Size in bytes.
    fn len(&self) -> usize {
        match self {
            Values::Ascii(v) | Values::Undefined(v) => v.len(),
            Values::Short(v) => v.len() * 2,
            Values::Long(v) => v.len() * 4,
            Values::Rational(..) => 8,
        }
    }

    fn bytes(&self, o: ByteOrder) -> Vec<u8> {
        match self {
            Values::Ascii(v) | Values::Undefined(v) => v.clone(),
            Values::Short(v) => v.iter().flat_map(|x| o.u16(*x)).collect(),
            Values::Long(v) => v.iter().flat_map(|x| o.u32(*x)).collect(),
            Values::Rational(n, d) => [o.u32(*n), o.u32(*d)].concat(),
        }
    }
}

/// Write `img` as a TIFF file: header, the image file directory, the values too long for it, then
/// the strips.
pub fn write(img: &Image, l: &Layout) -> Result<Vec<u8>, String> {
    let too_large = || "the image is too large for TIFF (at most 4 GB): lower the resolution".to_string();
    let (w, h) = (img.width as usize, img.height as usize);
    let row = (w * usize::from(img.samples) * usize::from(img.bits)).div_ceil(8);
    if w == 0 || h == 0 || !matches!(img.bits, 1 | 8) || img.samples == 0 || row.checked_mul(h) != Some(img.data.len()) {
        return Err("TIFF encoding failed: the pixel buffer doesn't match the image size".into());
    }
    let rows_per_strip = (STRIP_BYTES / row).clamp(1, h);
    let mut strips: Vec<u8> = Vec::with_capacity(img.data.len() / 2);
    let mut offsets = vec![];
    for strip in img.data.chunks(rows_per_strip * row) {
        offsets.push(strips.len());
        match l.compression {
            Compression::None => strips.extend_from_slice(strip),
            Compression::Lzw => {
                let lzw = weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
                    .encode(strip)
                    .map_err(|e| format!("TIFF encoding failed: {e}"))?;
                strips.extend(lzw);
            }
            Compression::PackBits => strip.chunks(row).for_each(|r| packbits(r, &mut strips)),
        }
        // Strips start on a word boundary.
        if strips.len() % 2 == 1 {
            strips.push(0);
        }
    }
    let counts: Vec<usize> = offsets.iter().zip(offsets.iter().skip(1).chain([&strips.len()])).map(|(a, b)| b - a).collect();
    let mut fields: Vec<(u16, Values)> = vec![
        (256, Values::Long(vec![img.width])),
        (257, Values::Long(vec![img.height])),
        (258, Values::Short(vec![img.bits; usize::from(img.samples)])),
        (259, Values::Short(vec![l.compression.code()])),
        (262, Values::Short(vec![img.photometric.code()])),
        // StripOffsets: filled in once the directory's size is known.
        (273, Values::Long(vec![0; offsets.len()])),
        (277, Values::Short(vec![img.samples])),
        (278, Values::Long(vec![rows_per_strip as u32])),
        (279, Values::Long(counts.iter().map(|c| u32::try_from(*c).unwrap_or(u32::MAX)).collect())),
        (282, resolution(l.ppi)),
        (283, resolution(l.ppi)),
        // Chunky: the samples of a pixel together.
        (284, Values::Short(vec![1])),
        // Inches.
        (296, Values::Short(vec![2])),
        (305, Values::Ascii(b"VectorCraft\0".to_vec())),
    ];
    if img.photometric == Photometric::Separated {
        // InkSet: CMYK. A DeviceN file (spot inks on top of the process inks) still sets plain
        // CMYK — matching Photoshop/AI output, which likewise carries no InkSet/NumberOfInks and
        // describes the extra channels by an InkNames tag and a Photoshop IRB of swatch colours.
        fields.push((332, Values::Short(vec![1])));
        if let Some(plates) = l.plates {
            // The plates by name, in the channels' order: the four process inks first.
            fields.push((333, Values::Ascii(ink_names(plates))));
            // Photoshop recognises spot channels by the private IRB (resID 1006 swatch names, 1013
            // and 1077 swatch colours, 1045 Unicode names) and by *no* ExtraSamples tag — one
            // makes it open the file's extra channels as plain alpha. So none is written here.
            fields.push((34377, Values::Undefined(photoshop_irb(plates))));
        }
    }
    if img.alpha {
        // Unassociated alpha.
        fields.push((338, Values::Short(vec![2])));
    }
    if let Some(icc) = l.icc {
        fields.push((34675, Values::Undefined(icc.to_vec())));
    }
    // Header, directory (count, 12-byte entries, next directory), longer values, strips.
    let dir_len = 2 + fields.len() * 12 + 4;
    let extra_len: usize = fields.iter().map(|(_, v)| v.len()).filter(|n| *n > 4).map(|n| n.next_multiple_of(2)).sum();
    let strip_at = 8 + dir_len + extra_len;
    let end = strip_at.checked_add(strips.len()).filter(|n| u32::try_from(*n).is_ok()).ok_or_else(too_large)?;
    if let Some((_, Values::Long(v))) = fields.iter_mut().find(|(tag, _)| *tag == 273) {
        *v = offsets.iter().map(|o| (strip_at + o) as u32).collect();
    }
    let o = l.byte_order;
    let mut out = Vec::with_capacity(end);
    out.extend_from_slice(if o == ByteOrder::Little { b"II" } else { b"MM" });
    out.extend(o.u16(42));
    out.extend(o.u32(8));
    out.extend(o.u16(fields.len() as u16));
    let mut extra = Vec::with_capacity(extra_len);
    for (tag, v) in &fields {
        let (ty, count) = v.kind();
        let mut bytes = v.bytes(o);
        out.extend(o.u16(*tag));
        out.extend(o.u16(ty));
        out.extend(o.u32(u32::try_from(count).map_err(|_| too_large())?));
        if bytes.len() <= 4 {
            // Left-justified in the value field.
            bytes.resize(4, 0);
            out.extend(bytes);
        } else {
            out.extend(o.u32((8 + dir_len + extra.len()) as u32));
            extra.extend(&bytes);
            if bytes.len() % 2 == 1 {
                extra.push(0);
            }
        }
    }
    out.extend(o.u32(0));
    out.extend(extra);
    out.extend(strips);
    Ok(out)
}

/// The plates' names as an ASCII `InkNames` value: the process inks `Cyan\0Magenta\0Yellow\0Black\0`
/// then every spot ink, each NUL-terminated and the whole list NUL-terminated — the same tag
/// Photoshop and Illustrator write for a DeviceN TIFF.
fn ink_names<'a>(plates: &[InkPlate<'a>]) -> Vec<u8> {
    static PROCESS: [&str; 4] = ["Cyan", "Magenta", "Yellow", "Black"];
    let mut out = process_names();
    for p in &plates[PROCESS.len().min(plates.len())..] {
        out.extend_from_slice(p.name.as_bytes());
        out.push(0);
    }
    out
}

/// The process-ink names as bytes with trailing NULs.
fn process_names() -> Vec<u8> {
    let mut out = Vec::new();
    for n in ["Cyan", "Magenta", "Yellow", "Black"] {
        out.extend_from_slice(n.as_bytes());
        out.push(0);
    }
    out
}

/// The Photoshop Image Resource Block (tag 34377) carrying the spot swatches' names and colours, so
/// Photoshop opens the DeviceN TIFF's extra channels as spot inks (named, tinted) instead of plain
/// alpha. Four resources, each `8BIM` + `id` + `namelen` + `name`(even) + `datalen` + `data`(even):
/// 1006 Alpha Names (GBK, length-prefixed per name), 1013 Display Info (spot CMYK per name), 1045
/// Unicode Alpha Names (UTF-16), 1077 Display Info 2 (spot preview colour). The CMYK-value bytes
/// mirror what Adobe's own export writes (tested against Photoshop-opened reference files).
fn photoshop_irb<'a>(plates: &[InkPlate<'a>]) -> Vec<u8> {
    let spots: Vec<&InkPlate> = plates.iter().skip(4.min(plates.len())).filter(|p| p.cmyk.is_some()).collect();
    if spots.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    // 1006: Alpha Names — one length-prefixed Pascal name per spot, GBK.
    let mut alpha = Vec::new();
    for p in &spots {
        let gbk = crate::encode::gbk(p.name);
        let n = gbk.len().min(0xFF);
        alpha.push(n as u8);
        alpha.extend(&gbk[..n]);
    }
    irb_resource(&mut out, 1006, &alpha);
    // 1013: Display Info — header (1, n), then per spot: version 2, CMYK u16 (0..65535), opacity 0,
    // kind 2 (spot), padding 0.
    let mut display = Vec::new();
    display.extend(1u16.to_be_bytes());
    display.extend((spots.len() as u16).to_be_bytes());
    for p in &spots {
        let c = p.cmyk.unwrap().map(|v| u16::from(v) * 257);
        display.extend(2u16.to_be_bytes());
        display.extend(c[0].to_be_bytes());
        display.extend(c[1].to_be_bytes());
        display.extend(c[2].to_be_bytes());
        display.extend(c[3].to_be_bytes());
        display.extend(0u16.to_be_bytes()); // opacity
        display.push(2); // kind = spot
        display.push(0); // padding
    }
    irb_resource(&mut out, 1013, &display);
    // 1045: Unicode Alpha Names — count of UTF-16 code units, then each name + NUL in UTF-16BE.
    let mut count = 0u32;
    for p in &spots {
        count += p.name.encode_utf16().count() as u32 + 1;
    }
    let mut unicode = Vec::new();
    unicode.extend(count.to_be_bytes());
    for p in &spots {
        for u in p.name.encode_utf16() {
            unicode.extend(u.to_be_bytes());
        }
        unicode.extend(&[0, 0]);
    }
    irb_resource(&mut out, 1045, &unicode);
    // 1077: Display Info 2 — version 1, then per spot: CS=2 (CMYK), the inverse CMYK u16, a u16
    // zero pad, then kind=2 (spot) byte; 13 bytes each.
    let mut disp2 = Vec::new();
    disp2.extend(1u32.to_be_bytes());
    for p in &spots {
        let c = p.cmyk.unwrap().map(|v| (255 - u16::from(v)) * 257);
        disp2.extend(2u16.to_be_bytes());
        disp2.extend(c[0].to_be_bytes());
        disp2.extend(c[1].to_be_bytes());
        disp2.extend(c[2].to_be_bytes());
        disp2.extend(c[3].to_be_bytes());
        disp2.extend(0u16.to_be_bytes()); // zero
        disp2.push(2); // kind = spot
    }
    irb_resource(&mut out, 1077, &disp2);
    out
}

/// Append one `8BIM` resource to `buf` — id, empty name (length 0, already even), then the data
/// with a 4-byte length and odd-length data padded — as the TIFF's Photoshop IRB (tag 34377).
fn irb_resource(buf: &mut Vec<u8>, id: u16, data: &[u8]) {
    buf.extend_from_slice(b"8BIM");
    buf.extend(id.to_be_bytes());
    buf.push(0); // name length
    // The name field is (length byte + name) padded to an even length; with an empty name its
    // length + pad is 2 bytes, so a pad byte follows the length before the data length.
    buf.push(0);
    buf.extend((data.len() as u32).to_be_bytes());
    buf.extend_from_slice(data);
    if data.len() % 2 == 1 {
        buf.push(0);
    }
}

/// A resolution as a rational, to a hundredth of a pixel per inch.
fn resolution(ppi: f64) -> Values {
    let ppi = if ppi.is_finite() && ppi > 0.0 { ppi } else { 72.0 };
    if ppi.fract() == 0.0 && ppi <= u32::MAX as f64 {
        return Values::Rational(ppi as u32, 1);
    }
    Values::Rational((ppi * 100.0).round().clamp(1.0, u32::MAX as f64) as u32, 100)
}

/// `data` run-length encoded (PackBits: what TIFF's compression 32773 and PostScript's
/// `RunLengthDecode` read), without an end marker.
pub fn packbits(data: &[u8], out: &mut Vec<u8>) {
    let mut i = 0;
    while i < data.len() {
        let Some(&b) = data.get(i) else { break };
        let run = data.get(i..).map_or(1, |rest| rest.iter().take(128).take_while(|x| **x == b).count());
        if run >= 3 {
            out.push((257 - run) as u8);
            out.push(b);
            i += run;
            continue;
        }
        // Literal bytes up to the next run of three.
        let mut j = i;
        while j < data.len() && j - i < 128 {
            let three = data.get(j..j + 3).is_some_and(|w| w[0] == w[1] && w[1] == w[2]);
            if three {
                break;
            }
            j += 1;
        }
        let j = j.max(i + 1).min(data.len());
        out.push((j - i - 1) as u8);
        out.extend(data.get(i..j).unwrap_or_default());
        i = j;
    }
}

/// The TIFF options of a raster export.
#[derive(Clone, Debug, PartialEq)]
pub struct TiffOptions {
    pub color_model: ColorModel,
    pub lzw: bool,
    pub byte_order: ByteOrder,
    /// Embed the colour profile of the colour model.
    pub embed_icc: bool,
    /// Export a DeviceN (multi-channel) TIFF with one sample per document plate — the process
    /// inks and the spot inks alike, named in an `InkNames` tag with their colours — instead of a
    /// plain CMYK (four samples). [`crate::Renderer::export_region`] draws a plate channel a time.
    pub device_n: bool,
}

impl Default for TiffOptions {
    fn default() -> Self {
        Self { color_model: ColorModel::Rgb, lzw: true, byte_order: ByteOrder::Little, embed_icc: true, device_n: false }
    }
}

/// `img` as a TIFF in `o.color_model`: RGB, with an alpha channel when some pixel isn't opaque,
/// grey on white (few readers take grey with alpha), or CMYK (its colours separated on white;
/// [`crate::Renderer::export_region`] draws inks).
pub fn encode(img: &Rendered, ppi: f64, o: &TiffOptions) -> Result<Vec<u8>, String> {
    let px = match o.color_model {
        ColorModel::Cmyk => jpeg::separated(img),
        ColorModel::Rgb | ColorModel::Gray => img.to_straight(),
    };
    encode_samples(&px, img.width, img.height, ppi, o)
}

/// Pixels as a TIFF in `o.color_model` (see [`encode`]): straight RGBA for RGB and grey, ink
/// amounts for CMYK.
pub(crate) fn encode_samples(px: &[u8], width: u32, height: u32, ppi: f64, o: &TiffOptions) -> Result<Vec<u8>, String> {
    let model = o.color_model;
    let (data, photometric, alpha) = match model {
        ColorModel::Cmyk => (Cow::Borrowed(px), Photometric::Separated, false),
        ColorModel::Rgb => {
            let rgba = px.as_chunks::<4>().0;
            let alpha = rgba.iter().any(|p| p[3] < 255);
            let data = if alpha { Cow::Borrowed(px) } else { rgba.iter().flat_map(|p| [p[0], p[1], p[2]]).collect() };
            (data, Photometric::Rgb, alpha)
        }
        ColorModel::Gray => {
            let gray = jpeg::to_gray();
            (px.as_chunks::<4>().0.iter().map(|p| gray(on_white(p))).collect(), Photometric::BlackIsZero, false)
        }
    };
    let icc = if o.embed_icc { Some(cms::icc_bytes(&model.profile()).map_err(|e| format!("TIFF colour profile: {e}"))?) } else { None };
    let samples = (model.channels() + usize::from(alpha)) as u16;
    let image = Image { width, height, data: &data, photometric, samples, bits: 8, alpha };
    let compression = if o.lzw { Compression::Lzw } else { Compression::None };
    write(&image, &Layout { byte_order: o.byte_order, compression, ppi, icc: icc.as_deref(), plates: None })
}

/// One ink-amount byte per document plate a pixel (`channels` of them, the order of `plates`) as a
/// DeviceN TIFF: `Photometric::Separated` with a sample a plate, every plate named (NUL terminated)
/// in the `InkNames` tag of the plates' order. `plates.len()` must equal `channels` and say what
/// each channel stands for.
pub(crate) fn encode_device_n(px: &[u8], width: u32, height: u32, ppi: f64, o: &TiffOptions, plates: &[InkPlate]) -> Result<Vec<u8>, String> {
    let n = plates.len();
    if n == 0 || u32::try_from(n).unwrap_or(0) == 0 {
        return Err("a DeviceN TIFF needs at least one ink".into());
    }
    // No colour profile: an ink profile would describe four CMYK channels but a DeviceN file has
    // one a plate (spot inks included), so embedding one makes readers refuse the colour space.
    let image = Image { width, height, data: px, photometric: Photometric::Separated, samples: n as u16, bits: 8, alpha: false };
    let compression = if o.lzw { Compression::Lzw } else { Compression::None };
    write(&image, &Layout { byte_order: o.byte_order, compression, ppi, icc: None, plates: Some(plates) })
}
