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

//! Device timezone reading.
//!
//! Ports `gtkpod-libgpod/src/itdb_tzinfo.c` and `itdb_tzinfo_data.h`.
//! Given a path to an iPod `Preferences` binary file, reads the raw timezone
//! field and converts it to a signed UTC offset in seconds.
//!
//! Includes the host-timezone fallback used when device preferences are unavailable.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Current host offset in seconds east of UTC, as used by libgpod.
#[cfg(unix)]
#[allow(unsafe_code)]
pub fn host_timezone() -> Option<i32> {
    // SAFETY: localtime_r writes to the provided valid tm and does not retain it.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
        if libc::localtime_r(&now, local.as_mut_ptr()).is_null() {
            return None;
        }
        i32::try_from(local.assume_init().tm_gmtoff).ok()
    }
}

/// On Windows libgpod uses the CRT standard-time offset, excluding DST.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn host_timezone() -> Option<i32> {
    extern "C" {
        fn _tzset();
        fn _get_timezone(seconds_west: *mut i32) -> i32;
    }
    let mut seconds_west = 0i32;
    // SAFETY: the CRT writes one i32 to a valid pointer; tzset initializes its timezone.
    unsafe {
        _tzset();
        if _get_timezone(&mut seconds_west) != 0 {
            return None;
        }
    }
    seconds_west.checked_neg()
}

#[cfg(not(any(unix, windows)))]
pub fn host_timezone() -> Option<i32> {
    None
}

