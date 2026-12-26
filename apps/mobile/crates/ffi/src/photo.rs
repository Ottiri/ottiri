//! A photo sent to an agent: the phone re-encodes it (JPEG, longest edge at most
//! 2048 px), and this module checks and cleans the JPEG before it leaves the phone.
//!
//! **What is stripped, and why.** A camera JPEG carries metadata that says more than the
//! picture: EXIF (GPS position, time, the phone's make and serial numbers, MakerNotes), XMP,
//! IPTC (APP13) and comments. The app's re-encode already drops them, but that is the native
//! encoder's behaviour, not something this repo can test. So [`clean_jpeg`] removes, wherever
//! they appear (before the first scan or between the scans of a progressive JPEG):
//!
//! - every APP1 to APP15 segment (EXIF, XMP, ICC profiles, IPTC, Adobe and vendor data),
//! - every COM (comment) segment,
//! - anything after EOI (some cameras append a second image or vendor data there).
//!
//! It keeps APP0 (JFIF), the tables, the frame and every scan byte for byte, so the picture
//! is unchanged. The scans are walked as the format defines them: `FF 00` is a stuffed data
//! byte, `FF D0`..`FF D7` are restart markers inside a scan, and any number of fill bytes
//! (`FF`) may come before a marker, a restart marker included; any other marker ends the
//! scan. A JPEG that does not parse this way (no SOI, a segment length that
//! runs past the end, no EOI, no scan) is refused rather than sent half-cleaned.
//!
//! The size limit ([`PHOTO_MAX_BYTES`]) is checked on the cleaned bytes: what reaches the
//! Host is at most that, well under the Daemon's 4 MiB limit for a Mobile's upload.

use base64::Engine as _;

/// The largest photo the phone sends, after [`clean_jpeg`]: the app's documented limit
/// (README "Photos").
pub(crate) const PHOTO_MAX_BYTES: usize = 2 * 1024 * 1024;

/// Why a photo cannot be sent. Nothing was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PhotoError {
    /// Not base64, not a JPEG, or a JPEG that does not parse (truncated, bad lengths).
    Invalid(&'static str),
    /// Larger than [`PHOTO_MAX_BYTES`] (after cleaning).
    TooLarge,
}

/// `b` as a JPEG without metadata (see the module docs).
pub(crate) fn clean_jpeg(b: &[u8]) -> Result<Vec<u8>, PhotoError> {
    use PhotoError::Invalid;
    if !b.starts_with(&[0xFF, 0xD8]) {
        return Err(Invalid("not a jpeg"));
    }
    let mut out = Vec::with_capacity(b.len());
    out.extend_from_slice(&[0xFF, 0xD8]);
    let mut i = 2;
    let mut scans = 0;
    loop {
        // A marker: 0xFF, any number of fill bytes 0xFF, then the marker's code.
        if b.get(i) != Some(&0xFF) {
            return Err(Invalid(if i >= b.len() {
                "no end of image"
            } else {
                "data where a marker belongs"
            }));
        }
        while b.get(i) == Some(&0xFF) {
            i += 1;
        }
        let Some(&m) = b.get(i) else {
            return Err(Invalid("no end of image"));
        };
        i += 1;
        match m {
            // EOI: the image ends here; whatever follows is dropped.
            0xD9 => {
                if scans == 0 {
                    return Err(Invalid("no image data"));
                }
                out.extend_from_slice(&[0xFF, 0xD9]);
                return Ok(out);
            }
            0x00 | 0xD8 => return Err(Invalid("misplaced marker")),
            // Standalone markers (no length): a restart or TEM outside a scan.
            0xD0..=0xD7 | 0x01 => out.extend_from_slice(&[0xFF, m]),
            _ => {
                let len = match b.get(i..i + 2) {
                    Some(l) => u16::from_be_bytes([l[0], l[1]]) as usize,
                    None => return Err(Invalid("truncated")),
                };
                if len < 2 || i + len > b.len() {
                    return Err(Invalid("bad segment length"));
                }
                let segment = &b[i..i + len];
                i += len;
                // APP1..APP15 and COM: metadata, dropped.
                if (0xE1..=0xEF).contains(&m) || m == 0xFE {
                    continue;
                }
                out.extend_from_slice(&[0xFF, m]);
                out.extend_from_slice(segment);
                if m == 0xDA {
                    // SOS: the entropy-coded data follows, up to the next real marker.
                    scans += 1;
                    let start = i;
                    loop {
                        match b.get(i) {
                            None => return Err(Invalid("truncated scan")),
                            Some(0xFF) => {
                                // Fill bytes, then the code: a stuffed byte or a restart
                                // marker stays in the scan; any other marker ends it (the
                                // fill before it is the next marker's).
                                let mut j = i + 1;
                                while b.get(j) == Some(&0xFF) {
                                    j += 1;
                                }
                                match b.get(j) {
                                    None => return Err(Invalid("truncated scan")),
                                    Some(0x00 | 0xD0..=0xD7) => i = j + 1,
                                    Some(_) => break,
                                }
                            }
                            Some(_) => i += 1,
                        }
                    }
                    out.extend_from_slice(&b[start..i]);
                }
            }
        }
    }
}

