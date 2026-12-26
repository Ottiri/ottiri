//! This binary's build identity, from `build.rs` (`ottiri-buildinfo`).

use ottiri_protocol::build::BuildId;
use std::sync::LazyLock;

/// The stamp embedded in the binary: `@@OTTIRI-BUILD-V1:<display>:<time>@@`, or
/// `@@OTTIRI-BUILD-V1:unknown@@`. A Desktop finds it in the bytes before it uploads them.
pub const STAMP: &str = env!("OTTIRI_BUILDINFO_STAMP");

/// Keeps [`STAMP`] in the binary even where nothing reads it at run time.
#[used]
static KEEP: &str = STAMP;

/// This build, or `None` when it was built without git.
pub static BUILD: LazyLock<Option<BuildId>> =
    LazyLock::new(|| ottiri_protocol::build::parse_stamp(STAMP).unwrap_or(None));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_generated_stamp_is_well_formed() {
        let parsed = ottiri_protocol::build::parse_stamp(STAMP).expect("a stamp");
        assert_eq!(*BUILD, parsed);
        assert_eq!(
            ottiri_protocol::build::scan_stamp(STAMP.as_bytes()),
            Ok(parsed.clone())
        );
        match &parsed {
            None => assert_eq!(STAMP, "@@OTTIRI-BUILD-V1:unknown@@"),
            Some(b) => assert_eq!(
                STAMP,
                format!("@@OTTIRI-BUILD-V1:{}:{}@@", b.display(), b.time)
            ),
        }
        let _ = KEEP;
    }
}
