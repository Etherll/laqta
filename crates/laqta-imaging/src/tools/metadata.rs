//! Metadata of image files: reading EXIF, and stripping metadata from JPEG, PNG and WebP.

use std::io::Cursor;

use laqta_domain::ImageFormat;

use super::{be32, le32};
use crate::{CodecError, sniff};

/// The EXIF fields of an image as `(tag, value)` pairs, in file order. Empty when the file has no EXIF data or is not
/// a container the reader understands (JPEG, PNG, WebP, TIFF or HEIF).
pub fn read_exif(bytes: &[u8]) -> Vec<(String, String)> {
    let Ok(data) = exif::Reader::new().read_from_container(&mut Cursor::new(bytes)) else {
        return Vec::new();
    };
    data.fields().map(|f| (f.tag.to_string(), f.display_value().with_unit(&data).to_string())).collect()
}

/// A copy of an image file without its metadata.
///
/// - JPEG: drops APP1 to APP15 and comments, except the JFIF header (APP0), the ICC colour profile (APP2) and the
///   Adobe colour marker (APP14). The last two change how pixels are read, so they stay. An EXIF Orientation of 2 to
///   8 turns the pixels, so it is written back as a new APP1 that holds only that entry, before the first other marker.
/// - PNG: drops `tEXt`, `zTXt`, `iTXt`, `eXIf` and `tIME` chunks, and any bytes after `IEND`.
/// - WebP: drops `EXIF` and `XMP ` chunks, and clears their flags in the `VP8X` chunk.
///
/// Other formats give `Unsupported`, and bytes that are not an image give `Unknown`.
pub fn strip_metadata(bytes: &[u8]) -> Result<Vec<u8>, CodecError> {
    match sniff(bytes) {
        Some(ImageFormat::Jpeg) => strip_jpeg(bytes),
        Some(ImageFormat::Png) => strip_png(bytes),
        Some(ImageFormat::WebP) => strip_webp(bytes),
        Some(other) => Err(CodecError::Unsupported(other)),
        None => Err(CodecError::Unknown),
    }
}

fn truncated(what: &str) -> CodecError {
    CodecError::Decode(format!("{what} is truncated"))
}

fn strip_jpeg(bytes: &[u8]) -> Result<Vec<u8>, CodecError> {
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[..2]);
    let mut orientation = turning_orientation(bytes).map(orientation_segment);
    let mut i = 2;
    loop {
        while bytes.get(i) == Some(&0xFF) && bytes.get(i + 1) == Some(&0xFF) {
            i += 1;
        }
        let (Some(&0xFF), Some(&code)) = (bytes.get(i), bytes.get(i + 1)) else {
            return Err(truncated("jpeg"));
        };
        if let Some(segment) = orientation.take_if(|_| code != 0xE0) {
            out.extend_from_slice(&segment);
        }
        match code {
            // End of image or start of scan: the rest is entropy-coded data, copied as it is.
            0xD9 | 0xDA => {
                out.extend_from_slice(&bytes[i..]);
                return Ok(out);
            }
            // Standalone markers with no length: temporary, restart and start of image.
            0x01 | 0xD0..=0xD8 => {
                out.extend_from_slice(&bytes[i..i + 2]);
                i += 2;
            }
            _ => {
                let len = bytes.get(i + 2..i + 4).map(|b| usize::from(u16::from_be_bytes([b[0], b[1]]))).unwrap_or(0);
                let end = i + 2 + len;
                if len < 2 || end > bytes.len() {
                    return Err(truncated("jpeg segment"));
                }
                let segment = &bytes[i..end];
                if keep_jpeg_segment(code, &segment[4..]) {
                    out.extend_from_slice(segment);
                }
                i = end;
            }
        }
    }
}

/// Whether a JPEG marker segment is kept: everything except the APPn and comment segments that carry metadata.
fn keep_jpeg_segment(code: u8, payload: &[u8]) -> bool {
    match code {
        0xE0 => true,
        0xE2 => payload.starts_with(b"ICC_PROFILE\0"),
        0xEE => payload.starts_with(b"Adobe"),
        0xE1..=0xEF | 0xFE => false,
        _ => true,
    }
}

