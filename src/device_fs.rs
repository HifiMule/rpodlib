// SPDX-License-Identifier: LGPL-2.1-or-later
//
// Copyright (C) 2026 rpodlib contributors.
// Ported from the gtkpod libgpod library (LGPL-2.1-or-later).
//
// This file is free software; you can redistribute it and/or modify it
// under the terms of the GNU Lesser General Public License as published
// by the Free Software Foundation; either version 2.1 of the License,
// or (at your option) any later version.
//
// This file is distributed in the hope that it will be useful, but
// WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU
// Lesser General Public License for more details.
//
// You should have received a copy of the GNU Lesser General Public
// License along with this code; if not, see <https://www.gnu.org/licenses/>.

//! Filesystem abstraction for device I/O.
//!
//! [`DeviceFs`] abstracts over local-disk and AFC-backed filesystems so that
//! rpodlib's read/write paths (paths, iTunesDB, artwork, SysInfo, etc.) can
//! run either against a mounted iPod directory or against an iPhone over AFC.
//!
//! # Implementations
//!
//! - [`LocalFs`] — wraps `std::fs` for mounted iPods (always available).
//! - [`AfcFs`] — backed by an [`idevice`] `AfcClient` over an active sync
//!   session (requires the `iphone` Cargo feature).
//!
//! # Design notes
//!
//! The trait is **synchronous** because the entire rpodlib codebase is sync.
//! [`AfcFs`] internally drives the async `AfcClient` with a dedicated Tokio
//! runtime via `block_on`, matching the pattern already used in
//! [`crate::iphone`].

use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

/// Error returned by [`DeviceFs`] operations.
#[derive(Debug)]
pub enum FsError {
    /// Local I/O error (from `std::fs`).
    Io(std::io::Error),
    /// Device/AFC transport or protocol error.
    Device(String),
    /// Path contains interior NUL bytes.
    InvalidPath(PathBuf),
}

impl std::fmt::Display for FsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Device(msg) => write!(f, "device error: {msg}"),
            Self::InvalidPath(p) => write!(f, "invalid path: {}", p.display()),
        }
    }
}

impl std::error::Error for FsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for FsError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<FsError> for crate::Error {
    fn from(e: FsError) -> Self {
        crate::Error::parse(crate::ErrorKind::Io, e.to_string())
    }
}

/// Convenience result alias for [`DeviceFs`] operations.
pub type FsResult<T> = std::result::Result<T, FsError>;

// ---------------------------------------------------------------------------
// Metadata
// ---------------------------------------------------------------------------

/// File metadata returned by [`DeviceFs::metadata`].
#[derive(Debug, Clone)]
pub struct FsMetadata {
    /// File size in bytes.
    pub size: u64,
    /// True if the path is a directory.
    pub is_dir: bool,
    /// True if the path is a regular file.
    pub is_file: bool,
}

// ---------------------------------------------------------------------------
// Trait
// ---------------------------------------------------------------------------

/// A filesystem that rpodlib can read from and write to.
///
/// Paths are always absolute device paths (e.g. `/iTunes_Control/iTunes/iTunesDB`
/// on an iPhone, or host paths for [`LocalFs`]). Implementations are
/// responsible for any path translation.
///
/// All methods are synchronous. Implementations that wrap async transports
/// (like AFC) should drive them with an internal runtime.
pub trait DeviceFs {
    /// Read the entire contents of a file.
    fn read(&self, path: &str) -> FsResult<Vec<u8>>;

    /// Write (create or truncate) a file with the given bytes.
    fn write(&self, path: &str, data: &[u8]) -> FsResult<()>;

    /// Append bytes to a file (create if missing).
    fn append(&self, path: &str, data: &[u8]) -> FsResult<()>;

    /// Return `true` if the path exists (file or directory).
    fn exists(&self, path: &str) -> bool;

