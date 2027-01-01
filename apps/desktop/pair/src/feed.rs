//! The newest build that `get.ottiri.com` offers.
//!
//! One small file per platform names it, signed as a whole: the build, and the size and
//! SHA-256 of its programs. Nothing the server says is used before the signature was checked,
//! so whoever serves the files cannot offer another program. An old description can be shown
//! again, but only a build with a later commit is ever installed.
use crate::{PLATFORM, PROGRAMS, place};
use ottiri_protocol::build::BuildId;
use ottiri_release::SigError;
use serde::{Deserialize, Serialize};
use std::{
    io::Read,
    sync::{OnceLock, mpsc},
    time::Duration,
};

/// Tests only: `http://127.0.0.1:PORT KEYFILE`, with the public keys in a file. Release builds
/// have this too, so the candidate itself is tested. Only a server on this machine counts.
pub const LOCAL_FEED_ENV: &str = "OTTIRI_LOCAL_UPDATES";
const LOCAL_RELAY_ENV: &str = "OTTIRI_LOCAL_RELAY";

const BASE: &str = "https://get.ottiri.com";
/// The public halves of the keys that may sign releases, separated by spaces, set when a
/// release is built. Usually two: the one in use and a reserve.
const KEYS: Option<&str> = option_env!("OTTIRI_UPDATE_PUBKEY");
const LATEST_MAX: u64 = 16 * 1024;
/// More than any program has; the description names the exact size.
pub const PROGRAM_MAX: u64 = 256 * 1024 * 1024;
const CONNECT: Duration = Duration::from_secs(10);
const ASK: Duration = Duration::from_secs(30);
/// For one program. A slow connection may take its time, one that is dead may not.
const DOWNLOAD: Duration = Duration::from_secs(6 * 3600);
/// How long nothing may arrive.
const SILENT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 60 });

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Program {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub product: String,
    pub platform: String,
    pub commit: String,
    pub time: u64,
    /// The number of this version. Descriptions up to 0.3.13 have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub programs: Vec<Program>,
}

/// What the server sends: the text of a [`Release`] and the signatures over that text. While
/// the key changes there is more than one, so that builds from before and after accept it.
/// Builds up to 0.3.2 read only `signature`.
#[derive(Serialize, Deserialize)]
struct Signed {
    release: String,
    signature: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    signatures: Vec<String>,
}

impl Signed {
    /// One signature by one of `keys` is enough.
    fn check(&self, keys: &str) -> Result<(), String> {
        let mut problem = None;
        for key in keys.split_whitespace() {
            for signature in std::iter::once(&self.signature).chain(&self.signatures) {
                match ottiri_release::verify(key, self.release.as_bytes(), signature) {
                    Ok(()) => return Ok(()),
                    // Another key is normal here; any other problem says more.
                    Err(SigError::WrongKey) => problem = problem.or(Some(SigError::WrongKey)),
                    Err(error) => problem = Some(error),
                }
            }
        }
        Err(problem.map_or("this Ottiri has no release key".into(), |it| it.to_string()))
    }
}

impl Release {
    /// Its number, when it is one that can be shown.
    pub fn version(&self) -> Option<String> {
        let number =
            |part: &str| (1..=5).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit());
        let version = self.version.as_deref()?;
        let parts = version.split('.');
        (parts.clone().count() == 3 && parts.into_iter().all(number)).then(|| version.into())
    }

    pub fn build(&self) -> BuildId {
        BuildId {
            commit: self.commit.clone(),
            dirty: None,
            time: self.time,
        }
    }
}

/// The description in `text`, when one of `keys` signed it and this program can use it.
pub fn read(keys: &str, text: &str) -> Result<Release, String> {
    let signed: Signed =
        serde_json::from_str(text).map_err(|_| "the answer is not a description of a build")?;
    signed.check(keys)?;
    let release: Release = serde_json::from_str(&signed.release)
        .map_err(|_| "this Ottiri cannot read the description of the new build")?;
    if release.product != "ottiri" || release.platform != PLATFORM {
        return Err("the description is for something else".into());
    }
    place::check(&release.build(), &release.programs)?;
    if PROGRAMS
        .iter()
        .any(|name| !release.programs.iter().any(|program| program.name == *name))
    {
        return Err("the new build is not complete".into());
    }
    Ok(release)
}