/// City index → IANA timezone name, derived from `itdb_tzinfo_data.h`.
/// Entries with an empty `tz_name` (only "Victoria", 0x95) are omitted.
static TIMEZONE_TABLE: &[(u8, &str)] = &[
    (0x87, "Asia/Qatar"),
    (0x18, "PST8PDT"),
    (0x02, "America/Chicago"),
    (0x3a, "America/Sao_Paulo"),
    (0x81, "Indian/Antananarivo"),
    (0x30, "EST5EDT"),
    (0x08, "PST8PDT"),
    (0x20, "EST5EDT"),
    (0x64, "Africa/Ndjamena"),
    (0x4f, "Europe/London"),
    (0x1e, "America/Bogota"),
    (0xb1, "Asia/Magadan"),
    (0x33, "America/Guyana"),
    (0x76, "Africa/Johannesburg"),
    (0x10, "CST6CDT"),
    (0xc2, "Asia/Tokyo"),
    (0xc7, "CST6CDT"),
    (0x1c, "America/Winnipeg"),
    (0x21, "America/Detroit"),
    (0xbf, "Asia/Tokyo"),
    (0xa1, "Asia/Manila"),
    (0xb8, "Asia/Kabul"),
    (0x56, "Africa/Bangui"),
    (0x69, "Europe/Rome"),
    (0xbb, "Asia/Kolkata"),
    (0x24, "EST5EDT"),
    (0x07, "PST8PDT"),
    (0x99, "Asia/Yekaterinburg"),
    (0x2a, "EST5EDT"),
    (0x72, "EET"),
    (0x8d, "Africa/Nairobi"),
    (0x28, "America/Montreal"),
    (0xcd, "Asia/Phnom_Penh"),
    (0x98, "Asia/Samarkand"),
    (0x7c, "Europe/Kiev"),
    (0xc0, "Asia/Pyongyang"),
    (0xca, "Asia/Jakarta"),
    (0x63, "Europe/Berlin"),
    (0x5d, "Europe/Paris"),
    (0x15, "America/Mexico_City"),
    (0x96, "Asia/Karachi"),
    (0x3c, "America/Cayenne"),
    (0x04, "America/Anchorage"),
    (0x0e, "America/Phoenix"),
    (0x39, "America/St_Johns"),
    (0xba, "Asia/Colombo"),
    (0x83, "Asia/Baghdad"),
    (0x80, "Africa/Addis_Ababa"),
    (0x3b, "America/Argentina/Buenos_Aires"),
    (0x2f, "America/Toronto"),
    (0x47, "Africa/Bamako"),
    (0x6e, "Europe/Warsaw"),
    (0xc1, "Asia/Seoul"),
    (0x2e, "America/Guayaquil"),
    (0x9d, "Asia/Shanghai"),
    (0x5f, "Africa/Lagos"),
    (0x1f, "EST5EDT"),
    (0x32, "America/Caracas"),
    (0x25, "America/Lima"),
    (0x79, "Europe/Istanbul"),
    (0x70, "Europe/Zurich"),
    (0x01, "PST8PDT"),
    (0xa4, "Asia/Singapore"),
    (0x0a, "PST8PDT"),
    (0x62, "Europe/Madrid"),
    (0xad, "Australia/Hobart"),
    (0x71, "Asia/Amman"),
    (0x91, "Europe/Volgograd"),
    (0x60, "Europe/Paris"),
    (0x6f, "Europe/Paris"),
    (0x7e, "Africa/Maputo"),
    (0x7f, "Europe/Sofia"),
    (0x2d, "America/Port-au-Prince"),
    (0x9a, "Asia/Omsk"),
    (0x41, "Africa/Casablanca"),
    (0x9b, "Asia/Dhaka"),
    (0x4d, "Africa/Freetown"),
    (0x1a, "CST6CDT"),
    (0x61, "Africa/Luanda"),
    (0x2c, "EST5EDT"),
    (0x43, "Atlantic/South_Georgia"),
    (0x7a, "Asia/Jerusalem"),
    (0x5c, "Africa/Douala"),
    (0xc9, "Asia/Ho_Chi_Minh"),
    (0x46, "Africa/Accra"),
    (0xbd, "Asia/Kolkata"),
    (0x97, "Indian/Maldives"),
    (0x06, "America/Los_Angeles"),
    (0x49, "Africa/Conakry"),
    (0x37, "America/Santiago"),
    (0x8f, "Asia/Aden"),
    (0x19, "America/El_Salvador"),
    (0x3d, "America/Montevideo"),
    (0x84, "Asia/Damascus"),
    (0x57, "Europe/Belgrade"),
    (0x23, "America/Indiana/Indianapolis"),
    (0x9c, "Asia/Novosibirsk"),
    (0x8e, "Asia/Riyadh"),
    (0x51, "Africa/Nouakchott"),
    (0x03, "Pacific/Honolulu"),
    (0x8c, "Europe/Moscow"),
    (0x85, "Africa/Dar_es_Salaam"),
    (0x36, "America/Argentina/San_Juan"),
    (0x65, "Europe/Oslo"),
    (0x29, "America/New_York"),
    (0x6c, "Africa/Tunis"),
    (0xac, "Pacific/Guam"),
    (0x17, "America/Regina"),
    (0x3e, "America/Godthab"),
    (0x8b, "Africa/Mogadishu"),
    (0xa6, "Asia/Shanghai"),
    (0x2b, "America/Panama"),
    (0x3f, "America/Paramaribo"),
    (0x1d, "EST5EDT"),
    (0xa3, "Asia/Shanghai"),
    (0x58, "Europe/Berlin"),
    (0x22, "America/Havana"),
    (0x53, "Atlantic/Reykjavik"),
    (0xa0, "Asia/Kuala_Lumpur"),
    (0x50, "Africa/Monrovia"),
    (0x52, "Africa/Ouagadougou"),
    (0x73, "Asia/Beirut"),
    (0x78, "Europe/Helsinki"),
    (0x12, "America/Guatemala"),
    (0x4c, "Europe/London"),
    (0xb7, "Asia/Tehran"),
    (0x4b, "Europe/Dublin"),
    (0x16, "CST6CDT"),
    (0x27, "EST5EDT"),
    (0xb3, "Asia/Anadyr"),
    (0x89, "Asia/Bahrain"),
    (0x05, "PST8PDT"),
    (0x34, "America/Halifax"),
    (0x0b, "America/Vancouver"),
    (0x94, "Indian/Mauritius"),
    (0x54, "Africa/Algiers"),
    (0x9e, "Asia/Shanghai"),
    (0xb6, "Pacific/Pago_Pago"),
    (0x86, "Africa/Djibouti"),
    (0xb4, "Pacific/Auckland"),
    (0xaf, "Australia/Melbourne"),
    (0xc8, "Asia/Bangkok"),
    (0x35, "America/La_Paz"),
    (0xa7, "Asia/Ulaanbaatar"),
    (0x45, "Europe/Dublin"),
    (0xcb, "Asia/Krasnoyarsk"),
    (0x82, "Africa/Asmara"),
    (0xa5, "Asia/Taipei"),
    (0x48, "Europe/London"),
    (0x26, "Europe/London"),
    (0x68, "Africa/Casablanca"),
    (0x6b, "Africa/Tripoli"),
    (0x40, "America/Recife"),
    (0x74, "Europe/Bucharest"),
    (0x1b, "America/Tegucigalpa"),
    (0x59, "Europe/Brussels"),
    (0xb0, "Asia/Vladivostok"),
    (0x4a, "Africa/Dakar"),
    (0x0f, "MST7MDT"),
    (0xbc, "Asia/Kolkata"),
    (0xab, "Australia/Melbourne"),
    (0x77, "Africa/Harare"),
    (0xc3, "Asia/Yakutsk"),
    (0x0d, "America/Denver"),
    (0xa8, "Australia/Darwin"),
    (0xa9, "Australia/Adelaide"),
    (0xc4, "Europe/Athens"),
    (0x11, "CST6CDT"),
    (0x93, "Asia/Muscat"),
    (0x66, "Europe/Paris"),
    (0xb2, "Pacific/Noumea"),
    (0x92, "Asia/Dubai"),
    (0xb5, "America/Adak"),
    (0x67, "Europe/Prague"),
    (0x9f, "Asia/Hong_Kong"),
    (0xae, "Australia/Melbourne"),
    (0xbe, "Asia/Kathmandu"),
    (0x90, "Europe/Moscow"),
    (0x5a, "Europe/Budapest"),
    (0x8a, "Asia/Riyadh"),
    (0x55, "Europe/Amsterdam"),
    (0x6d, "Europe/Vienna"),
    (0x09, "PST8PDT"),
    (0x0c, "MST7MDT"),
    (0x88, "Africa/Kampala"),
    (0x44, "Atlantic/Azores"),
    (0xaa, "Australia/Brisbane"),
    (0x42, "America/Sao_Paulo"),
    (0x5b, "Europe/Copenhagen"),
    (0x5e, "Africa/Kinshasa"),
    (0xc5, "Asia/Rangoon"),
    (0xc6, "Asia/Ho_Chi_Minh"),
    (0xb9, "Asia/Kolkata"),
    (0x14, "CST6CDT"),
    (0x38, "America/Santo_Domingo"),
    (0xcc, "Asia/Kuwait"),
    (0x4e, "Europe/Lisbon"),
    (0x6a, "Europe/Stockholm"),
    (0x31, "America/Asuncion"),
    (0x7d, "Africa/Lusaka"),
    (0x7b, "Africa/Khartoum"),
    (0x75, "Africa/Cairo"),
    (0xa2, "Australia/Perth"),
    (0x13, "America/Managua"),
];

