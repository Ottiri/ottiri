//! A photo leaves the phone without what the camera wrote about it, and otherwise unchanged.

use super::fixture::*;
use super::*;
use proptest::prelude::*;

/// Written by a camera: a segment of its own kind, with this text in it somewhere.
const PRIVATE: &[u8] = b"<private>";

#[derive(Debug, Clone)]
enum Part {
    /// Kept as it is.
    Table(u8, Vec<u8>),
    Scan(Vec<u8>),
    /// Dropped.
    Private(u8, Vec<u8>),
    /// Fill before the next marker: dropped too.
    Fill(usize),
}

fn parts() -> impl Strategy<Value = Vec<Part>> {
    // Data of a scan: plain bytes, a stuffed one, a restart, also with fill before it.
    let data = prop::collection::vec(
        prop_oneof![
            4 => (0..0xFFu8).prop_map(|b| vec![b]),
            1 => Just(vec![0xFF, 0x00]),
            1 => (0..8u8, 0..3usize).prop_map(|(n, fill)| {
                let mut v = vec![0xFF; fill + 1];
                v.push(0xD0 + n);
                v
            }),
        ],
        0..12,
    )
    .prop_map(|v| v.concat());
    let body = prop::collection::vec(any::<u8>(), 0..12);
    let part = prop_oneof![
        2 => (prop::sample::select(vec![0xE0u8, 0xDB, 0xC0, 0xC2, 0xC4, 0xDD]), body.clone()).prop_map(|(m, b)| Part::Table(m, b)),
        2 => data.clone().prop_map(Part::Scan),
        3 => (prop::sample::select((0xE1..=0xEFu8).chain([0xFE]).collect::<Vec<_>>()), body).prop_map(|(m, mut b)| {
            b.extend_from_slice(PRIVATE);
            Part::Private(m, b)
        }),
        1 => (1..4usize).prop_map(Part::Fill),
    ];
    (
        prop::collection::vec(part.clone(), 0..10),
        data,
        prop::collection::vec(part, 0..3),
    )
        .prop_map(|(mut v, last, end)| {
            v.push(Part::Scan(last));
            v.extend(end);
            v
        })
}

/// The file, and what must be left of it.
fn file(parts: &[Part], after: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let (mut all, mut kept) = (vec![0xFF, 0xD8], vec![0xFF, 0xD8]);
    for p in parts {
        let (bytes, keep) = match p {
            Part::Table(m, b) => (seg(*m, b), true),
            Part::Scan(d) => ([seg(0xDA, b"\x01\x01\0\0\x3f\0"), d.clone()].concat(), true),
            Part::Private(m, b) => (seg(*m, b), false),
            Part::Fill(n) => (vec![0xFF; *n], false),
        };
        all.extend_from_slice(&bytes);
        if keep {
            kept.extend_from_slice(&bytes);
        }
    }
    all.extend_from_slice(&[0xFF, 0xD9]);
    kept.extend_from_slice(&[0xFF, 0xD9]);
    all.extend_from_slice(after);
    (all, kept)
}

proptest! {
    // Bug: a photo with fill bytes before a restart marker was refused as broken.
    // Bug: what a camera writes between the scans or after the end went along.
    #[test]
    fn only_the_picture_is_sent(parts in parts(), after in prop::collection::vec(any::<u8>(), 0..8)) {
        let (all, kept) = file(&parts, &after);
        let clean = clean_jpeg(&all).unwrap();
        prop_assert_eq!(&clean, &kept);
        prop_assert_eq!(clean_jpeg(&clean).unwrap(), kept);
    }

    // Bug: half a photo was sent as if it were whole.
    #[test]
    fn a_cut_photo_is_refused(parts in parts(), at in any::<prop::sample::Index>()) {
        let (all, _) = file(&parts, &[]);
        let cut = &all[..at.index(all.len() - 1)];
        prop_assert!(clean_jpeg(cut).is_err());
    }

    // Any bytes at all: an answer, and never one with more than came in.
    #[test]
    fn broken_photos_do_no_harm(mut bytes in prop::collection::vec(prop_oneof![Just(0xFFu8), Just(0xDA), Just(0), any::<u8>()], 0..60)) {
        bytes.splice(0..0, [0xFF, 0xD8]);
        if let Ok(clean) = clean_jpeg(&bytes) {
            prop_assert!(clean.len() <= bytes.len());
            prop_assert_eq!(clean_jpeg(&clean).unwrap(), clean);
        }
    }
}