#[derive(Clone)]
pub struct Feed {
    base: String,
    keys: String,
    local: bool,
}

static LOCAL: OnceLock<Option<String>> = OnceLock::new();

/// Take the test setting from the caller instead of the environment, for a Host, which
/// removes such variables before it starts sessions. `tested` also turns the public server
/// off when no local one was given.
pub fn restrict(setting: Option<String>, tested: bool) {
    let _ = LOCAL.set(setting.or(tested.then(String::new)));
}

/// This process belongs to a test: it must not reach a public server by itself.
pub fn tested() -> bool {
    LOCAL.get().is_some_and(Option::is_some)
}

/// The newest version of a package at npm. A test names a server on this machine.
pub fn newest_at_npm(package: &str, test: Option<&str>) -> Result<String, String> {
    if test.is_some_and(|base| !base.starts_with("http://127.0.0.1:")) {
        return Err("a test asks only this machine".into());
    }
    let base = test.unwrap_or("https://registry.npmjs.org");
    let name = package.replace('/', "%2f");
    let request = agent(test.is_some()).get(&format!("{base}/-/package/{name}/dist-tags"));
    let answer = request.config().timeout_global(Some(ASK)).build().call();
    let mut answer =
        answer.map_err(|error| format!("npm cannot be asked for the newest version: {error}"))?;
    let mut text = String::new();
    let mut reader = answer.body_mut().as_reader().take(LATEST_MAX);
    let odd = || "npm does not say the newest version".to_owned();
    reader.read_to_string(&mut text).map_err(|_| odd())?;
    let tags: serde_json::Value = serde_json::from_str(&text).map_err(|_| odd())?;
    tags["latest"].as_str().map(str::to_owned).ok_or_else(odd)
}

/// A client for one of Ottiri's servers, or for a test server on this machine.
pub(crate) fn agent(local: bool) -> ureq::Agent {
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = ureq::Agent::config_builder()
        .https_only(!local)
        // They are where they are said to be.
        .max_redirects(0)
        .timeout_connect(Some(CONNECT))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::Rustls)
                .root_certs(ureq::tls::RootCerts::WebPki)
                .unversioned_rustls_crypto_provider(provider)
                .build(),
        );
    if local {
        config = config.proxy(None);
    }
    config.build().into()
}

/// What arrives of a program of `size` bytes, and at the end an empty piece. It is asked for and
/// read on a thread of its own: neither says when a connection is dead.
fn pieces(feed: Feed, path: String, size: u64) -> mpsc::Receiver<Result<Vec<u8>, String>> {
    let (send, pieces) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut body = match feed.get(&path, DOWNLOAD) {
            Ok(body) => body,
            Err(error) => {
                let _ = send.send(Err(error));
                return;
            }
        };
        // One byte more than named is already too much, and refused by the place.
        let mut reader = body.as_reader().take(size + 1);
        let mut buffer = vec![0; 256 * 1024];
        loop {
            let piece = match reader.read(&mut buffer) {
                Ok(read) => Ok(buffer[..read].to_vec()),
                Err(error) => Err(format!("the download stopped: {error}")),
            };
            let last = piece.as_ref().map_or(true, Vec::is_empty);
            // Nobody waits for it any more when the download was given up.
            if send.send(piece).is_err() || last {
                break;
            }
        }
    });
    pieces
}

impl Feed {
    /// Nothing when this build has no key: then only builds that somebody put on this
    /// computer count.
    pub fn new() -> Result<Option<Self>, String> {
        let setting = LOCAL.get_or_init(|| {
            let local = std::env::var(LOCAL_FEED_ENV).ok();
            local.or_else(|| std::env::var_os(LOCAL_RELAY_ENV).map(|_| String::new()))
        });
        match setting.as_deref() {
            Some("") => Ok(None),
            Some(setting) => Self::local(setting).map(Some),
            None => Ok(KEYS
                .filter(|keys| !keys.trim().is_empty())
                .map(|keys| Self {
                    base: BASE.into(),
                    keys: keys.into(),
                    local: false,
                })),
        }
    }