/// The photo the app sent (standard base64 of a JPEG; whitespace is ignored), cleaned, size
/// checked and encoded again for `save_dropped_file`.
pub(crate) fn prepare(b64: &str) -> Result<String, PhotoError> {
    // Bound the work before decoding: base64 of more than twice the limit is refused as is.
    if b64.len() > PHOTO_MAX_BYTES.div_ceil(3) * 4 * 2 {
        return Err(PhotoError::TooLarge);
    }
    let compact: String = b64.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(compact)
        .map_err(|_| PhotoError::Invalid("not base64"))?;
    let clean = clean_jpeg(&bytes)?;
    if clean.len() > PHOTO_MAX_BYTES {
        return Err(PhotoError::TooLarge);
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(clean))
}

/// Builds small JPEG-shaped byte strings for tests (here and in `tests/reply.rs`, which has
/// its own copy): SOI, segments, a scan, EOI.
#[cfg(test)]
pub(crate) mod fixture {
    /// A segment `FF m` with `body` (the length is added).
    pub fn seg(m: u8, body: &[u8]) -> Vec<u8> {
        let mut v = vec![0xFF, m];
        v.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
        v.extend_from_slice(body);
        v
    }

    pub fn jfif() -> Vec<u8> {
        seg(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0")
    }

    /// An EXIF APP1 with a GPS tag's worth of bytes.
    pub fn exif_gps() -> Vec<u8> {
        seg(
            0xE1,
            b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x88\x25\0\x04\0\0\0\x01\0\0\0\x1aGPS 48.2082N 16.3738E",
        )
    }

    pub fn xmp() -> Vec<u8> {
        seg(
            0xE1,
            b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta>secret</x:xmpmeta>",
        )
    }

    /// The tables and frame of a tiny baseline image.
    pub fn tables() -> Vec<u8> {
        let mut v = seg(0xDB, &[0u8; 65]);
        v.extend(seg(0xC0, b"\x08\0\x10\0\x10\x01\x01\x11\0"));
        v.extend(seg(0xC4, &[0u8; 20]));
        v
    }

    /// A scan header and entropy data with a stuffed byte, a restart marker and fill.
    pub fn scan(tag: u8) -> Vec<u8> {
        let mut v = seg(0xDA, b"\x01\x01\0\0\x3f\0");
        v.extend_from_slice(&[tag, 0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD0, 0x56, tag]);
        v
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::*;
    use super::*;

    fn has(hay: &[u8], needle: &[u8]) -> bool {
        hay.windows(needle.len()).any(|w| w == needle)
    }

    /// Everything a camera puts in, before and between the scans of a progressive JPEG, and
    /// after EOI: none of it survives; APP0, the tables and the scans are byte-identical.
    #[test]
    fn strips_exif_gps_xmp_and_comments() {
        let mut j = vec![0xFF, 0xD8];
        j.extend(jfif());
        j.extend(exif_gps());
        j.extend(xmp());
        j.extend(seg(0xED, b"Photoshop 3.0\08BIM iptc-secret"));
        j.extend(seg(0xE2, b"ICC_PROFILE\0icc"));
        j.extend(seg(0xFE, b"comment-secret"));
        j.extend(tables());
        j.extend(scan(0xA1));
        // Between scans: metadata again, and a marker preceded by fill bytes.
        j.extend(seg(0xE1, b"Exif\0\0inter-scan-secret"));
        j.extend(seg(0xFE, b"inter-scan-comment"));
        j.extend(seg(0xC4, &[1u8; 20]));
        j.extend([0xFF, 0xFF]);
        j.extend(scan(0xB2));
        j.extend([0xFF, 0xD9]);
        j.extend(b"trailing-secret payload \xFF\xE1 after EOI");

        let out = clean_jpeg(&j).unwrap();
        for secret in [
            &b"Exif\0\0"[..],
            b"GPS",
            b"xmpmeta",
            b"iptc-secret",
            b"ICC_PROFILE",
            b"comment-secret",
            b"inter-scan",
            b"trailing-secret",
        ] {
            assert!(!has(&out, secret), "{}", String::from_utf8_lossy(secret));
        }
        let mut want = vec![0xFF, 0xD8];
        want.extend(jfif());
        want.extend(tables());
        want.extend(scan(0xA1));
        want.extend(seg(0xC4, &[1u8; 20]));
        want.extend(scan(0xB2));
        want.extend([0xFF, 0xD9]);
        assert_eq!(out, want);
        // Clean already: unchanged.
        assert_eq!(clean_jpeg(&want).unwrap(), want);
    }

    #[test]
    fn refuses_non_jpeg_and_truncated() {
        let mut good = vec![0xFF, 0xD8];
        good.extend(jfif());
        good.extend(tables());
        good.extend(scan(0x11));
        good.extend([0xFF, 0xD9]);
        assert!(clean_jpeg(&good).is_ok());
        let bad: Vec<Vec<u8>> = vec![
            vec![],
            b"\x89PNG\r\n\x1a\n".to_vec(),
            b"GIF89a".to_vec(),
            vec![0xFF, 0xD8],
            // Every cut of a good JPEG before its EOI.
            good[..good.len() - 1].to_vec(),
            good[..good.len() - 2].to_vec(),
            good[..10].to_vec(),
            good[..3].to_vec(),
        ];
        for b in &bad {
            assert!(
                matches!(clean_jpeg(b), Err(PhotoError::Invalid(_))),
                "{b:02x?}"
            );
        }
        for cut in 2..good.len() - 1 {
            assert!(clean_jpeg(&good[..cut]).is_err(), "cut at {cut}");
        }
        // A segment whose length runs past the end, or is below 2.
        let mut long = vec![0xFF, 0xD8, 0xFF, 0xE1, 0x40, 0x00, b'E'];
        long.extend([0xFF, 0xD9]);
        assert!(clean_jpeg(&long).is_err());
        assert!(clean_jpeg(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x01, 0xFF, 0xD9]).is_err());
        // Data where a marker belongs; no scan at all.
        assert!(clean_jpeg(&[0xFF, 0xD8, 0x12, 0xFF, 0xD9]).is_err());
        let mut no_scan = vec![0xFF, 0xD8];
        no_scan.extend(tables());
        no_scan.extend([0xFF, 0xD9]);
        assert_eq!(
            clean_jpeg(&no_scan),
            Err(PhotoError::Invalid("no image data"))
        );
    }

    /// Fill bytes before a restart marker inside a scan are legal (`FF FF D0`): the scan goes
    /// on after the restart, and every scan byte is kept, the fill included.
    #[test]
    fn fill_before_restart_markers_stays_in_the_scan() {
        let mut data = vec![0xA1, 0x12, 0xFF, 0xFF, 0xD0, 0x56, 0x34];
        data.extend([0xFF, 0xFF, 0xFF, 0xD1, 0x78, 0xFF, 0x00, 0x9A]);
        data.extend([0xFF, 0xFF, 0xD7, 0xBC]);
        let mut scan_hdr = seg(0xDA, b"\x01\x01\0\0\x3f\0");
        scan_hdr.extend(&data);
        let mut j = vec![0xFF, 0xD8];
        j.extend(jfif());
        j.extend(exif_gps());
        j.extend(tables());
        j.extend(&scan_hdr);
        // Fill before the next marker (a comment between scans), then a second scan.
        j.extend([0xFF, 0xFF]);
        j.extend(seg(0xFE, b"inter-scan-comment"));
        j.extend(scan(0xB2));
        j.extend([0xFF, 0xFF, 0xD9]);
        let out = clean_jpeg(&j).unwrap();
        let mut want = vec![0xFF, 0xD8];
        want.extend(jfif());
        want.extend(tables());
        want.extend(&scan_hdr);
        want.extend(scan(0xB2));
        want.extend([0xFF, 0xD9]);
        assert_eq!(out, want);
        assert!(!has(&out, b"Exif\0\0") && !has(&out, b"inter-scan"));
    }

    #[test]
    fn size_limit_after_cleaning() {
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        // A JPEG of exactly the limit once cleaned, with a large EXIF block before: sent.
        let mut head = vec![0xFF, 0xD8];
        head.extend(jfif());
        head.extend(tables());
        let tail = [0xFF, 0xD9];
        let scan_hdr = seg(0xDA, b"\x01\x01\0\0\x3f\0");
        let data = PHOTO_MAX_BYTES - head.len() - scan_hdr.len() - tail.len();
        let mut clean = head.clone();
        clean.extend(&scan_hdr);
        clean.extend(std::iter::repeat_n(0x42u8, data));
        clean.extend(tail);
        assert_eq!(clean.len(), PHOTO_MAX_BYTES);
        let mut with_exif = head.clone();
        with_exif.extend(seg(0xE1, &[0x45; 60_000]));
        with_exif.extend(&clean[head.len()..]);
        assert!(with_exif.len() > PHOTO_MAX_BYTES);
        let sent = prepare(&b64(&with_exif)).unwrap();
        assert_eq!(sent, b64(&clean));
        // One byte more once cleaned: refused.
        let mut over = head.clone();
        over.extend(&scan_hdr);
        over.extend(std::iter::repeat_n(0x42u8, data + 1));
        over.extend(tail);
        assert_eq!(prepare(&b64(&over)), Err(PhotoError::TooLarge));
        // Far too much base64 is refused before decoding.
        assert_eq!(
            prepare(&"A".repeat(PHOTO_MAX_BYTES * 3)),
            Err(PhotoError::TooLarge)
        );
        // Not base64, or not a JPEG.
        assert!(matches!(prepare("@@@"), Err(PhotoError::Invalid(_))));
        assert!(matches!(
            prepare(&b64(b"hello")),
            Err(PhotoError::Invalid(_))
        ));
        // Line breaks some encoders add are fine.
        let wrapped: String = b64(&clean[..])
            .as_bytes()
            .chunks(76)
            .map(|c| format!("{}\n", std::str::from_utf8(c).unwrap()))
            .collect();
        assert_eq!(prepare(&wrapped).unwrap(), b64(&clean));
    }
}
