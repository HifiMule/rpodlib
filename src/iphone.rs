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

//! iPhone sync support — port of `itdb_iphone.c` from gtkpod/libgpod.
//!
//! Requires the `iphone` Cargo feature, which brings in the [`idevice`] and
//! [`tokio`] crates.  All async entry points are wrapped in synchronous
//! helpers via [`tokio::runtime::Runtime::block_on`] for the FFI layer.
//!
//! ## Parity
//!
//! | C function | Rust equivalent |
//! |---|---|
//! | `itdb_iphone_post_notification` | [`post_notification`] (private) |
//! | `itdb_iphone_start_sync` | [`start_sync`] |
//! | `itdb_iphone_stop_sync` | [`stop_sync`] |
//!
//! `itdb_start_sync` / `itdb_stop_sync` (the `Itdb_iTunesDB`-level wrappers
//! in `itdb_itunesdb.c`) are exposed as [`ItunesDb::start_sync`] /
//! [`ItunesDb::stop_sync`] in the `itunesdb` module; see those docs.
//!
//! ## File locking
//!
//! The `idevice` crate does not yet expose `file_lock` as a high-level API.
//! This module implements it by:
//! 1. Opening the lock file with `AfcClient::open_owned` to obtain the raw fd.
//! 2. Extracting the underlying `AfcClient` via
//!    `OwnedFileDescriptor::get_inner_afc` (the file stays open on the device).
//! 3. Sending `AfcOpcode::FileLock` packets directly via `AfcClient::send` /
//!    `AfcClient::read`.
//! 4. Sending `AfcOpcode::FileClose` in `stop_sync`.

use idevice::{
    afc::{
        errors::AfcError,
        file::OwnedFileDescriptor,
        opcode::{AfcFopenMode, AfcOpcode},
        packet::{AfcPacket, AfcPacketHeader},
        AfcClient, MAGIC,
    },
    lockdown::LockdownClient,
    notification_proxy::NotificationProxyClient,
    provider::{IdeviceProvider, UsbmuxdProvider},
    usbmuxd::{Connection, UsbmuxdAddr, UsbmuxdConnection},
    IdeviceError, IdeviceService,
};

// Notification strings from libgpod/itdb_iphone.c (mirrors NP_SYNC_* macros).
const NP_SYNC_WILL_START: &str = "com.apple.itunes-mobdev.syncWillStart";
const NP_SYNC_LOCK_REQUEST: &str = "com.apple.itunes-mobdev.syncLockRequest";
const NP_SYNC_DID_START: &str = "com.apple.itunes-mobdev.syncDidStart";
const NP_SYNC_DID_FINISH: &str = "com.apple.itunes-mobdev.syncDidFinish";
const NP_SYNC_FAILED_TO_START: &str = "com.apple.itunes-mobdev.syncFailedToStart";

const LOCK_ATTEMPTS: usize = 50;
const LOCK_EX: u64 = 2; // LOCK_EX from POSIX flock (AFC_LOCK_EX)
const LOCK_UN: u64 = 8; // LOCK_UN from POSIX flock (AFC_LOCK_UN)

/// Opaque sync context held by the caller between `start_sync` and
/// `stop_sync`.
///
/// Mirrors `struct itdbprep_int` / `itdbprep_t` from `itdb_iphone.c`.
pub struct IphoneSyncContext {
    afc: AfcClient,
    lock_fd: u64,
    provider: UsbmuxdProvider,
}

impl std::fmt::Debug for IphoneSyncContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IphoneSyncContext")
            .field("lock_fd", &self.lock_fd)
            .finish_non_exhaustive()
    }
}

// `IphoneSyncContext` holds a live device connection and cannot be
// meaningfully cloned.  Cloning an `ItunesDb` while a sync is active yields
// a clone with no active context — callers must call `start_sync` again on
// the clone if needed.
impl Clone for IphoneSyncContext {
    fn clone(&self) -> Self {
        panic!("IphoneSyncContext cannot be cloned — it holds a live device connection");
    }
}

