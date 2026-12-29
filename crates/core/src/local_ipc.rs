//! Short, bounded user-private IPC, shared by the counterpart client and Daemon.
//! Callers must hold their existing process-owner lock before binding or stale cleanup.
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

/// The original endpoint request deadline plus its server's shutdown cancellation.
/// Store and in-process lock admission use this same budget, never a renewed timeout.
#[derive(Clone)]
pub struct RequestBudget {
    until: Instant,
    stop: Arc<AtomicBool>,
}
impl RequestBudget {
    /// Reuse bounded lock admission for an explicit in-process operation. This carries
    /// only its original deadline/cancellation, never local confirmation authority.
    pub fn for_operation(until: Instant, stop: Arc<AtomicBool>) -> Self {
        Self { until, stop }
    }

    pub fn check(&self) -> io::Result<()> {
        if self.stop.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "counterpart endpoint is stopping",
            ));
        }
        if Instant::now() >= self.until {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "counterpart request deadline",
            ));
        }
        Ok(())
    }
    pub fn lock<'a, T>(&self, mutex: &'a Mutex<T>) -> io::Result<MutexGuard<'a, T>> {
        loop {
            self.check()?;
            match mutex.try_lock() {
                Ok(guard) => return Ok(guard),
                Err(TryLockError::Poisoned(error)) => return Ok(error.into_inner()),
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    }
}