    fn local(setting: &str) -> Result<Self, String> {
        let wrong = || format!("{LOCAL_FEED_ENV} needs http://127.0.0.1:PORT and a key file");
        let (base, file) = setting.split_once(' ').ok_or_else(wrong)?;
        let port = base.strip_prefix("http://127.0.0.1:").ok_or_else(wrong)?;
        port.parse::<u16>().map_err(|_| wrong())?;
        let keys = std::fs::read_to_string(file).map_err(|error| format!("{file}: {error}"))?;
        Ok(Self {
            base: base.into(),
            keys,
            local: true,
        })
    }

    fn get(&self, path: &str, whole: Duration) -> Result<ureq::Body, String> {
        let url = format!("{}/{path}", self.base);
        let request = agent(self.local).get(&url);
        let request = request
            .config()
            .timeout_global(Some(whole))
            // Only so that a thread nobody waits for ends: see `pieces`.
            .timeout_recv_response(Some(2 * SILENT))
            .build();
        match request.call() {
            Ok(answer) if answer.status() == 200 => Ok(answer.into_body()),
            Ok(answer) => Err(format!("{} answered {}", self.name(), answer.status())),
            Err(error) => Err(format!("{} cannot be reached: {error}", self.name())),
        }
    }

    pub fn name(&self) -> &str {
        let name = self.base.split_once("://").map_or("", |(_, name)| name);
        name.trim_start_matches("get.")
    }

    /// The newest build the server offers for this kind of computer.
    pub fn latest(&self) -> Result<Release, String> {
        let mut text = String::new();
        let mut body = self.get(&format!("v1/{PLATFORM}/latest.json"), ASK)?;
        let mut reader = body.as_reader().take(LATEST_MAX);
        reader
            .read_to_string(&mut text)
            .map_err(|error| format!("{} cannot be read: {error}", self.name()))?;
        read(&self.keys, &text)
    }