/// Convert a raw `i16` from a 4G iPod Preferences file to seconds east of UTC.
///
/// Mirrors `raw_timezone_to_utc_shift_4g`.  The sentinel 0x19 (= 25) maps to
/// UTC+0; each step is half an hour; the low bit indicates DST (+1 h).
fn raw_to_utc_4g(raw: i16) -> Option<i32> {
    const GMT_OFFSET: i16 = 0x19;
    // valid raw range is [0, (2*12)<<1] = [0, 48]
    if !(0..=(2 * 12i16) << 1).contains(&raw) {
        return None;
    }
    let shifted = raw - GMT_OFFSET;
    let mut offset = (shifted >> 1) as i32 * 3600;
    if shifted & 1 != 0 {
        offset += 3600;
    }
    Some(offset)
}

/// Convert a raw `i16` from a 5G iPod Preferences file to seconds east of UTC.
///
/// Mirrors `raw_timezone_to_utc_shift_5g`.  The value is minutes east of
/// Tokyo (UTC+8), shifted so 0 = UTC−8.
fn raw_to_utc_5g(raw: i16) -> Option<i32> {
    Some(raw as i32 * 60 - 8 * 3600)
}

/// Look up a 6G city index and return seconds east of UTC via TZif parsing.
///
/// Mirrors `raw_timezone_to_utc_shift_6g`.
fn city_id_to_utc_6g(raw: i16, now: i64) -> Option<i32> {
    let city_id = raw as u8;
    let tz_name = TIMEZONE_TABLE
        .iter()
        .find(|(idx, _)| *idx == city_id)
        .map(|(_, name)| *name)?;
    parse_tzif(tz_name, now)
}

/// Parse a TZif v1 file at `/usr/share/zoneinfo/{tz_name}` and return the
/// UTC offset in seconds that applies at the given Unix timestamp `now`.
///
/// Mirrors the `parse_tzdata` helper in the C code, called with
/// `start == end == now` (which means DST detection is skipped; only the
/// standard offset before the next transition is returned).
fn parse_tzif(tz_name: &str, now: i64) -> Option<i32> {
    let path = format!("/usr/share/zoneinfo/{tz_name}");
    let data = std::fs::read(path).ok()?;

    const HEADER_SIZE: usize = 44;
    const TIMECNT_OFFSET: usize = 32;
    const TRANSITIONS_OFFSET: usize = 44;
    const TTINFO_SIZE: usize = 6;

    if data.len() < HEADER_SIZE || &data[..4] != b"TZif" {
        return None;
    }

    let timecnt =
        u32::from_be_bytes(data[TIMECNT_OFFSET..TIMECNT_OFFSET + 4].try_into().ok()?) as usize;

    let transitions_end = TRANSITIONS_OFFSET + timecnt * 4;
    let ttinfo_map_end = transitions_end + timecnt;

    if data.len() < ttinfo_map_end {
        return None;
    }

    let transitions = &data[TRANSITIONS_OFFSET..transitions_end];
    let ttinfo_map = &data[transitions_end..ttinfo_map_end];
    let ttinfos = &data[ttinfo_map_end..];

    // Find the ttinfo index for the last transition before `now`.
    // Mirrors the loop in parse_tzdata with start == end == now, which means
    // the second_transition branch can never fire.
    let mut initial_transition: usize = if timecnt > 0 {
        ttinfo_map[timecnt - 1] as usize
    } else {
        0
    };

    for i in 1..timecnt {
        let t = i32::from_be_bytes(transitions[i * 4..(i + 1) * 4].try_into().ok()?);
        if (t as i64) > now {
            initial_transition = ttinfo_map[i - 1] as usize;
            break;
        }
    }

    let tt_off = initial_transition * TTINFO_SIZE;
    if ttinfos.len() < tt_off + 4 {
        return None;
    }
    let gmtoff = i32::from_be_bytes(ttinfos[tt_off..tt_off + 4].try_into().ok()?);

    Some(gmtoff)
}

