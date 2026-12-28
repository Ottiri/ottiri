//! Properties of the record of the running Daemon that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use std::os::unix::ffi::OsStringExt;

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..Default::default() })]
    /// Bug: a Daemon that ended took away the record of the one that had replaced it, and a
    /// damaged record was used. The record names its Daemon exactly, or nobody.
    #[test]
    fn the_record_goes_only_with_its_own_daemon(
        pid in 2u32..9, other in 2u32..9, name in prop::collection::vec(1u8..=255, 1..40),
        cut in 0usize..60,
    ) {
        let name: Vec<u8> = name.into_iter().filter(|b| *b != b'\n').collect();
        let mut socket = b"/".to_vec();
        socket.extend(name);
        let socket = PathBuf::from(std::ffi::OsString::from_vec(socket));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run").join("daemon.endpoint");
        write_endpoint(&path, pid, &socket).unwrap();
        prop_assert_eq!(read_endpoint(&path), Some((pid, socket.clone())));
        remove_endpoint_of(&path, other);
        prop_assert_eq!(path.exists(), pid != other);
        // Cut off, or with a path that depends on where the reader is: nobody.
        let whole = format!("{pid}\n").into_bytes();
        std::fs::write(&path, &whole[..cut.min(whole.len())]).unwrap();
        prop_assert_eq!(read_endpoint(&path), None);
        std::fs::write(&path, format!("{pid}\nrun/socket\n")).unwrap();
        prop_assert_eq!(read_endpoint(&path), None);
        std::fs::write(&path, "1\n/run/socket\n").unwrap();
        prop_assert_eq!(read_endpoint(&path), None);
    }
}