    /// Fetch the programs in `names` of `release` into `place`. `progress` gets the bytes so
    /// far and ends the download with `false`.
    pub fn fetch(
        &self,
        release: &Release,
        place: &mut place::Place,
        mut progress: impl FnMut(u64) -> bool,
    ) -> Result<(), String> {
        let mut done = 0;
        for program in place.wanted() {
            let path = format!("v1/{PLATFORM}/{}/{}", release.commit, program.name);
            let pieces = pieces(self.clone(), path, program.size);
            let mut offset = 0;
            loop {
                let piece = pieces.recv_timeout(SILENT).map_err(|_| {
                    let seconds = SILENT.as_secs();
                    format!("the download stopped: nothing arrived for {seconds} seconds")
                })?;
                let piece = piece?;
                if piece.is_empty() {
                    break;
                }
                place.put(&program.name, offset, &piece)?;
                offset += piece.len() as u64;
                done += piece.len() as u64;
                if !progress(done) {
                    return Err("the download was stopped".into());
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "feed_properties.rs"]
mod properties;

#[cfg(test)]
mod tests {
    use super::*;
    use ottiri_release::test_sign::keygen;

    /// A connection that dies says nothing. The person is told soon, and nothing stays.
    #[test]
    fn a_download_that_stands_still_ends() {
        // In the middle of a program, and before the server says anything.
        stands_still("HTTP/1.1 200 OK\r\ncontent-length: 1000\r\n\r\nbegun", 5);
        stands_still("", 0);
    }

    fn stands_still(begun: &'static str, arrived: u64) {
        use std::io::Write;
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.local_addr().unwrap());
        let held = std::thread::spawn(move || {
            let (mut there, _) = server.accept().unwrap();
            let _ = there.read(&mut [0; 4096]);
            there.write_all(begun.as_bytes()).unwrap();
            there
        });
        let root = std::env::temp_dir().join(format!("ottiri-still-{}", uuid::Uuid::new_v4()));
        let own = root.join("own");
        std::fs::create_dir_all(&own).unwrap();
        let release = Release {
            product: "ottiri".into(),
            platform: PLATFORM.into(),
            commit: "0123456789ab".into(),
            time: 1_700_000_000,
            version: None,
            programs: vec![Program {
                name: crate::HOST.into(),
                size: 1000,
                sha256: "a".repeat(64),
            }],
        };
        let feed = Feed {
            base,
            keys: String::new(),
            local: true,
        };
        let mut place = place::Place::begin(&own, &release.build(), &release.programs).unwrap();
        let mut done = 0;
        let ended = feed.fetch(&release, &mut place, |now| {
            done = now;
            true
        });
        assert!(ended.unwrap_err().contains("nothing arrived"));
        assert_eq!(done, arrived);
        drop((place, held.join().unwrap()));
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_a_signed_description_for_this_computer_counts() {
        let key = keygen();
        let program = |name: &str| Program {
            name: name.into(),
            size: 5,
            sha256: "a".repeat(64),
        };
        let good = Release {
            product: "ottiri".into(),
            platform: PLATFORM.into(),
            commit: "0123456789ab".into(),
            time: 1_700_000_000,
            version: None,
            programs: PROGRAMS.iter().map(|name| program(name)).collect(),
        };
        let sent = |release: &Release, signer: &ottiri_release::test_sign::SecretKey| {
            let release = serde_json::to_string(release).unwrap();
            let signature = signer.sign(release.as_bytes(), "latest");
            serde_json::to_string(&Signed {
                release,
                signature,
                signatures: vec![],
            })
            .unwrap()
        };
        let public = key.public_b64();
        assert_eq!(read(&public, &sent(&good, &key)).unwrap(), good);
        assert!(
            read(&public, &sent(&good, &keygen())).is_err(),
            "another key"
        );
        let changed = sent(&good, &key).replace("0123456789ab", "0123456789ac");
        assert!(read(&public, &changed).is_err(), "changed after signing");
        type Change = fn(&mut Release);
        // The number is only shown, so a strange one does not stop an update.
        for (version, shown) in [
            ("0.3.14", true),
            ("0.3", false),
            ("0.3.x", false),
            ("1..2", false),
        ] {
            let mut release = good.clone();
            release.version = Some(version.into());
            let read = read(&public, &sent(&release, &key)).unwrap();
            assert_eq!(read.version().is_some(), shown, "{version}");
        }
        assert_eq!(good.version(), None);
        let bad: [Change; 7] = [
            |it| it.product = "other".into(),
            |it| it.platform = "linux-other".into(),
            |it| it.commit = "../../../../x".into(),
            |it| it.programs[1].name = "../ottiri".into(),
            |it| it.programs[1].size = PROGRAM_MAX + 1,
            |it| it.programs[1].sha256 = "short".into(),
            |it| drop(it.programs.pop()),
        ];
        for (at, change) in bad.iter().enumerate() {
            let mut release = good.clone();
            change(&mut release);
            assert!(read(&public, &sent(&release, &key)).is_err(), "case {at}");
        }
    }

    #[test]
    fn the_key_can_change_without_leaving_a_build_behind() {
        let (first, reserve, third, foreign) = (keygen(), keygen(), keygen(), keygen());
        let release = "the description";
        let signed = |by: &[&ottiri_release::test_sign::SecretKey]| {
            let mut all = by.iter().map(|key| key.sign(release.as_bytes(), "latest"));
            Signed {
                release: release.into(),
                signature: all.next().unwrap(),
                signatures: all.collect(),
            }
        };
        let old = first.public_b64();
        let now = format!("{} {}\n", first.public_b64(), reserve.public_b64());
        let next = format!("{} {}", reserve.public_b64(), third.public_b64());

        assert_eq!(signed(&[&first]).check(&now), Ok(()));
        assert_eq!(signed(&[&reserve]).check(&now), Ok(()), "the reserve");
        // The change: every build accepts the same description.
        for keys in [&old, &now, &next] {
            assert_eq!(signed(&[&first, &reserve]).check(keys), Ok(()));
        }
        // After it the first key counts for nothing.
        assert!(signed(&[&first]).check(&next).is_err());
        assert!(signed(&[&foreign, &third]).check(&now).is_err());
        assert!(signed(&[&first]).check(" ").is_err(), "no key");
        let mut changed = signed(&[&first, &reserve]);
        changed.release.push('.');
        for keys in [&old, &now, &next] {
            assert!(changed.check(keys).is_err());
        }
        // A key that cannot be read does not take the other one with it.
        assert_eq!(signed(&[&first]).check(&format!("broken {old}")), Ok(()));
    }

    #[test]
    fn a_test_server_is_on_this_machine() {
        for bad in [
            "https://get.example /k",
            "http://127.0.0.1:80.example /k",
            "http://127.0.0.1:1",
        ] {
            assert!(Feed::local(bad).is_err(), "{bad}");
        }
    }
}