/// The EXIF Orientation of a JPEG when it turns the pixels (2 to 8). Other values and no value give `None`.
fn turning_orientation(bytes: &[u8]) -> Option<u16> {
    let data = exif::Reader::new().read_from_container(&mut Cursor::new(bytes)).ok()?;
    let value = data.get_field(exif::Tag::Orientation, exif::In::PRIMARY)?.value.get_uint(0)?;
    u16::try_from(value).ok().filter(|o| (2..=8).contains(o))
}

/// An APP1 segment that holds only an Orientation entry, in a little-endian TIFF with no next IFD.
fn orientation_segment(orientation: u16) -> Vec<u8> {
    const ORIENTATION: u16 = 0x0112;
    const SHORT: u16 = 3;
    let mut tiff = b"II*\0".to_vec();
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&ORIENTATION.to_le_bytes());
    tiff.extend_from_slice(&SHORT.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&orientation.to_le_bytes());
    tiff.extend_from_slice(&[0, 0]);
    tiff.extend_from_slice(&0u32.to_le_bytes());
    let mut segment = vec![0xFF, 0xE1];
    segment.extend_from_slice(&((2 + 6 + tiff.len()) as u16).to_be_bytes());
    segment.extend_from_slice(b"Exif\0\0");
    segment.extend_from_slice(&tiff);
    segment
}

fn strip_png(bytes: &[u8]) -> Result<Vec<u8>, CodecError> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    const DROPPED: [&[u8]; 5] = [b"tEXt", b"zTXt", b"iTXt", b"eXIf", b"tIME"];

    let mut out = SIGNATURE.to_vec();
    let mut i = SIGNATURE.len();
    loop {
        let len = be32(bytes, i).ok_or_else(|| truncated("png chunk"))? as usize;
        let kind = bytes.get(i + 4..i + 8).ok_or_else(|| truncated("png chunk"))?;
        let end = i.checked_add(12 + len).filter(|&e| e <= bytes.len()).ok_or_else(|| truncated("png chunk"))?;
        if !DROPPED.contains(&kind) {
            out.extend_from_slice(&bytes[i..end]);
        }
        i = end;
        if kind == b"IEND" {
            return Ok(out);
        }
    }
}

