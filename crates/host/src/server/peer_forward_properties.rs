//! Properties of naming another Host that fixed bugs left behind.

use super::super::property_kit::host;
use super::*;
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..Default::default() })]
    /// Bug: a call went to the wrong Host when two had the same name, or when one was named like
    /// the key of another, this Host included. Such a name is refused with the keys to choose from.
    #[test]
    fn a_name_that_fits_two_hosts_chooses_none(
        named in prop::collection::vec((0usize..3, 0usize..6, 8usize..44), 1..5), own in 0usize..6,
        asked in (0usize..5, 0usize..6, 1usize..44),
    ) {
        let cut = |n: usize, len: usize| host(n)[..len.min(host(n).len())].to_string();
        // A name: a word, or the beginning of a key.
        let all: Vec<_> = named.iter().enumerate().map(|(n, (what, of, len))| {
            let name = if *what == 2 { cut(*of, *len) } else { ["box", "laptop"][*what].into() };
            (host(n), name, n == own)
        }).collect();
        let (what, of, len) = asked;
        let ask = match what {
            0 => "box".into(),
            1 => "laptop".into(),
            2 => host(of),
            _ => cut(of, len),
        };
        let fits: Vec<_> = all.iter().filter(|(k, n, _)| {
            *n == ask || *k == ask || ask.len() >= 8 && k.starts_with(&ask)
        }).collect();
        let got = one_host(&all, &ask);
        match fits.as_slice() {
            [] => prop_assert_eq!(got.unwrap_err().code, ErrorCode::UnknownHost),
            [(_, _, true)] => prop_assert!(got.unwrap().is_none()),
            [(k, _, _)] => prop_assert_eq!(&got.unwrap().unwrap().to_b64(), k),
            many => {
                let e = got.unwrap_err();
                prop_assert_eq!(e.code, ErrorCode::BadRequest);
                prop_assert!(many.iter().all(|(k, _, _)| e.message.contains(k)));
            }
        }
    }
}