/// Map an `IdeviceError` to a crate `Error`.
fn idevice_err(e: IdeviceError) -> crate::Error {
    crate::Error::parse(crate::ErrorKind::Io, e.to_string())
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Start the notification proxy service via a fresh lockdown session and post
/// `notification_name`.
///
/// Mirrors `itdb_iphone_post_notification` in `itdb_iphone.c`.  A new
/// lockdown client is opened for each call (matching the C pattern of passing
/// an already-open lockdown client to the helper).
async fn post_notification(
    provider: &UsbmuxdProvider,
    notification_name: &str,
) -> Result<(), IdeviceError> {
    let mut lockdown = LockdownClient::connect(provider).await?;
    let (np_port, _ssl) = lockdown
        .start_service("com.apple.mobile.notification_proxy")
        .await?;
    let np_idevice = provider.connect(np_port).await?;
    let mut np = NotificationProxyClient::new(np_idevice);
    np.post_notification(notification_name).await
}

/// Send a raw `AfcOpcode::FileLock` packet.
///
/// The `idevice` crate does not yet expose `file_lock` at the high-level API.
/// The wire format is `[fd as u64 LE, op as u64 LE]` in the header payload,
/// matching libimobiledevice's `afc_file_lock` implementation.
async fn afc_file_lock_raw(afc: &mut AfcClient, fd: u64, op: u64) -> Result<(), IdeviceError> {
    let header_payload = [fd.to_le_bytes(), op.to_le_bytes()].concat();
    let header_len = header_payload.len() as u64 + AfcPacketHeader::LEN;
    let packet = AfcPacket {
        header: AfcPacketHeader {
            magic: MAGIC,
            entire_len: header_len,
            header_payload_len: header_len,
            packet_num: 0,
            operation: AfcOpcode::FileLock,
        },
        header_payload,
        payload: Vec::new(),
    };
    afc.send(packet).await?;
    afc.read().await?;
    Ok(())
}

/// Send a raw `AfcOpcode::FileClose` packet.
async fn afc_file_close_raw(afc: &mut AfcClient, fd: u64) -> Result<(), IdeviceError> {
    let header_payload = fd.to_le_bytes().to_vec();
    let header_len = header_payload.len() as u64 + AfcPacketHeader::LEN;
    let packet = AfcPacket {
        header: AfcPacketHeader {
            magic: MAGIC,
            entire_len: header_len,
            header_payload_len: header_len,
            packet_num: 0,
            operation: AfcOpcode::FileClose,
        },
        header_payload,
        payload: Vec::new(),
    };
    afc.send(packet).await?;
    afc.read().await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Connect to an iPhone/iPod touch via usbmuxd, acquire the iTunes sync lock,
/// and return an [`IphoneSyncContext`] that must be released by [`stop_sync`].
///
/// Mirrors `itdb_iphone_start_sync` in `itdb_iphone.c`.  The `uuid` string is
/// the FireWire GUID / UDID returned by [`crate::device::FlatSysInfo::get_uuid`].
///
/// Steps performed (matching the C implementation):
/// 1. Connect to usbmuxd and locate the device by UDID.
/// 2. Open a lockdown session.
/// 3. Post `syncWillStart` notification.
/// 4. Start AFC service and open `/com.apple.itunes.lock_sync`.
/// 5. Post `syncLockRequest` notification.
/// 6. Acquire an exclusive lock (up to 50 attempts, 200 ms apart).
/// 7. Post `syncDidStart` notification.
pub async fn start_sync(uuid: &str) -> crate::Result<IphoneSyncContext> {
    // Connect to usbmuxd and locate device by UDID.
    let mut muxd = UsbmuxdConnection::default().await.map_err(idevice_err)?;
    let device = muxd.get_device(uuid).await.map_err(idevice_err)?;
    let provider = device.to_provider(UsbmuxdAddr::default(), "rpodlib");

    // Open lockdown session.
    let mut lockdown = LockdownClient::connect(&provider)
        .await
        .map_err(idevice_err)?;

    // Post syncWillStart.
    post_notification(&provider, NP_SYNC_WILL_START)
        .await
        .map_err(idevice_err)?;

    // Start AFC service.
    let (afc_port, _ssl) = lockdown
        .start_service("com.apple.afc")
        .await
        .map_err(idevice_err)?;
    let afc_idevice = provider.connect(afc_port).await.map_err(idevice_err)?;
    let afc = AfcClient::new(afc_idevice);

    // Open the lock file.  `open_owned` consumes `afc`; we extract it back
    // with `get_inner_afc` (unsafe but safe in context: the device-side fd
    // stays open and we track it in `lock_fd`).
    let owned_fd: OwnedFileDescriptor = afc
        .open_owned("/com.apple.itunes.lock_sync", AfcFopenMode::Rw)
        .await
        .map_err(idevice_err)?;
    let lock_fd = owned_fd.as_raw_fd();
    // SAFETY: we intentionally keep the device-side file descriptor open and
    // manage its lifetime manually (unlock + close in stop_sync).
    let mut afc = unsafe { owned_fd.get_inner_afc() };

    // Post syncLockRequest.
    post_notification(&provider, NP_SYNC_LOCK_REQUEST)
        .await
        .map_err(idevice_err)?;

    // Acquire exclusive lock with retry (mirrors the `for` loop in C).
    let mut lock_acquired = false;
    for _ in 0..LOCK_ATTEMPTS {
        match afc_file_lock_raw(&mut afc, lock_fd, LOCK_EX).await {
            Ok(()) => {
                lock_acquired = true;
                break;
            }
            Err(IdeviceError::Afc(AfcError::OpWouldBlock)) => {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            Err(e) => {
                let _ = post_notification(&provider, NP_SYNC_FAILED_TO_START).await;
                return Err(idevice_err(e));
            }
        }
    }
    if !lock_acquired {
        let _ = post_notification(&provider, NP_SYNC_FAILED_TO_START).await;
        return Err(crate::Error::parse(
            crate::ErrorKind::Io,
            "Timeout while acquiring iTunes sync lock",
        ));
    }

    // Post syncDidStart.
    post_notification(&provider, NP_SYNC_DID_START)
        .await
        .map_err(idevice_err)?;

    Ok(IphoneSyncContext {
        afc,
        lock_fd,
        provider,
    })
}

/// Retrieve the device-provided SQLite post-processing commands via lockdown.
pub async fn discover_postprocess_commands(uuid: &str) -> crate::Result<Vec<String>> {
    let mut muxd = UsbmuxdConnection::default().await.map_err(idevice_err)?;
    let device = muxd.get_device(uuid).await.map_err(idevice_err)?;
    let provider = device.to_provider(UsbmuxdAddr::default(), "rpodlib");
    let mut lockdown = LockdownClient::connect(&provider)
        .await
        .map_err(idevice_err)?;
    let value = lockdown
        .get_value(
            None,
            Some("com.apple.mobile.iTunes.SQLMusicLibraryPostProcessCommands"),
        )
        .await
        .map_err(idevice_err)?;
    let mut xml = Vec::new();
    value
        .to_writer_xml(&mut xml)
        .map_err(|e| crate::Error::parse(crate::ErrorKind::Plist, e.to_string()))?;
    let xml = String::from_utf8(xml)
        .map_err(|e| crate::Error::parse(crate::ErrorKind::Plist, e.to_string()))?;
    let value = crate::plist::parse_xml(&xml)?;
    Ok(crate::sqlite::select_postprocess_commands(&value)
        .into_iter()
        .map(str::to_owned)
        .collect())
}

/// Release the iTunes sync lock, clean up temp files, and notify the device
/// that the sync session has ended.
///
/// Mirrors `itdb_iphone_stop_sync` in `itdb_iphone.c`.
///
/// Steps performed:
/// 1. Remove `.status-com.apple.itdprep.command.runPostProcess` temp file.
/// 2. Remove `ddd.itdbm` temp file.
/// 3. Unlock and close the sync lock file.
/// 4. Post `syncDidFinish` notification via a new lockdown session.
pub async fn stop_sync(mut ctx: IphoneSyncContext) -> crate::Result<()> {
    // Remove temp files (errors are silently ignored, matching the C code's
    // `afc_remove_path` return-value checks with `!= IDEVICE_E_SUCCESS`
    // fprintf pattern — only a warning, not a hard error).
    let _ = ctx
        .afc
        .remove(
            "/iTunes_Control/iTunes/iTunes Library.itlp/DBTemp\
             /.status-com.apple.itdprep.command.runPostProcess",
        )
        .await;
    let _ = ctx
        .afc
        .remove("/iTunes_Control/iTunes/iTunes Library.itlp/DBTemp/ddd.itdbm")
        .await;

    // Unlock and close the sync lock file.
    let _ = afc_file_lock_raw(&mut ctx.afc, ctx.lock_fd, LOCK_UN).await;
    let _ = afc_file_close_raw(&mut ctx.afc, ctx.lock_fd).await;

    // Post syncDidFinish via a fresh lockdown session (mirrors the
    // `lockdownd_client_new_with_handshake` call in `itdb_iphone_stop_sync`).
    post_notification(&ctx.provider, NP_SYNC_DID_FINISH)
        .await
        .map_err(idevice_err)
}

// ---------------------------------------------------------------------------
// Device enumeration
// ---------------------------------------------------------------------------

/// How a device is connected to the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceConnection {
    /// Connected via USB.
    Usb,
    /// Connected via WiFi/network with an IP address.
    Network(String),
}

/// A connected iOS device discovered via usbmuxd.
#[derive(Debug, Clone)]
pub struct ConnectedDevice {
    /// Unique Device Identifier (UDID).
    pub udid: String,
    /// How the device is connected.
    pub connection: DeviceConnection,
    /// Device name (e.g. "Alice's iPhone"), fetched via lockdown. `None` if
    /// the device could not be queried (e.g. locked or unpaired).
    pub name: Option<String>,
    /// Whether a pairing record exists for this device (i.e. the host is
    /// trusted / paired with it).
    pub paired: bool,
}

impl From<&Connection> for DeviceConnection {
    fn from(c: &Connection) -> Self {
        match c {
            Connection::Usb => Self::Usb,
            Connection::Network(ip) => Self::Network(ip.to_string()),
            Connection::Unknown(s) => Self::Network(s.clone()),
        }
    }
}

/// List all devices currently connected via usbmuxd, with name and pairing
/// status resolved via lockdown.
///
/// This is the async entry point. For a synchronous wrapper suitable for the
/// FFI layer, use [`list_connected_devices_sync`].
pub async fn list_connected_devices() -> crate::Result<Vec<ConnectedDevice>> {
    let mut muxd = UsbmuxdConnection::default().await.map_err(idevice_err)?;
    let devices = muxd.get_devices().await.map_err(idevice_err)?;

    let mut out = Vec::with_capacity(devices.len());
    for dev in devices {
        let connection = DeviceConnection::from(&dev.connection_type);
        let udid = dev.udid.clone();

        // Try to get the pair record (paired = trust established).
        let paired = muxd.get_pair_record(&udid).await.is_ok();

        // Try to fetch the device name via lockdown.
        let name = match muxd.get_device(&udid).await {
            Ok(d) => {
                let provider = d.to_provider(UsbmuxdAddr::default(), "rpodlib");
                match LockdownClient::connect(&provider).await {
                    Ok(mut lockdown) => lockdown
                        .get_value(Some("DeviceName"), None)
                        .await
                        .ok()
                        .and_then(|v| v.as_string().map(str::to_owned)),
                    Err(_) => None,
                }
            }
            Err(_) => None,
        };

        out.push(ConnectedDevice {
            udid,
            connection,
            name,
            paired,
        });
    }
    Ok(out)
}

/// Synchronous wrapper around [`list_connected_devices`] for the FFI layer.
///
/// Creates a temporary Tokio runtime, runs the async enumeration, and
/// returns the result.
pub fn list_connected_devices_sync() -> crate::Result<Vec<ConnectedDevice>> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| crate::Error::parse(crate::ErrorKind::Io, e.to_string()))?;
    rt.block_on(list_connected_devices())
}

impl IphoneSyncContext {
    /// Get a mutable reference to the underlying AFC client.
    ///
    /// Callers can use this to perform raw AFC operations (read/write/dir)
    /// while the sync lock is held. For the [`crate::DeviceFs`] trait
    /// abstraction, construct an [`crate::AfcFs`] from a separately obtained
    /// `AfcClient` (e.g. by opening a second AFC service on the same device).
    pub fn afc_mut(&mut self) -> &mut AfcClient {
        &mut self.afc
    }

    /// Get a shared reference to the underlying AFC client.
    pub fn afc(&self) -> &AfcClient {
        &self.afc
    }
}