fn strip_webp(bytes: &[u8]) -> Result<Vec<u8>, CodecError> {
    let riff_len = le32(bytes, 4).ok_or_else(|| truncated("webp"))? as usize;
    let end = (8 + riff_len).min(bytes.len());
    let mut out = b"RIFF\0\0\0\0WEBP".to_vec();
    let mut i = 12;
    while i < end {
        let size = le32(bytes, i + 4).ok_or_else(|| truncated("webp chunk"))? as usize;
        let data_end = i + 8 + size;
        if data_end > end {
            return Err(truncated("webp chunk"));
        }
        // Chunks are padded to an even length.
        let chunk_end = (data_end + (size & 1)).min(end);
        let kind = &bytes[i..i + 4];
        if kind != b"EXIF" && kind != b"XMP " {
            let start = out.len();
            out.extend_from_slice(&bytes[i..chunk_end]);
            if kind == b"VP8X" && size >= 1 {
                // Flags: EXIF is 0x08 and XMP is 0x04.
                out[start + 8] &= !(0x08 | 0x04);
            }
        }
        i = chunk_end;
    }
    let riff = u32::try_from(out.len() - 8).map_err(|_| CodecError::Encode("webp is too large".into()))?;
    out[4..8].copy_from_slice(&riff.to_le_bytes());
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::{Codecs, EncodeOptions};
    use laqta_domain::{Bitmap, PixelFormat};

    fn pool() -> rayon::ThreadPool {
        #[allow(clippy::disallowed_types)]
        rayon::ThreadPoolBuilder::new().num_threads(2).build().unwrap()
    }

    /// A 16 x 8 JPEG, with the JFIF header the encoder writes first.
    fn jpeg() -> Vec<u8> {
        let mut px = Vec::new();
        for y in 0..8u8 {
            for x in 0..16u8 {
                px.extend_from_slice(&[x * 16, y * 32, 90, 255]);
            }
        }
        let img = Bitmap::new(16, 8, PixelFormat::Rgba8, px.into()).unwrap();
        let options = EncodeOptions { format: ImageFormat::Jpeg, jpeg_quality: 90 };
        pool().install(|| Codecs::builtin().encode(&img, &options).unwrap())
    }

    fn raw_orientation(bytes: &[u8]) -> Option<u32> {
        let data = exif::Reader::new().read_from_container(&mut Cursor::new(bytes)).ok()?;
        data.get_field(exif::Tag::Orientation, exif::In::PRIMARY)?.value.get_uint(0)
    }

    /// One 12-byte IFD entry in little-endian order, with the value bytes inline.
    fn entry(tag: u16, kind: u16, count: u32, value: [u8; 4]) -> Vec<u8> {
        [tag.to_le_bytes().as_slice(), &kind.to_le_bytes(), &count.to_le_bytes(), &value].concat()
    }

    /// An APP1 segment with Make, Orientation and a GPS pointer whose IFD holds the latitude reference.
    fn photo_exif(orientation: u16) -> Vec<u8> {
        let o = orientation.to_le_bytes();
        let mut tiff = b"II*\0".to_vec();
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes());
        tiff.extend(entry(0x010F, 2, 4, *b"Acm\0"));
        tiff.extend(entry(0x0112, 3, 1, [o[0], o[1], 0, 0]));
        tiff.extend(entry(0x8825, 4, 1, 50u32.to_le_bytes()));
        tiff.extend_from_slice(&0u32.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend(entry(0x0001, 2, 2, *b"N\0\0\0"));
        tiff.extend_from_slice(&0u32.to_le_bytes());
        let mut segment = vec![0xFF, 0xE1];
        segment.extend_from_slice(&((2 + 6 + tiff.len()) as u16).to_be_bytes());
        segment.extend_from_slice(b"Exif\0\0");
        segment.extend(tiff);
        segment
    }

    fn comment(text: &[u8]) -> Vec<u8> {
        let mut segment = vec![0xFF, 0xFE];
        segment.extend_from_slice(&((2 + text.len()) as u16).to_be_bytes());
        segment.extend_from_slice(text);
        segment
    }

    /// `bytes` with `segment` inserted at `at`.
    fn insert(bytes: &[u8], at: usize, segment: &[u8]) -> Vec<u8> {
        [&bytes[..at], segment, &bytes[at..]].concat()
    }

    #[test]
    fn metadata_strip_keeps_the_orientation_and_drops_the_rest() {
        let plain = jpeg();
        for orientation in 2..=8u16 {
            let photo = insert(&plain, 2, &[photo_exif(orientation), comment(b"secret")].concat());
            assert!(read_exif(&photo).iter().any(|(tag, _)| tag.contains("GPS")), "the fixture has GPS");

            let stripped = strip_metadata(&photo).unwrap();
            let tags: Vec<String> = read_exif(&stripped).into_iter().map(|(tag, _)| tag).collect();
            assert_eq!(tags, ["Orientation"]);
            assert_eq!(raw_orientation(&stripped), Some(u32::from(orientation)));
            assert!(!stripped.windows(6).any(|w| w == b"secret"));

            let before = Codecs::builtin().decode(&photo).unwrap();
            let after = Codecs::builtin().decode(&stripped).unwrap();
            assert_eq!((after.width(), after.height()), (before.width(), before.height()));
        }
    }

    #[test]
    fn metadata_orientation_follows_a_leading_jfif_header() {
        let plain = jpeg();
        assert_eq!(&plain[2..4], &[0xFF, 0xE0], "the encoder writes a JFIF header");
        let app0_end = 4 + usize::from(u16::from_be_bytes([plain[4], plain[5]]));
        let photo = insert(&plain, app0_end, &photo_exif(6));

        let stripped = strip_metadata(&photo).unwrap();
        assert_eq!(&stripped[..app0_end], &plain[..app0_end]);
        assert_eq!(&stripped[app0_end..app0_end + 2], &[0xFF, 0xE1]);
        assert_eq!(raw_orientation(&stripped), Some(6));
        assert_eq!(read_exif(&stripped).len(), 1);
    }

    #[test]
    fn metadata_without_a_turning_orientation_strips_as_before() {
        let plain = jpeg();
        assert_eq!(strip_metadata(&plain).unwrap(), plain);

        let upright = insert(&plain, 2, &[photo_exif(1), comment(b"secret")].concat());
        assert_eq!(strip_metadata(&upright).unwrap(), plain);
    }
}