    /// Return `true` if the path is a directory.
    fn is_dir(&self, path: &str) -> bool;

    /// Return `true` if the path is a regular file.
    fn is_file(&self, path: &str) -> bool;

    /// Get metadata for a path.
    fn metadata(&self, path: &str) -> FsResult<FsMetadata>;

    /// List the entries in a directory. Returns entry names (not full paths).
    fn list_dir(&self, path: &str) -> FsResult<Vec<String>>;

    /// Create a single directory. Fails if the parent does not exist.
    fn create_dir(&self, path: &str) -> FsResult<()>;

    /// Create a directory and all missing parents.
    fn create_dir_all(&self, path: &str) -> FsResult<()>;

    /// Remove a file.
    fn remove_file(&self, path: &str) -> FsResult<()>;

    /// Remove an empty directory.
    fn remove_dir(&self, path: &str) -> FsResult<()>;

    /// Remove a directory and all its contents recursively.
    fn remove_dir_all(&self, path: &str) -> FsResult<()>;

    /// Rename (move) a file or directory.
    fn rename(&self, from: &str, to: &str) -> FsResult<()>;
}

// ---------------------------------------------------------------------------
// LocalFs — wraps std::fs
// ---------------------------------------------------------------------------

/// A [`DeviceFs`] backed by the local host filesystem.
///
/// Paths are used as-is (host paths). This is the implementation used for
/// mounted iPods.
#[derive(Debug, Clone, Default)]
pub struct LocalFs;

impl LocalFs {
    pub fn new() -> Self {
        Self
    }
}

impl DeviceFs for LocalFs {
    fn read(&self, path: &str) -> FsResult<Vec<u8>> {
        Ok(std::fs::read(path)?)
    }

    fn write(&self, path: &str, data: &[u8]) -> FsResult<()> {
        Ok(std::fs::write(path, data)?)
    }

    fn append(&self, path: &str, data: &[u8]) -> FsResult<()> {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        Ok(f.write_all(data)?)
    }

    fn exists(&self, path: &str) -> bool {
        Path::new(path).exists()
    }

    fn is_dir(&self, path: &str) -> bool {
        Path::new(path).is_dir()
    }

    fn is_file(&self, path: &str) -> bool {
        Path::new(path).is_file()
    }

    fn metadata(&self, path: &str) -> FsResult<FsMetadata> {
        let md = std::fs::metadata(path)?;
        Ok(FsMetadata {
            size: md.len(),
            is_dir: md.is_dir(),
            is_file: md.is_file(),
        })
    }

    fn list_dir(&self, path: &str) -> FsResult<Vec<String>> {
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            entries.push(entry.file_name().to_string_lossy().into_owned());
        }
        Ok(entries)
    }

    fn create_dir(&self, path: &str) -> FsResult<()> {
        Ok(std::fs::create_dir(path)?)
    }

    fn create_dir_all(&self, path: &str) -> FsResult<()> {
        Ok(std::fs::create_dir_all(path)?)
    }

    fn remove_file(&self, path: &str) -> FsResult<()> {
        Ok(std::fs::remove_file(path)?)
    }

    fn remove_dir(&self, path: &str) -> FsResult<()> {
        Ok(std::fs::remove_dir(path)?)
    }

    fn remove_dir_all(&self, path: &str) -> FsResult<()> {
        Ok(std::fs::remove_dir_all(path)?)
    }

    fn rename(&self, from: &str, to: &str) -> FsResult<()> {
        Ok(std::fs::rename(from, to)?)
    }
}

// ---------------------------------------------------------------------------
// AfcFs — backed by idevice AfcClient (iphone feature)
// ---------------------------------------------------------------------------

#[cfg(feature = "iphone")]
mod afc {
    use super::*;
    use idevice::afc::{
        errors::AfcError,
        opcode::{AfcFopenMode, AfcOpcode},
        packet::{AfcPacket, AfcPacketHeader},
        AfcClient, MAGIC,
    };
    use idevice::IdeviceError;

