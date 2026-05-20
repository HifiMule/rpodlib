# rpodlib

`rpodlib` is the Rust migration home for selected gtkpod `libgpod` behavior.
The project is intentionally incremental: each Rust slice should carry a small
typed API plus parity tests before more of the C implementation is replaced.

## Implemented Slice

- XML plist reader for libgpod's supported plist value types.
- `SysInfoExtended` parser and typed `SysInfoProperties` model.
- Artwork format parsing, including libgpod's historical pixel-format mapping,
  `AlignRowBytes` fallback, and observed reverse list order.
- Device-generation fallback capabilities for artwork, photos, chapter images,
  sparse artwork, SQLite, compressed iTunesDB, video, podcast, shuffle, and
  iPhone-family support.
- Shadow DB version discovery from `SysInfoExtended` plus libgpod's generation
  fallback for shuffle devices.
- `Itdb_IpodInfo` model-number lookup and serial suffix mapping.
- Device path discovery helpers for control, iTunes, artwork, photo, and music
  directories, including libgpod's case-insensitive path repair.
- Mountpoint-based iTunesDB parse/write and media-file copy/finalize workflows,
  with C ABI wrappers for migrated sync operations.
- iTunesDB path conversion helpers for colon-separated `ipod_path` values and
  resolved on-device track filenames.
- Read-only iTunesDB playlist helpers for lookup by index, ID, or name; master
  and Podcasts playlist discovery; membership checks; non-master membership
  counts; and audiobook playlist detection.
- Playlist lifecycle helpers for normal and smart playlists, including
  libgpod-compatible smart playlist defaults, add/move/remove operations, and
  duplicate-for-insertion ID reset behavior.
- Smart playlist action recognition, field/action classification, validation,
  evaluation, batch/live update, and playlist shuffle helpers.
- `mhsd` type-5 smart/system playlist parsing into a separate collection,
  preserving libgpod's split from normal playlists, with C ABI accessors for
  the private list and subtype.
- On-The-Go `OTGPlaylistInfo*` playlist parsing into normal playlists.
- iTunesDB track transferred-state parity for parsed tracks and pending-track
  counting.
- Play Counts, iTunesStats, and PlayCounts.plist discovery/merge helpers with
  libgpod-compatible priority and case-repair lookup.
- C ABI support for merging Play Counts data into an existing `RpodlibItunesDb`
  and inspecting recent play/skip deltas.

## Example

```rust
use rpodlib::SysInfoProperties;

let props = SysInfoProperties::from_file("iPod_Control/Device/SysInfoExtended")?;
println!("serial = {:?}", props.serial_number());
println!("sqlite = {}", props.supports_sqlite());
# Ok::<(), rpodlib::Error>(())
```

Fallback capability checks can be used when no `SysInfoExtended` file is
available:

```rust
use rpodlib::{DeviceCapabilities, IpodGeneration};

let caps = DeviceCapabilities::new(IpodGeneration::Classic1);
assert!(caps.supports_artwork());
assert!(caps.supports_video());
assert!(!caps.supports_sqlite());
assert_eq!(caps.shadow_db_version().as_libgpod_value(), 0);
```

Model identity lookup follows libgpod's `ModelNumStr` and serial-number rules:

```rust
use rpodlib::{ipod_info_from_model_number, ipod_info_from_serial};

let nano = ipod_info_from_model_number("MA350").unwrap();
assert_eq!(nano.model_number, "A350");

let touch = ipod_info_from_serial("SERIALW4N").unwrap();
assert_eq!(touch.model_number, "A623");
```

Filesystem discovery helpers return existing paths with on-disk casing:

```rust
use rpodlib::{get_itunesdb_path, musicdirs_number_by_mountpoint};

let db_path = get_itunesdb_path("/media/ipod");
let music_dirs = musicdirs_number_by_mountpoint("/media/ipod");
```

To inspect a file from the command line:

```sh
cargo run --example dump_sysinfo -- /path/to/SysInfoExtended
```

## Migration Rule

Keep ports vertical and test-gated. New modules should land with fixtures or
goldens that explain what libgpod behavior they preserve.