/// Read the timezone offset in seconds from an iPod Preferences binary file.
///
/// Returns seconds east of UTC, or `None` if the file size is not recognised,
/// the file cannot be read, or the resulting offset is outside ±12 hours.
///
/// Mirrors `itdb_device_set_timezone_info`, minus the host-timezone fallback
/// (which is the caller's responsibility when this returns `None`).
pub fn read_prefs_timezone(prefs_path: &Path) -> Option<i32> {
    let file_size = std::fs::metadata(prefs_path).ok()?.len();

    // (byte offset in Preferences file, converter fn)
    type Converter = fn(i16, i64) -> Option<i32>;
    let (offset, converter): (u64, Converter) = match file_size {
        2892 => (0xb10, |raw, _now| raw_to_utc_4g(raw)),
        2924 => (0xb22, |raw, _now| raw_to_utc_5g(raw)),
        2952 | 2956 | 2960 => (0xb70, city_id_to_utc_6g),
        _ => return None,
    };

    let mut f = File::open(prefs_path).ok()?;
    f.seek(SeekFrom::Start(offset)).ok()?;
    let mut buf = [0u8; 2];
    f.read_exact(&mut buf).ok()?;
    let raw = i16::from_le_bytes(buf);

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let utc_shift = converter(raw, now)?;

    // Mirror the final range guard in itdb_device_set_timezone_info.
    if !(-12 * 3600..=12 * 3600).contains(&utc_shift) {
        return None;
    }

    Some(utc_shift)
}

/// Device timezone in seconds east of UTC, falling back to the host timezone
/// when Preferences is absent or invalid, as libgpod does.
pub fn timezone_for_mountpoint(mountpoint: impl AsRef<Path>) -> i32 {
    crate::paths::get_device_dir(mountpoint)
        .and_then(|dir| crate::paths::resolve_path(dir, ["Preferences"]))
        .and_then(|path| read_prefs_timezone(&path))
        .or_else(host_timezone)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_4g_utc_zero() {
        // GMT_OFFSET = 0x19 = 25; raw=25 → shifted=0 → UTC+0
        assert_eq!(raw_to_utc_4g(25), Some(0));
    }

    #[test]
    fn raw_4g_utc_plus1() {
        // raw=27 → shifted=2 → (2>>1)*3600 = 3600, no DST bit → UTC+1
        assert_eq!(raw_to_utc_4g(27), Some(3600));
    }

    #[test]
    fn raw_4g_dst_bit() {
        // raw=26 → shifted=1 → (1>>1)*3600=0, DST bit set → +3600 → UTC+1 with DST
        assert_eq!(raw_to_utc_4g(26), Some(3600));
    }

    #[test]
    fn raw_4g_out_of_range() {
        assert_eq!(raw_to_utc_4g(-1), None);
        assert_eq!(raw_to_utc_4g(49), None);
    }

    #[test]
    fn raw_5g_utc_zero() {
        // UTC+0: raw * 60 - 8*3600 = 0 → raw = 8*60 = 480
        assert_eq!(raw_to_utc_5g(480), Some(0));
    }

    #[test]
    fn raw_5g_utc_plus9() {
        // Tokyo UTC+9: 9*3600 = 32400 s → raw = (32400 + 8*3600)/60 = (32400+28800)/60 = 1020
        assert_eq!(raw_to_utc_5g(1020), Some(9 * 3600));
    }

    #[test]
    fn timezone_table_no_empty_names() {
        for (_, name) in TIMEZONE_TABLE {
            assert!(!name.is_empty(), "entry with empty tz_name found");
        }
    }

    #[test]
    fn timezone_table_no_duplicate_city_ids() {
        let mut ids: Vec<u8> = TIMEZONE_TABLE.iter().map(|(id, _)| *id).collect();
        let before = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), before, "duplicate city_id in TIMEZONE_TABLE");
    }
}