    /// A [`DeviceFs`] backed by an AFC connection to an iPhone/iPod touch.
    ///
    /// Paths are absolute device paths (e.g. `/iTunes_Control/iTunes/iTunesDB`).
    ///
    /// Each method drives the async [`AfcClient`] through a dedicated Tokio
    /// runtime. The `AfcClient` is shared via `&self` — AFC is a
    /// request/response protocol over a single socket, so calls are
    /// serialized by the runtime.
    pub struct AfcFs {
        afc: std::sync::Arc<std::sync::Mutex<AfcClient>>,
        rt: tokio::runtime::Runtime,
    }

    impl std::fmt::Debug for AfcFs {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("AfcFs").finish_non_exhaustive()
        }
    }

    /// Map an [`IdeviceError`] to [`FsError`].
    fn map_err(e: IdeviceError) -> FsError {
        match e {
            IdeviceError::Afc(AfcError::ObjectNotFound) => FsError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "AFC: object not found",
            )),
            IdeviceError::Afc(AfcError::ObjectIsDir) => FsError::Io(std::io::Error::new(
                std::io::ErrorKind::IsADirectory,
                "AFC: object is a directory",
            )),
            IdeviceError::Afc(afc_err) => FsError::Device(format!("AFC error: {afc_err}")),
            other => FsError::Device(other.to_string()),
        }
    }

    /// Check if an error indicates the path does not exist.
    fn is_not_found(e: &IdeviceError) -> bool {
        matches!(e, IdeviceError::Afc(AfcError::ObjectNotFound))
    }

    /// Build a raw AFC packet with a header-only payload.
    fn header_packet(op: AfcOpcode, header_payload: Vec<u8>) -> AfcPacket {
        let len = header_payload.len() as u64 + AfcPacketHeader::LEN;
        AfcPacket {
            header: AfcPacketHeader {
                magic: MAGIC,
                entire_len: len,
                header_payload_len: len,
                packet_num: 0,
                operation: op,
            },
            header_payload,
            payload: Vec::new(),
        }
    }

    /// Build a raw AFC packet with both header payload and data payload.
    fn data_packet(op: AfcOpcode, header_payload: Vec<u8>, data: Vec<u8>) -> AfcPacket {
        let hlen = header_payload.len() as u64 + AfcPacketHeader::LEN;
        AfcPacket {
            header: AfcPacketHeader {
                magic: MAGIC,
                entire_len: hlen + data.len() as u64,
                header_payload_len: hlen,
                packet_num: 0,
                operation: op,
            },
            header_payload,
            payload: data,
        }
    }

    impl AfcFs {
        /// Wrap an existing [`AfcClient`] (typically obtained from
        /// [`crate::iphone::IphoneSyncContext`]).
        pub fn new(afc: AfcClient) -> Self {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("failed to create Tokio runtime for AfcFs");
            Self {
                afc: std::sync::Arc::new(std::sync::Mutex::new(afc)),
                rt,
            }
        }

        /// Run an async operation against the locked AFC client.
        ///
        /// The closure receives `&mut AfcClient` and returns a boxed future
        /// producing a `FsResult`. The explicit `'a` lifetime on the closure
        /// ties the future to the borrow of the AFC client.
        fn run<T, F>(&self, f: F) -> FsResult<T>
        where
            T: Send + 'static,
            F: for<'a> FnOnce(&'a mut AfcClient) -> std::pin::Pin<Box<dyn std::future::Future<Output = FsResult<T>> + Send + 'a>> + Send,
        {
            let (tx, rx) = std::sync::mpsc::channel();
            let afc = std::sync::Arc::clone(&self.afc);
            self.rt.block_on(async move {
                let mut guard = afc.lock().expect("AfcFs mutex poisoned");
                let fut = f(&mut *guard);
                let result = fut.await;
                let _ = tx.send(result);
            });
            rx.recv().unwrap_or_else(|_| {
                Err(FsError::Device("AFC runtime channel dropped".into()))
            })
        }

        /// Send a packet and read the response.
        async fn roundtrip(afc: &mut AfcClient, packet: AfcPacket) -> FsResult<AfcPacket> {
            afc.send(packet).await.map_err(map_err)?;
            afc.read().await.map_err(map_err)
        }

        /// AFC FileOpen — returns the file descriptor (u64).
        async fn file_open(afc: &mut AfcClient, path: &str, mode: AfcFopenMode) -> FsResult<u64> {
            let mut hp = (mode as u64).to_le_bytes().to_vec();
            hp.extend(path.as_bytes());
            let res = Self::roundtrip(afc, header_packet(AfcOpcode::FileOpen, hp)).await?;
            if res.header_payload.len() < 8 {
                return Err(FsError::Device(
                    "AFC FileOpen response too short for fd".into(),
                ));
            }
            Ok(u64::from_le_bytes(res.header_payload[..8].try_into().unwrap()))
        }

        /// AFC FileClose.
        async fn file_close(afc: &mut AfcClient, fd: u64) -> FsResult<()> {
            Self::roundtrip(afc, header_packet(AfcOpcode::FileClose, fd.to_le_bytes().to_vec()))
                .await?;
            Ok(())
        }

        /// AFC FileRead — read up to `len` bytes from `fd`.
        async fn file_read(afc: &mut AfcClient, fd: u64, len: u32) -> FsResult<Vec<u8>> {
            let hp = [fd.to_le_bytes(), (len as u64).to_le_bytes()].concat();
            let res = Self::roundtrip(afc, header_packet(AfcOpcode::Read, hp)).await?;
            Ok(res.payload)
        }

        /// AFC FileWrite — write data to `fd`.
        async fn file_write(afc: &mut AfcClient, fd: u64, data: &[u8]) -> FsResult<()> {
            let hp = fd.to_le_bytes().to_vec();
            Self::roundtrip(afc, data_packet(AfcOpcode::Write, hp, data.to_vec())).await?;
            Ok(())
        }

        /// Read the entire contents of an open file descriptor.
        async fn read_fd_entire(afc: &mut AfcClient, fd: u64) -> FsResult<Vec<u8>> {
            let chunk = 65536u32;
            let mut out = Vec::new();
            loop {
                let data = Self::file_read(afc, fd, chunk).await?;
                if data.is_empty() {
                    break;
                }
                out.extend_from_slice(&data);
                if (data.len() as u32) < chunk {
                    break;
                }
            }
            Ok(out)
        }
    }

    impl DeviceFs for AfcFs {
        fn read(&self, path: &str) -> FsResult<Vec<u8>> {
            let path = path.to_string();
            self.run(move |afc| Box::pin(async move {
                let fd = Self::file_open(afc, &path, AfcFopenMode::RdOnly).await?;
                let result = Self::read_fd_entire(afc, fd).await;
                let _ = Self::file_close(afc, fd).await;
                result
            }))
        }

        fn write(&self, path: &str, data: &[u8]) -> FsResult<()> {
            let path = path.to_string();
            let data = data.to_vec();
            self.run(move |afc| Box::pin(async move {
                let fd = Self::file_open(afc, &path, AfcFopenMode::Wr).await?;
                let result = Self::file_write(afc, fd, &data).await;
                let _ = Self::file_close(afc, fd).await;
                result
            }))
        }

        fn append(&self, path: &str, data: &[u8]) -> FsResult<()> {
            let path = path.to_string();
            let data = data.to_vec();
            self.run(move |afc| Box::pin(async move {
                let fd = Self::file_open(afc, &path, AfcFopenMode::RdAppend).await?;
                let result = Self::file_write(afc, fd, &data).await;
                let _ = Self::file_close(afc, fd).await;
                result
            }))
        }

        fn exists(&self, path: &str) -> bool {
            self.metadata(path).is_ok()
        }

        fn is_dir(&self, path: &str) -> bool {
            self.metadata(path).map(|m| m.is_dir).unwrap_or(false)
        }

        fn is_file(&self, path: &str) -> bool {
            self.metadata(path).map(|m| m.is_file).unwrap_or(false)
        }

        fn metadata(&self, path: &str) -> FsResult<FsMetadata> {
            let path = path.to_string();
            self.run(move |afc| Box::pin(async move {
                let info = afc.get_file_info(path).await.map_err(map_err)?;
                Ok(FsMetadata {
                    size: info.size as u64,
                    is_dir: info.st_ifmt == "S_IFDIR",
                    is_file: info.st_ifmt == "S_IFREG",
                })
            }))
        }

        fn list_dir(&self, path: &str) -> FsResult<Vec<String>> {
            let path = path.to_string();
            self.run(move |afc| Box::pin(async move {
                let entries = afc.list_dir(path).await.map_err(map_err)?;
                Ok(entries
                    .into_iter()
                    .filter(|e| e != "." && e != "..")
                    .collect())
            }))
        }

        fn create_dir(&self, path: &str) -> FsResult<()> {
            let path = path.to_string();
            self.run(move |afc| Box::pin(async move {
                afc.mk_dir(path).await.map_err(map_err)
            }))
        }

        fn create_dir_all(&self, path: &str) -> FsResult<()> {
            let path = path.to_string();
            self.run(move |afc| Box::pin(async move {
                let components: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
                let mut current = String::new();
                for comp in components {
                    current.push('/');
                    current.push_str(comp);
                    match afc.mk_dir(current.clone()).await {
                        Ok(()) => {}
                        Err(e) => {
                            // If it already exists as a directory, that's fine.
                            if is_not_found(&e) {
                                return Err(map_err(e));
                            }
                            let is_dir = afc
                                .get_file_info(current.clone())
                                .await
                                .map(|i| i.st_ifmt == "S_IFDIR")
                                .unwrap_or(false);
                            if !is_dir {
                                return Err(map_err(e));
                            }
                        }
                    }
                }
                Ok(())
            }))
        }

        fn remove_file(&self, path: &str) -> FsResult<()> {
            let path = path.to_string();
            self.run(move |afc| Box::pin(async move {
                afc.remove(path).await.map_err(map_err)
            }))
        }

        fn remove_dir(&self, path: &str) -> FsResult<()> {
            let path = path.to_string();
            self.run(move |afc| Box::pin(async move {
                afc.remove(path).await.map_err(map_err)
            }))
        }

        fn remove_dir_all(&self, path: &str) -> FsResult<()> {
            let path = path.to_string();
            self.run(move |afc| Box::pin(async move {
                afc.remove_all(path).await.map_err(map_err)
            }))
        }

        fn rename(&self, from: &str, to: &str) -> FsResult<()> {
            let from = from.to_string();
            let to = to.to_string();
            self.run(move |afc| Box::pin(async move {
                afc.rename(from, to).await.map_err(map_err)
            }))
        }
    }
}

