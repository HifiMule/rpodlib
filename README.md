# rpodlib

`rpodlib` is the Rust migration home for selected gtkpod `libgpod` behavior.
The project is intentionally incremental: each Rust slice should carry a small
typed API plus parity tests before more of the C implementation is replaced.

## Upstream

The original library is **libgpod**, part of the gtkpod project:
<https://www.gtkpod.org/> (source: <https://sourceforge.net/projects/gtkpod/>, <https://git.code.sf.net/p/gtkpod/libgpod>).
. File-by-file port mappings are in
[MIGRATION.md](MIGRATION.md). Both projects are licensed LGPL-2.1-or-later
(see [COPYING](COPYING)).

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

## Recover retained artwork backups

With exclusive access to the mounted iPod, pass the backup directory from the
failed write's error to the recovery command:

```sh
cargo run --bin rpodlib-recover-artwork -- /media/ipod /path/to/.rpodlib-backup
```

The command restores retained `ArtworkDB`, `.ithmb`, `iTunesDB`,
`iTunesCDB`, `iTunesSD`, and the SQLite companion files under
`iTunes Library.itlp`, including `Locations.itdb.cbk`. It validates
artwork links and thumbnail ranges against the database the device will
read, giving `iTunesCDB` precedence. It restores thumbnails and companions
before the main databases and refuses to overwrite a different file.
It accepts identical destinations from an earlier attempt and clears the
write guard after recovery. If interrupted, rerun the same command with the
same backup directory. Recovery discards its unfinished temporary copy and
resumes using any complete files already restored. If interrupted while
deleting staged files or backups, recovery resumes cleanup. The backup
directory blocks writes until recovery removes it, even when empty. Recovery
removes staged databases and thumbnail copies from rpodlib-generated
staging directories and removes those directories when empty. If recovery
is interrupted after the backup directory is gone, an empty staging directory
is safe to leave in place. The next write skips occupied staging paths.
Recovery leaves unrelated entries and caller-owned staging files in place.
When a live `iTunesCDB` takes precedence, a retained nonempty `iTunesDB`
must parse and is restored byte for byte as the fallback catalog. Keep the
original backup filenames.

## Migration Rule

Keep ports vertical and test-gated. New modules should land with fixtures or
goldens that explain what libgpod behavior they preserve.