mod native {
    use super::RequestBudget;
    use ottiri_platform::{files, local};
    use serde::{de::DeserializeOwned, Serialize};
    use std::io::{self, Read, Write};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    const IO: Duration = Duration::from_secs(5);
    const MAX: usize = ottiri_protocol::ring::companion::MAX_COMPANION_FRAME;
    use platform::denied;
    pub use platform::{check_path, private_dir, protected_connect, ProtectedListener, Stream};
    use platform::{dial_pinned, endpoint_identity, peer, Identity};
    #[cfg(test)]
    thread_local! {
        static AFTER_PIN_CHECK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
            std::cell::RefCell::new(None);
    }
    /// Pins local routing identity across a command's exchanges; not wire authority.
    /// It pins the socket's inode.
    pub struct ProtectedEndpoint {
        path: PathBuf,
        identity: Identity,
    }
    impl ProtectedEndpoint {
        pub fn pin(path: PathBuf) -> io::Result<Self> {
            let identity = endpoint_identity(&path)?;
            Ok(Self { path, identity })
        }
        pub fn exchange_until<Q: Serialize, R: DeserializeOwned>(
            &self,
            request: &Q,
            budget: &RequestBudget,
        ) -> io::Result<R> {
            budget.check()?;
            if endpoint_identity(&self.path)? != self.identity {
                return Err(denied("protected owner endpoint replaced"));
            }
            #[cfg(test)]
            {
                let hook = AFTER_PIN_CHECK.with(|slot| slot.borrow_mut().take());
                if let Some(hook) = hook {
                    hook();
                }
            }
            let reply =
                exchange_with_identity_until(&self.path, request, budget, Some(self.identity))?;
            if endpoint_identity(&self.path)? != self.identity {
                return Err(denied("protected owner endpoint replaced"));
            }
            Ok(reply)
        }
    }
    /// An accepted or opened connection with its deadline.
    struct Bounded {
        stream: Stream,
        until: Instant,
    }
    impl Bounded {
        fn io(&self) -> local::Bounded<'_> {
            local::Bounded {
                stream: &self.stream,
                until: self.until,
            }
        }
    }
    impl Read for Bounded {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            self.io().read(bytes)
        }
    }
    impl Write for Bounded {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.io().write(bytes)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    fn read<T: DeserializeOwned>(stream: &mut Bounded) -> io::Result<T> {
        let mut header = [0; 4];
        stream.read_exact(&mut header)?;
        let length = u32::from_be_bytes(header) as usize;
        if length == 0 || length > MAX {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "IPC frame bounds",
            ));
        }
        let mut bytes = vec![0; length];
        stream.read_exact(&mut bytes)?;
        serde_json::from_slice(&bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }
    fn write<T: Serialize>(stream: &mut Bounded, value: &T) -> io::Result<()> {
        let bytes = serde_json::to_vec(value)?;
        if bytes.is_empty() || bytes.len() > MAX {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "IPC frame bounds",
            ));
        }
        stream.write_all(&(bytes.len() as u32).to_be_bytes())?;
        stream.write_all(&bytes)
    }
    pub fn exchange<Q: Serialize, R: DeserializeOwned>(path: &Path, request: &Q) -> io::Result<R> {
        let budget =
            RequestBudget::for_operation(Instant::now() + IO, Arc::new(AtomicBool::new(false)));
        exchange_until(path, request, &budget)
    }
    /// Preserve an accepted operation's original bounded install allowance at local ingress.
    pub fn exchange_until<Q: Serialize, R: DeserializeOwned>(
        path: &Path,
        request: &Q,
        budget: &RequestBudget,
    ) -> io::Result<R> {
        exchange_with_identity_until(path, request, budget, None)
    }
    fn exchange_with_identity_until<Q: Serialize, R: DeserializeOwned>(
        path: &Path,
        request: &Q,
        budget: &RequestBudget,
        expected: Option<Identity>,
    ) -> io::Result<R> {
        budget.check()?;
        let before = match expected {
            Some(identity) => identity,
            None => endpoint_identity(path)?,
        };
        let until = budget.until.min(Instant::now() + IO);
        let stream = dial_pinned(path, until, before)?;
        let mut stream = Bounded { stream, until };
        write(&mut stream, request)?;
        let response = read(&mut stream)?;
        budget.check()?;
        Ok(response)
    }
    pub struct Server {
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }
    impl Server {
        /// Stop admission, cancel request budgets, drain workers and remove only our endpoint.
        /// Must run outside any lock the request handlers can acquire.
        pub fn shutdown(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
    impl Drop for Server {
        fn drop(&mut self) {
            self.shutdown();
        }
    }
    pub fn serve<Q: DeserializeOwned + Send + 'static, R: Serialize + Send + 'static>(
        path: PathBuf,
        handler: impl Fn(Q, RequestBudget) -> R + Send + Sync + 'static,
    ) -> io::Result<Server> {
        let listener = ProtectedListener::bind(path)?;
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        let handler = Arc::new(handler);
        let thread = std::thread::Builder::new()
            .name("companion-ipc".into())
            .spawn(move || {
                let mut workers = Vec::<(std::thread::JoinHandle<()>, Stream)>::new();
                while !done.load(Ordering::Acquire) {
                    let mut index = 0;
                    while index < workers.len() {
                        if workers[index].0.is_finished() {
                            let (worker, _) = workers.swap_remove(index);
                            let _ = worker.join();
                        } else {
                            index += 1;
                        }
                    }
                    if let Ok(stream) = listener.accept() {
                        if workers.len() < 4 && peer(&stream).is_ok() {
                            let Ok(shutdown) = stream.try_clone() else {
                                continue;
                            };
                            let handler = handler.clone();
                            let budget = RequestBudget {
                                until: Instant::now() + IO,
                                stop: done.clone(),
                            };
                            let worker = std::thread::spawn(move || {
                                let mut stream = Bounded {
                                    stream,
                                    until: budget.until,
                                };
                                if let Ok(request) = read(&mut stream) {
                                    if budget.check().is_ok() {
                                        let _ = write(&mut stream, &handler(request, budget));
                                    }
                                }
                            });
                            workers.push((worker, shutdown));
                        }
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                drop(listener);
                for (_, stream) in &workers {
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                }
                for (worker, _) in workers {
                    let _ = worker.join();
                }
            })?;
        Ok(Server {
            stop,
            thread: Some(thread),
        })
    }

    mod platform {
        use super::*;
        pub type Stream = local::Stream;
        /// What tells one endpoint at a path from a later one there. Where it is no file, the
        /// connection itself tells that it goes to our own user.
        pub(super) type Identity = (u64, u64);
        pub(super) fn endpoint_identity(path: &Path) -> io::Result<Identity> {
            socket_identity(path)
        }
        pub(super) fn dial_pinned(
            path: &Path,
            deadline: Instant,
            before: Identity,
        ) -> io::Result<Stream> {
            let stream = dial(path, deadline)?;
            peer(&stream)?;
            if socket_identity(path)? != before {
                return Err(denied("IPC endpoint replaced during connect"));
            }
            Ok(stream)
        }
        pub(super) fn denied(why: &str) -> io::Error {
            io::Error::new(io::ErrorKind::PermissionDenied, why)
        }
        pub fn private_dir(path: &Path) -> io::Result<()> {
            let meta = std::fs::symlink_metadata(path)?;
            let access = files::access(path)?;
            if !meta.is_dir() || !access.ours || !access.private || files::canonical(path)? != path
            {
                return Err(denied("non-private or ambiguous IPC directory"));
            }
            Ok(())
        }
        fn socket_identity(path: &Path) -> io::Result<(u64, u64)> {
            private_dir(path.parent().ok_or_else(|| denied("socket parent"))?)?;
            #[cfg(windows)]
            return Ok((0, 0));
            #[cfg(unix)]
            {
                use std::os::unix::fs::{FileTypeExt, MetadataExt};
                let meta = std::fs::symlink_metadata(path)?;
                let access = files::access(path)?;
                if !meta.file_type().is_socket() || !access.ours || !access.private {
                    return Err(denied("foreign, symlink or non-private IPC socket"));
                }
                Ok((meta.dev(), meta.ino()))
            }
        }
        pub(super) fn peer(stream: &Stream) -> io::Result<()> {
            match local::peer(stream) {
                Ok(peer) if peer.is_us() => Ok(()),
                _ => Err(denied("IPC peer uid mismatch")),
            }
        }
        pub use local::check_path;
        pub(super) use local::connect as dial;
        /// A persistent user-private endpoint. The caller must hold its process-owner lock.
        /// This shares only protection with companion IPC, not its five-second request budget.
        pub struct ProtectedListener {
            listener: local::Listener,
            path: PathBuf,
            identity: (u64, u64),
        }
        impl ProtectedListener {
            pub fn bind(path: PathBuf) -> io::Result<Self> {
                private_dir(path.parent().ok_or_else(|| denied("socket parent"))?)?;
                check_path(&path)?;
                if std::fs::symlink_metadata(&path).is_ok() {
                    let old = socket_identity(&path)?;
                    match dial(&path, Instant::now() + IO) {
                        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => {}
                        _ => {
                            return Err(io::Error::new(
                                io::ErrorKind::AddrInUse,
                                "IPC endpoint is live or ambiguous",
                            ))
                        }
                    }
                    if socket_identity(&path)? != old {
                        return Err(denied("stale IPC endpoint changed"));
                    }
                    std::fs::remove_file(&path)?;
                }
                let listener = local::bind(&path)?;
                let identity = socket_identity(&path)?;
                #[cfg(unix)]
                listener.set_nonblocking(true)?;
                Ok(Self {
                    listener,
                    path,
                    identity,
                })
            }
            /// The next connection, or `WouldBlock` when none waits.
            pub fn accept(&self) -> io::Result<Stream> {
                #[cfg(windows)]
                let stream = self.listener.accept_until(Instant::now(), &|| false);
                #[cfg(windows)]
                let stream = stream.map_err(|error| match error.kind() {
                    io::ErrorKind::TimedOut => io::ErrorKind::WouldBlock.into(),
                    _ => error,
                })?;
                #[cfg(unix)]
                let stream = local::accept(&self.listener)?;
                peer(&stream)?;
                // A non-blocking stream ignores the read/write timeouts and fails with WouldBlock.
                #[cfg(unix)]
                stream.set_nonblocking(false)?;
                Ok(stream)
            }
        }
        impl Drop for ProtectedListener {
            fn drop(&mut self) {
                if socket_identity(&self.path).ok() == Some(self.identity) {
                    let _ = local::remove(&self.path);
                }
            }
        }
        pub fn protected_connect(path: &Path, timeout: Duration) -> io::Result<Stream> {
            let before = socket_identity(path)?;
            let stream = dial(path, Instant::now() + timeout)?;
            peer(&stream)?;
            if socket_identity(path)? != before {
                return Err(denied("IPC endpoint replaced during connect"));
            }
            Ok(stream)
        }
    }
    #[cfg(all(test, unix))]
    mod tests {
        use super::*;
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::{UnixListener, UnixStream};
        fn directory() -> tempfile::TempDir {
            let dir = tempfile::tempdir().unwrap();
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            dir
        }
        #[test]
        fn private_round_trip_live_endpoint_refusal_and_owner_stale_cleanup() {
            let dir = directory();
            let path = ottiri_platform::files::canonical(dir.path())
                .unwrap()
                .join("ipc.sock");
            let server = serve(path.clone(), |value: String, _| value).unwrap();
            assert_eq!(exchange::<_, String>(&path, &"hello").unwrap(), "hello");
            assert!(serve(path.clone(), |value: String, _| value).is_err());
            assert_eq!(
                exchange::<_, String>(&path, &"still live").unwrap(),
                "still live"
            );
            drop(server);
            assert!(!path.exists());
            let stale = UnixListener::bind(&path).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            drop(stale);
            // A program that another test starts at this moment holds a copy for an instant.
            let until = Instant::now() + IO;
            while std::os::unix::net::UnixStream::connect(&path).is_ok() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            let server = serve(path.clone(), |value: String, _| value).unwrap();
            assert_eq!(
                exchange::<_, String>(&path, &"replaced stale").unwrap(),
                "replaced stale"
            );
            drop(server);
            assert!(!path.exists());
        }
        #[test]
        fn symlink_and_nonprivate_endpoint_are_denied_without_unlink() {
            let dir = directory();
            let path = ottiri_platform::files::canonical(dir.path())
                .unwrap()
                .join("ipc.sock");
            let target = dir.path().join("target");
            std::fs::write(&target, b"untouched").unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            assert!(serve(path.clone(), |value: String, _| value).is_err());
            assert!(exchange::<_, String>(&path, &"no").is_err());
            assert_eq!(std::fs::read(&target).unwrap(), b"untouched");
            std::fs::remove_file(&path).unwrap();
            let server = serve(path.clone(), |value: String, _| value).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
            assert!(exchange::<_, String>(&path, &"no").is_err());
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            drop(server);
        }
        #[test]
        fn pinned_protected_endpoint_refuses_replacement_between_exchanges() {
            let dir = directory();
            let path = ottiri_platform::files::canonical(dir.path())
                .unwrap()
                .join("ipc.sock");
            let server = serve(path.clone(), |value: String, _| value).unwrap();
            let endpoint = ProtectedEndpoint::pin(path.clone()).unwrap();
            let budget =
                RequestBudget::for_operation(Instant::now() + IO, Arc::new(AtomicBool::new(false)));
            assert_eq!(
                endpoint
                    .exchange_until::<_, String>(&"first", &budget)
                    .unwrap(),
                "first"
            );
            // Keep the old inode allocated: this is replacement, not inode reuse.
            let retained = dir.path().join("retained.sock");
            std::fs::rename(&path, &retained).unwrap();
            drop(server);
            let _successor = serve(path.clone(), |value: String, _| value).unwrap();
            assert!(endpoint
                .exchange_until::<_, String>(&"second", &budget)
                .is_err());
            assert_eq!(
                exchange::<_, String>(&path, &"successor").unwrap(),
                "successor"
            );
        }
        #[test]
        fn pinned_protected_endpoint_refuses_successor_mutation_after_initial_check() {
            use std::sync::atomic::AtomicUsize;
            let dir = directory();
            let path = ottiri_platform::files::canonical(dir.path())
                .unwrap()
                .join("ipc.sock");
            let server = serve(path.clone(), |value: String, _| value).unwrap();
            let endpoint = ProtectedEndpoint::pin(path.clone()).unwrap();
            let requests = Arc::new(AtomicUsize::new(0));
            let mutations = Arc::new(AtomicUsize::new(0));
            let (send, receive) = std::sync::mpsc::channel();
            let successor_path = path.clone();
            let retained = dir.path().join("retained.sock");
            let successor_requests = requests.clone();
            let successor_mutations = mutations.clone();
            AFTER_PIN_CHECK.with(|slot| {
                *slot.borrow_mut() = Some(Box::new(move || {
                    // Keep A's inode allocated and replace it exactly after the pin check.
                    std::fs::rename(&successor_path, retained).unwrap();
                    drop(server);
                    let successor = serve(successor_path, move |value: String, _| {
                        successor_requests.fetch_add(1, Ordering::SeqCst);
                        if value == "install" {
                            successor_mutations.fetch_add(1, Ordering::SeqCst);
                        }
                        value
                    })
                    .unwrap();
                    send.send(successor).unwrap();
                }));
            });
            let budget =
                RequestBudget::for_operation(Instant::now() + IO, Arc::new(AtomicBool::new(false)));
            let result = endpoint.exchange_until::<_, String>(&"install", &budget);
            let mut successor = receive.try_recv().expect("replacement hook ran");
            successor.shutdown();
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(
                requests.load(Ordering::SeqCst),
                0,
                "successor received request"
            );
            assert_eq!(mutations.load(Ordering::SeqCst), 0, "successor mutated");
        }
        #[test]
        fn oversized_frame_is_closed_before_handler_and_next_request_still_works() {
            let dir = directory();
            let path = ottiri_platform::files::canonical(dir.path())
                .unwrap()
                .join("ipc.sock");
            let server = serve(path.clone(), |value: String, _| value).unwrap();
            let mut stream = UnixStream::connect(&path).unwrap();
            stream.set_read_timeout(Some(IO)).unwrap();
            stream.write_all(&u32::MAX.to_be_bytes()).unwrap();
            let mut byte = [0];
            assert_eq!(stream.read(&mut byte).unwrap(), 0);
            assert_eq!(exchange::<_, String>(&path, &"bounded").unwrap(), "bounded");
            drop(server);
        }
    }
}
pub use native::ProtectedEndpoint;
pub use native::{
    check_path, exchange, exchange_until, private_dir, protected_connect, serve, ProtectedListener,
    Server, Stream,
};

/// The canonical path of a protected store, whose directory must be private.
pub fn canonical_store(path: &std::path::Path) -> io::Result<std::path::PathBuf> {
    let canonical = ottiri_platform::files::canonical(path)?;
    private_dir(&canonical)?;
    Ok(canonical)
}

/// The socket of the Host's companion service in its store.
pub fn companion_endpoint(store: &std::path::Path) -> io::Result<std::path::PathBuf> {
    private_dir(store)?;
    Ok(store.join("companion.sock"))
}

/// The socket of the Host broker in the Desktop's store.
pub fn host_broker_endpoint(store: &std::path::Path) -> io::Result<std::path::PathBuf> {
    private_dir(store)?;
    Ok(store.join("host-broker.sock"))
}

/// What a broker's hello binds to: the hash of its store's canonical path.
pub fn host_broker_profile(store: &std::path::Path) -> io::Result<String> {
    use sha2::{Digest, Sha256};
    private_dir(store)?;
    Ok(format!(
        "{:x}",
        Sha256::digest(store.as_os_str().as_encoded_bytes())
    ))
}