#[cfg(feature = "iphone")]
pub use afc::AfcFs;

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        root: PathBuf,
    }

    impl TempDir {
        fn new() -> Self {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "rpodlib-devicefs-{}-{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn path(&self, rel: &str) -> String {
            self.root.join(rel).to_string_lossy().into_owned()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn local() -> LocalFs {
        LocalFs::new()
    }

    #[test]
    fn write_and_read_roundtrip() {
        let fs = local();
        let tmp = TempDir::new();
        let p = tmp.path("test.txt");
        fs.write(&p, b"hello world").unwrap();
        assert_eq!(fs.read(&p).unwrap(), b"hello world");
    }

    #[test]
    fn exists_is_dir_is_file() {
        let fs = local();
        let tmp = TempDir::new();
        let file = tmp.path("a.txt");
        let dir = tmp.path("subdir");
        fs.write(&file, b"x").unwrap();
        fs.create_dir(&dir).unwrap();

        assert!(fs.exists(&file));
        assert!(fs.exists(&dir));
        assert!(!fs.exists(&tmp.path("missing")));
        assert!(fs.is_file(&file));
        assert!(!fs.is_dir(&file));
        assert!(fs.is_dir(&dir));
        assert!(!fs.is_file(&dir));
    }

    #[test]
    fn metadata_reports_size_and_type() {
        let fs = local();
        let tmp = TempDir::new();
        let p = tmp.path("m.bin");
        fs.write(&p, &[0u8; 42]).unwrap();
        let md = fs.metadata(&p).unwrap();
        assert_eq!(md.size, 42);
        assert!(md.is_file);
        assert!(!md.is_dir);
    }

    #[test]
    fn list_dir_returns_entries() {
        let fs = local();
        let tmp = TempDir::new();
        fs.write(&tmp.path("a.txt"), b"a").unwrap();
        fs.write(&tmp.path("b.txt"), b"b").unwrap();
        fs.create_dir(&tmp.path("sub")).unwrap();
        let mut entries = fs.list_dir(&tmp.root.to_string_lossy()).unwrap();
        entries.sort();
        assert_eq!(entries, vec!["a.txt", "b.txt", "sub"]);
    }

    #[test]
    fn create_dir_all_creates_parents() {
        let fs = local();
        let tmp = TempDir::new();
        let deep = tmp.path("a/b/c");
        fs.create_dir_all(&deep).unwrap();
        assert!(fs.is_dir(&deep));
    }

    #[test]
    fn remove_file_and_dir() {
        let fs = local();
        let tmp = TempDir::new();
        let p = tmp.path("rm.txt");
        fs.write(&p, b"x").unwrap();
        fs.remove_file(&p).unwrap();
        assert!(!fs.exists(&p));

        let d = tmp.path("rmdir");
        fs.create_dir(&d).unwrap();
        fs.remove_dir(&d).unwrap();
        assert!(!fs.exists(&d));
    }

    #[test]
    fn remove_dir_all_recurses() {
        let fs = local();
        let tmp = TempDir::new();
        let deep = tmp.path("tree/leaf");
        fs.create_dir_all(&deep).unwrap();
        fs.write(&tmp.path("tree/leaf/f.txt"), b"x").unwrap();
        fs.remove_dir_all(&tmp.path("tree")).unwrap();
        assert!(!fs.exists(&tmp.path("tree")));
    }

    #[test]
    fn rename_moves_file() {
        let fs = local();
        let tmp = TempDir::new();
        let src = tmp.path("old.txt");
        let dst = tmp.path("new.txt");
        fs.write(&src, b"data").unwrap();
        fs.rename(&src, &dst).unwrap();
        assert!(!fs.exists(&src));
        assert_eq!(fs.read(&dst).unwrap(), b"data");
    }

    #[test]
    fn append_adds_to_file() {
        let fs = local();
        let tmp = TempDir::new();
        let p = tmp.path("app.txt");
        fs.write(&p, b"AB").unwrap();
        fs.append(&p, b"CD").unwrap();
        assert_eq!(fs.read(&p).unwrap(), b"ABCD");
    }

    #[test]
    fn read_missing_file_errors() {
        let fs = local();
        let tmp = TempDir::new();
        let result = fs.read(&tmp.path("nope"));
        assert!(result.is_err());
    }

    #[test]
    fn fs_error_converts_to_crate_error() {
        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "test");
        let fs_err: FsError = io_err.into();
        let crate_err: crate::Error = fs_err.into();
        assert_eq!(crate_err.kind(), crate::ErrorKind::Io);
    }
}
